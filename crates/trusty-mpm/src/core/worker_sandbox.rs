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
//! [`worker_launch_sandbox`] is the payload a worker launch carries: with
//! no opt-in, the narrow [`worker_policy`], which denies those paths and
//! keeps every other capability the worker had unsandboxed (Architect ruling
//! 2026-12-31, decision 1); with `TM_CLAUDE_SANDBOX=1`, the agent role.
//! [`seatbelt_profile`] renders the filesystem deny of a `--settings`
//! payload as a macOS seatbelt profile, for a test stand-in that is not
//! Claude Code (`tm scope worker-seatbelt`).
//!
//! The deny reaches only what Claude Code puts in its sandbox: its Bash tool
//! and every child of it (forked, `setsid` or `nohup`, which inherit the
//! seatbelt), and its Read and Edit tools through `permissions.deny` (an
//! Edit rule covers Write). Named gaps (#14843), out of this change:
//!
//! - (d) A worker resumed after a daemon restart launches without the worker
//!   sandbox: the worker kind lives only in tm's memory
//!   (`crate::scope::ScopeRegistry::is_worker`). Plan: persist the kind on
//!   the session record (as `claude_sandbox` is), OR it with the registry,
//!   and deny the session store to the worker so it cannot clear the flag.
//! - (e) A process started through launchd (`launchctl submit`, `launchctl
//!   asuser`, a LaunchAgent plist) is launchd's child, not the sandbox's, and
//!   is not confined; no seatbelt rule closes XPC to launchd. Plan: run the
//!   trusty-memory daemon as its own user with a 0700 store, or encrypt the
//!   store with a key only the daemon's signature can read; a `launchctl`
//!   Bash deny plus a `~/Library/LaunchAgents` write deny only raise the bar.
//!
//! - Processes that run commands OUTSIDE the seatbelt, each reachable from a
//!   worker's Bash. The tmux server: the worker reaches every unix socket,
//!   so `tmux send-keys` or `tmux new-window` runs a command in a pane the
//!   seatbelt does not cover. The sccache server: whoever connects names
//!   the compiler, and the server runs it unconfined (#8928). The tm daemon
//!   socket: its spawn and send verbs start or drive sessions outside the
//!   seatbelt. MCP servers: Claude Code starts them itself, outside the Bash
//!   sandbox, and their tools read files as the same user. Plan: the same
//!   as (e), a store only the daemon's user can open; until then, deny the
//!   tmux and sccache sockets to a worker once the narrow policy may refuse
//!   sockets, and refuse a worker the memory and file MCP servers.
//!
//! - Code run outside the sandbox from user-writable places. Only the
//!   program of a hook, status-line or MCP command is write-denied
//!   ([`protected_binaries`]). Its arguments, interpreter scripts (`bash`,
//!   `node`, `python`), programs behind `env` or `sh -c`, the `npx` and `uvx`
//!   caches, and plugin hooks and MCP servers stay writable and run outside
//!   the seatbelt. Plan: the same as (e).
//!
//! A worker cannot rewrite the settings tiers its next launch reads
//! ([`worker_settings_files`]), and a launch refuses a tier that loosens the
//! store deny ([`refuse_loosened_deny`]). A palace directory created at the
//! data dir root after launch, when `palaces/` does not exist, is not denied.
//! Test: `worker_sandbox_tests.rs`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::core::claude_sandbox::NoHomeForSandbox;
use crate::core::session_launch::{SandboxInputs, SandboxRole};

#[path = "worker_sandbox_bins.rs"]
mod bins;
pub use bins::{DAEMON_BINARIES, protected_binaries};
#[path = "worker_sandbox_tiers.rs"]
mod tiers;
pub use tiers::{loosening, refuse_loosened_deny, worker_settings_files, worker_tier_files};

/// The app name trusty-memory resolves its data dir with.
pub const MEMORY_APP: &str = "trusty-memory";

/// Set to `1` in a worker pane's environment, so the pane's own in-place
/// relaunch keeps the worker sandbox (#14843 fix c).
pub const WORKER_SANDBOX_ENV: &str = "TM_WORKER_SANDBOX";

