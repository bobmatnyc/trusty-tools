//! The default sandbox of a worker session: no direct read or write of the
//! trusty-memory store (#14843).
//!
//! Why: a worker must reach memory only through the trusty-memory daemon,
//! which checks its scope (#14699). The store files (`kg.redb`,
//! `index.usearch.redb`, `chat_sessions.redb`, `palace.json`, `l1_cache.json`,
//! the legacy `kg.db`) are 0644 files of the same user, and
//! `trusty-memory`'s `admin_gate` leaves their denial to the sandbox. tm's
//! sandbox is opt-in (`TM_CLAUDE_SANDBOX=1`), so before this a worker read
//! and wrote them freely.
//! What: [`memory_store_deny_paths`] lists the store paths under a
//! trusty-memory data dir; [`resolve_memory_store_deny`] resolves that dir as
//! the store does (`TRUSTY_DATA_DIR_OVERRIDE`, else the platform data dir).
//! [`worker_launch_sandbox`] is the payload a worker launch carries whether
//! or not the operator opted in: the agent role's policy, which denies those
//! paths ([`crate::core::session_launch::project_policy`]).
//! [`seatbelt_profile`] renders the filesystem deny of a `--settings`
//! payload as a macOS seatbelt profile, for a test stand-in that is not
//! Claude Code (`tm scope worker-seatbelt`).
//!
//! The deny reaches only what Claude Code puts in its sandbox: its Bash tool
//! and every child of it (forked, `setsid` or `nohup`, which inherit the
//! seatbelt), and its Read/Edit/Write tools through `permissions.deny`. A
//! process started through launchd (`launchctl submit`, `launchctl asuser`,
//! a LaunchAgent plist) is launchd's child, not the sandbox's, and is not
//! confined: that escape stays open (#14843 named gap). A palace directory
//! created at the data dir root after launch, when `palaces/` does not
//! exist, is not denied either.
//! Test: `worker_sandbox_tests.rs`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::core::claude_sandbox::{OptInSandboxError, direct_child_sandbox_payload};
use crate::core::session_launch::SandboxRole;

/// The app name trusty-memory resolves its data dir with.
pub const MEMORY_APP: &str = "trusty-memory";

/// The store paths under the trusty-memory data dir `data_dir`.
///
/// Why: the store lives at `<data>/palaces/<id>/` when `palaces/` exists,
/// else at `<data>/<id>/` (`trusty_common::palace_alias::palace_registry_dir_from`);
/// backups and pre-migration copies hold the same files.
/// What: `<data>/palaces` always, so a `palaces/` created after launch is
/// covered; then every entry at the root of `data_dir` except the daemon's
/// client files (a name ending `.sock` or `.lock`: the socket, its lock,
/// `start.lock`), which the CLI and the MCP bridge open to reach the
/// daemon. Sorted, deduplicated; a missing `data_dir` gives `palaces` only.
/// Test: `the_store_deny_covers_palaces_and_spares_the_client_files_14843`,
/// `a_root_layout_denies_each_palace_and_the_future_palaces_dir_14843`.
pub fn memory_store_deny_paths(data_dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![data_dir.join("palaces")];
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.ends_with(".sock") || name.ends_with(".lock")) {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// [`memory_store_deny_paths`] under the data dir trusty-memory resolves in
/// this process: `TRUSTY_DATA_DIR_OVERRIDE` when set, else the platform data
/// dir, each joined with [`MEMORY_APP`] (`trusty_common::resolve_data_dir_no_create`).
///
/// What: the dir goes through [`real_path`], so every deny path is the
/// one the seatbelt matches. An unresolvable dir is logged and denies
/// nothing: the daemon cannot resolve a store there either.
/// Test: `the_agent_payload_denies_the_store_under_the_override_14843`,
/// `an_override_under_a_symlinked_parent_denies_the_real_path_14843`.
pub fn resolve_memory_store_deny() -> Vec<PathBuf> {
    match trusty_common::resolve_data_dir_no_create(MEMORY_APP) {
        Ok(dir) => memory_store_deny_paths(&real_path(&dir)),
        Err(e) => {
            tracing::warn!("#14843: the trusty-memory data dir did not resolve: {e:#}");
            Vec::new()
        }
    }
}

/// `path` with its symlinks resolved, the way the seatbelt matches it, even
/// when `path` or a tail of it does not exist yet (#14843).
///
/// Why: the seatbelt matches real paths (`/tmp` is `/private/tmp`,
/// `/var/folders` is `/private/var/folders` on macOS), so a deny entry under
/// a symlink names nothing; a data dir that does not exist yet cannot be
/// canonicalized whole.
/// What: canonicalizes the nearest existing ancestor and appends the
/// components below it unchanged. With no ancestor that canonicalizes,
/// `path` is returned as given.
/// Test: `real_path_resolves_the_nearest_existing_ancestor_14843`,
/// `an_override_under_a_symlinked_parent_denies_the_real_path_14843`.
pub fn real_path(path: &Path) -> PathBuf {
    // See #14843: walk up to the first ancestor that exists.
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
            return if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            };
        }
    }
    path.to_path_buf()
}