/// Whether `value` (the raw [`WORKER_SANDBOX_ENV`] value) marks a worker.
///
/// What: exactly `1`; unset or any other value is not a worker.
/// Test: `only_exactly_one_marks_a_worker_14843`.
pub fn worker_marked(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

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
/// Test: `a_worker_payload_denies_the_store_under_the_override_14843`,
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

/// Why the Claude Code sandbox cannot start for a worker on this host, when
/// tm can tell before launch (#14843).
///
/// Why: the worker policy fails permissive (`failIfUnavailable: false`), so
/// a host with no sandbox backend runs the worker with no store deny, and the
/// owner rule is that tm reports what it can see.
/// What: [`sandbox_backend_gap_at`] over this process's `PATH`.
/// Test: `a_missing_sandbox_backend_is_named_14843`.
pub fn sandbox_backend_gap() -> Option<String> {
    sandbox_backend_gap_at(std::env::var_os("PATH").as_deref())
}

/// [`sandbox_backend_gap`] with the `PATH` passed in.
///
/// What: on macOS, a missing `/usr/bin/sandbox-exec` (the seatbelt runner);
/// on Linux, `bwrap` or `socat` not on `path`; on any other platform, always
/// a gap. `None` means only that the backend is present: Claude Code still
/// decides at runtime whether the sandbox starts, and tm cannot see that:
/// `None` says tm found no reason it would not enforce, nothing more.
/// Test: `a_missing_sandbox_backend_is_named_14843`.
pub fn sandbox_backend_gap_at(path: Option<&std::ffi::OsStr>) -> Option<String> {
    let tail = "so Claude Code runs the worker's commands with no store deny";
    if cfg!(target_os = "macos") {
        let runner = Path::new("/usr/bin/sandbox-exec");
        return (!runner.is_file())
            .then(|| format!("no {} on this host, {tail}", runner.display()));
    }
    if cfg!(target_os = "linux") {
        let dirs: Vec<PathBuf> = path
            .map(|p| std::env::split_paths(p).collect())
            .unwrap_or_default();
        let missing: Vec<&str> = ["bwrap", "socat"]
            .into_iter()
            .filter(|bin| !dirs.iter().any(|dir| dir.join(bin).is_file()))
            .collect();
        return (!missing.is_empty())
            .then(|| format!("{} not on PATH, {tail}", missing.join(" and ")));
    }
    Some(format!(
        "Claude Code has no command sandbox on this platform, {tail}"
    ))
}

/// The `permissions.deny` rules that keep the Read and Edit tools off each
/// `store` path (an `Edit` rule also covers Write), and the Edit tool off
/// each `settings` file (#14843).
///
/// Test: `a_worker_launch_gets_the_narrow_policy_14843`.
fn store_tool_rules(store: &[PathBuf], settings: &[PathBuf]) -> Vec<String> {
    let mut rules = Vec::new();
    for path in store {
        for tool in ["Read", "Edit"] {
            rules.push(format!("{tool}(/{})", path.display()));
            rules.push(format!("{tool}(/{}/**)", path.display()));
        }
    }
    for file in settings {
        rules.push(format!("Edit(/{})", file.display()));
    }
    rules
}

/// The narrow worker policy for `inputs` (#14843, Architect decision 1).
///
/// Why: a worker loses direct access to the trusty-memory store and nothing
/// else it had unsandboxed.
/// What: `sandbox.enabled`, with `allowUnsandboxedCommands: false` (no
/// command may leave the sandbox, which would skip the deny) and
/// `failIfUnavailable: false`, so no launch that works today is refused
/// (a host with no sandbox runs the worker unconfined, as before);
/// `credentials.preset: "none"`, so Claude Code's own credential-store deny
/// (`~/.ssh`, `~/.aws` and others) is off; `denyRead` the
/// [`SandboxInputs::memory_store_deny`] paths, `denyWrite` those and the
/// `settings` files ([`worker_settings_files`]); `allowWrite` `/`, which
/// `denyWrite` takes precedence over (Claude Code's settings schema); every
/// unix socket (tmux included) and local binding allowed; the matching
/// Read and Edit rules in `permissions.deny`. No `env` key and no user tier:
/// the credential env and `RUSTC_WRAPPER` stay as they are. The network
/// cannot be opened fully: `allowedDomains` takes no bare `*`, so it is
/// `domains` ([`crate::core::worker_domains::worker_allowed_domains`], from
/// data) with no `strictAllowlist`; another host is a known break.
/// Test: `a_worker_launch_gets_the_narrow_policy_14843`,
/// `the_narrow_policy_denies_only_the_store_14843`,
/// `a_worker_cannot_write_its_settings_tiers_14843`,
/// `the_worker_payload_carries_the_list_14843`.
pub fn worker_policy(inputs: &SandboxInputs, settings: &[PathBuf], domains: &[String]) -> Value {
    let store = &inputs.memory_store_deny;
    let text = |list: &[PathBuf]| -> Vec<String> {
        list.iter().map(|p| p.display().to_string()).collect()
    };
    let mut deny_write = text(store);
    deny_write.extend(text(settings));
    json!({
        "permissions": { "deny": store_tool_rules(store, settings) },
        "sandbox": {
            "enabled": true,
            "failIfUnavailable": false,
            "allowUnsandboxedCommands": false,
            "autoAllowBashIfSandboxed": true,
            "credentials": { "preset": "none" },
            "filesystem": {
                "disabled": false,
                "denyRead": text(store),
                "denyWrite": deny_write,
                "allowWrite": ["/"],
            },
            "network": {
                "allowAllUnixSockets": true,
                "allowLocalBinding": true,
                "allowedDomains": domains,
            },
        },
    })
}

/// Appends the worker deny to an agent-role `payload`: each `store` path to
/// `denyRead` and `denyWrite`, each `settings` file to `denyWrite`, and
/// their Read and Edit rules to `permissions.deny` (#14843).
///
/// Test: `a_worker_payload_denies_the_store_under_the_override_14843`.
fn add_store_deny(payload: &mut Value, store: &[PathBuf], settings: &[PathBuf]) {
    let entries = |list: &[PathBuf]| -> Vec<Value> {
        list.iter()
            .map(|p| json!(p.display().to_string()))
            .collect()
    };
    for (key, extra) in [("denyRead", &[][..]), ("denyWrite", settings)] {
        if let Some(list) = payload
            .pointer_mut(&format!("/sandbox/filesystem/{key}"))
            .and_then(Value::as_array_mut)
        {
            list.extend(entries(store));
            list.extend(entries(extra));
        }
    }
    if let Some(list) = payload
        .pointer_mut("/permissions/deny")
        .and_then(Value::as_array_mut)
    {
        let rules = store_tool_rules(store, settings);
        list.extend(rules.into_iter().map(Value::from));
    }
}

/// [`worker_launch_sandbox_in`] with no relocated config dir.
///
/// # Errors
///
/// As [`worker_launch_sandbox_in`].
///
/// Test: `a_worker_launch_gets_the_narrow_policy_14843`,
/// `a_worker_launch_with_no_home_is_refused_14843`.
pub fn worker_launch_sandbox(
    opted_in: bool,
    workspace_tmux: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
) -> Result<Value, String> {
    worker_launch_sandbox_in(opted_in, workspace_tmux, workspace, home, None)
}

/// The sandbox payload a worker launch in `workspace` carries, whose Claude
/// Code reads its user tier from `config_dir` when set (#14843).
///
/// Why: the worker deny is on by default, so a worker launch is sandboxed
/// even when the operator did not opt in.
/// What: first [`refuse_loosened_deny`] over [`worker_tier_files`]. The
/// write deny is [`worker_settings_files`], [`protected_binaries`] and the
/// host-list override ([`crate::core::worker_domains::override_path`]).
/// Without `opted_in`, [`worker_policy`] over
/// [`crate::core::session_launch::launch_sandbox_inputs`] and
/// [`resolve_memory_store_deny`]; there is no
/// tmux refusal, since every socket is allowed. With `opted_in`, the opt-in
/// launch of the agent role
/// ([`crate::core::claude_sandbox::opted_in_launch_sandbox`], unchanged)
/// plus the same deny.
///
/// # Errors
///
/// The opt-in launch's refusal; a tier that loosens the deny; with no
/// `home` the launch is refused, never started unsandboxed.
///
/// Test: `a_worker_payload_denies_the_store_under_the_override_14843`,
/// `a_tier_that_loosens_the_deny_refuses_the_worker_launch_14843`,
/// `a_worker_cannot_write_its_settings_tiers_14843`,
/// `the_hook_binary_real_path_is_in_deny_write_14843`,
/// `an_mcp_server_binary_is_in_deny_write_14843`,
/// `the_host_list_override_is_in_deny_write_14843`.
pub fn worker_launch_sandbox_in(
    opted_in: bool,
    workspace_tmux: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
    config_dir: Option<&Path>,
) -> Result<Value, String> {
    let home = home.ok_or_else(|| {
        NoHomeForSandbox {
            workspace: workspace.to_path_buf(),
        }
        .to_string()
    })?;
    let store = resolve_memory_store_deny();
    // See #14843: a tier the worker or a repo wrote must not undo the deny.
    refuse_loosened_deny(
        &worker_tier_files(workspace, home, config_dir),
        home,
        &store,
    )?;
    let mut settings = worker_settings_files(workspace, home, config_dir);
    // See #14843 (H1): the program of a hook, MCP or daemon command, and its shadows.
    settings.extend(protected_binaries(workspace, home, config_dir));
    // See #14843 (H2): nor the host-list override the next launch reads.
    let domains_override = crate::core::worker_domains::override_path();
    settings.extend(domains_override.as_deref().map(real_path));
    settings.sort();
    settings.dedup();
    if !opted_in {
        let mut inputs = crate::core::session_launch::launch_sandbox_inputs(workspace, home);
        inputs.memory_store_deny = store;
        let domains = crate::core::worker_domains::worker_allowed_domains(); // See #14843
        return Ok(worker_policy(&inputs, &settings, &domains));
    }
    let role = SandboxRole::Agent;
    let opt_in = crate::core::claude_sandbox::opted_in_launch_sandbox;
    let mut payload = opt_in(true, workspace_tmux, role, workspace, Some(home))
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "the opt-in launch built no sandbox payload".to_owned())?;
    add_store_deny(&mut payload, &store, &settings);
    Ok(payload)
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
/// Code's write allowlist and network proxy are not in it. For the narrow
/// worker policy the entries are the store paths alone, so the kit's probe
/// is `ls <data dir>/palaces`: refused inside, listed outside.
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