/// The sandbox payload a worker launch in `workspace` carries (#14843).
///
/// Why: the worker deny is on by default, so a worker launch is sandboxed
/// even when the operator did not opt in.
/// What: the [`SandboxRole::Agent`] payload, for every worker launch. With
/// `opted_in` it is exactly the opt-in launch
/// ([`crate::core::claude_sandbox::opted_in_launch_sandbox`], which refuses
/// off the workspace tmux server). Without it there is no tmux refusal: the
/// agent policy allows no tmux socket, so the server the pane runs on is
/// unreachable from the sandbox either way.
///
/// # Errors
///
/// [`OptInSandboxError`] as the opt-in launch refuses; with no `home` the
/// launch is refused, never started unsandboxed.
///
/// Test: `a_worker_launch_is_sandboxed_without_the_opt_in_14843`,
/// `a_worker_launch_with_no_home_is_refused_14843`.
pub fn worker_launch_sandbox(
    opted_in: bool,
    workspace_tmux: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
) -> Result<Value, OptInSandboxError> {
    let role = SandboxRole::Agent;
    let payload = if opted_in {
        crate::core::claude_sandbox::opted_in_launch_sandbox(
            true,
            workspace_tmux,
            role,
            workspace,
            home,
        )?
    } else {
        direct_child_sandbox_payload(true, role, workspace, home)?
    };
    // Both arms build a payload once they pass; `None` is unreachable here.
    payload.ok_or_else(|| {
        crate::core::claude_sandbox::NoHomeForSandbox {
            workspace: workspace.to_path_buf(),
        }
        .into()
    })
}

/// A macOS seatbelt profile with the filesystem deny of `settings`, a
/// `--settings` payload (#14843).
///
/// Why: the kit that proves the deny runs a scripted stand-in, not Claude
/// Code, and only Claude Code applies a `--settings` sandbox. The stand-in
/// runs under `sandbox-exec -f <profile>` built from the payload tm
/// launched it with, so the proof reads the real deny list.
/// What: `(allow default)`, then one `(deny file-read* (subpath ..))` per
/// `sandbox.filesystem.denyRead` entry and one `(deny file-write* ..)` per
/// `denyWrite` entry, each path escaped. It mirrors the deny only: Claude
/// Code's write allowlist and network proxy are not in it.
///
/// # Errors
///
/// A text reason when the payload has no `sandbox.filesystem.denyRead` list
/// or an entry that is not text.
///
/// Test: `the_seatbelt_profile_carries_every_deny_entry_14843`,
/// `a_payload_with_no_deny_list_gives_no_profile_14843`.
pub fn seatbelt_profile(settings: &Value) -> Result<String, String> {
    let mut out = String::from("(version 1)\n(allow default)\n");
    for (key, op) in [("denyRead", "file-read*"), ("denyWrite", "file-write*")] {
        let pointer = format!("/sandbox/filesystem/{key}");
        let list = match settings.pointer(&pointer) {
            Some(Value::Array(list)) => list,
            None if key == "denyWrite" => continue,
            other => return Err(format!("`{pointer}` is {other:?}, not a list")),
        };
        for entry in list {
            let path = entry
                .as_str()
                .ok_or_else(|| format!("`{pointer}` holds {entry}, not a path"))?;
            let quoted = path.replace('\\', "\\\\").replace('"', "\\\"");
            out.push_str(&format!("(deny {op} (subpath \"{quoted}\"))\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "worker_sandbox_tests.rs"]
mod tests;
