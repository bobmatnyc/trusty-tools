//! The changing steps of `tctl uninstall`, and their dry-run plan (#13842).
//!
//! Why: each step is one fact the issue names, and each can fail on its own;
//! keeping one function per step lets a test fail exactly one of them.
//! What: [`evict`], [`remove_binaries`], [`mise_reshim`], [`forget_record`],
//! [`mcp_project`], [`mcp_tm`] and [`final_check`], each returning one report
//! [`Step`]; [`plan`] describes them without running any.
//! Test: `uninstall_tests.rs`.

use std::path::{Path, PathBuf};

use super::preflight::{is_mise_shim, same_location, HitClass, Preflight};
use super::{Host, Step};
use crate::commands::content_step::RunOutput;
use crate::commands::service_bootstrap::{evict_retired_unit, BootstrapAction};

/// Step names, as the report and `--json` spell them.
pub(crate) const PREFLIGHT: &str = "preflight";
pub(crate) const EVICT: &str = "evict_launchd";
pub(crate) const REMOVE: &str = "remove_binaries";
pub(crate) const MISE: &str = "mise_reshim";
pub(crate) const FORGET: &str = "forget_record";
pub(crate) const MCP_PROJECT: &str = "mcp_project";
pub(crate) const MCP_TM: &str = "mcp_tm";
pub(crate) const FINAL: &str = "final_check";

/// The project MCP file in the current directory.
const MCP_FILE: &str = crate::commands::ensure::mcp_patch::MCP_FILE;

/// Step 2: boot out and delete the member's retired launchd units.
///
/// What: the same `evict_retired_unit` that `service_bootstrap::evict_retired_member`
/// wraps, over [`Host::service`]. A unit that would not go down fails the run.
/// Off macOS the real environment evicts nothing.
/// Test: `eviction_failure_exits_2_and_a_second_run_repairs_13842`.
pub(crate) fn evict(host: &Host<'_>, member: &str) -> Step {
    match evict_retired_unit(host.service, member) {
        BootstrapAction::Failed(why) => Step::failed(EVICT, why),
        BootstrapAction::Skipped(what) => Step::done(EVICT, what),
        other => Step::done(EVICT, other.note(member)),
    }
}

/// Every path step 3 may delete: the recorded paths, `<install_dir>/<member>`,
/// `~/.local/bin/<member>` (on PATH or not) and every tctl-owned PATH hit.
fn targets(host: &Host<'_>, pre: &Preflight, member: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = pre.recorded.clone();
    out.extend(host.install_dir.as_ref().map(|d| d.join(member)));
    out.push(host.legacy_bin_dir().join(member));
    out.extend(
        pre.hits
            .iter()
            .filter(|h| h.class == HitClass::TctlOwned)
            .map(|h| h.path.clone()),
    );
    let mut unique: Vec<PathBuf> = Vec::new();
    for path in out {
        if !unique.iter().any(|u| same_location(u, &path)) {
            unique.push(path);
        }
    }
    unique
}

/// Whether cargo can uninstall the crate: its metadata lists it and the binary
/// is still in `$CARGO_HOME/bin`. Cargo calls a listed but missing binary
/// "corrupt metadata" and exits 101, which would block every repair run.
fn cargo_can_uninstall(host: &Host<'_>, pre: &Preflight, member: &str) -> bool {
    pre.cargo_lists
        && host
            .install_dir
            .as_ref()
            .is_some_and(|d| std::fs::symlink_metadata(d.join(member)).is_ok())
}

/// Step 3: `cargo uninstall` when cargo can, then delete what is left.
///
/// What: deletes each target that is a regular file or symlink; leaves a
/// directory (the final check then names it). A failed `cargo uninstall` or
/// delete fails the run.
/// Test: `full_uninstall_removes_binaries_record_plist_and_mcp_13842`,
/// `cargo_uninstall_runs_only_when_cargo_can_13842`.
pub(crate) fn remove_binaries(host: &Host<'_>, pre: &Preflight, member: &str) -> Step {
    let mut notes: Vec<String> = Vec::new();
    if cargo_can_uninstall(host, pre, member) {
        let Some(cargo) = host.which("cargo") else {
            return Step::failed(
                REMOVE,
                format!(
                    "cargo's metadata lists {member} but cargo is not on PATH; run `cargo \
                     uninstall {member}`, then rerun"
                ),
            );
        };
        if let Err(why) = check(host.runner.run(&cargo, &["uninstall", member])) {
            return Step::failed(REMOVE, format!("`cargo uninstall {member}` failed: {why}"));
        }
        notes.push(format!("ran `cargo uninstall {member}`"));
    } else if pre.cargo_lists {
        notes.push(format!(
            "cargo's metadata still lists {member} but its binary is gone, so cargo cannot \
             uninstall it; `cargo install {member} --force` replaces that record"
        ));
    }
    let mut removed: Vec<String> = Vec::new();
    for path in targets(host, pre, member) {
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Step::failed(REMOVE, format!("{}: {e}", path.display())),
        };
        let kind = meta.file_type();
        if !(kind.is_file() || kind.is_symlink()) {
            notes.push(format!("left {}: not a file or symlink", path.display()));
            continue;
        }
        if let Err(e) = std::fs::remove_file(&path) {
            return Step::failed(REMOVE, format!("could not delete {}: {e}", path.display()));
        }
        removed.push(path.display().to_string());
    }
    if !removed.is_empty() {
        notes.insert(0, format!("deleted {}", removed.join(", ")));
    }
    if notes.is_empty() {
        Step::noop(REMOVE, "no binary to remove".into())
    } else if removed.is_empty() && !notes.iter().any(|n| n.starts_with("ran")) {
        Step::noop(REMOVE, notes.join("; "))
    } else {
        Step::done(REMOVE, notes.join("; "))
    }
}

/// Step 4: when preflight found a mise shim, `mise reshim` and look again.
///
/// What: a shim that still resolves afterwards fails the run, naming it.
/// Test: `mise_shim_is_cleared_by_reshim_13842`,
/// `mise_shim_that_still_resolves_exits_2_13842`.
pub(crate) fn mise_reshim(host: &Host<'_>, pre: &Preflight, member: &str) -> Step {
    let shims: Vec<&Path> = pre
        .hits
        .iter()
        .filter(|h| h.class == HitClass::MiseShim)
        .map(|h| h.path.as_path())
        .collect();
    if shims.is_empty() {
        return Step::noop(MISE, "no mise shim on PATH".into());
    }
    let Some(mise) = host.which("mise") else {
        return Step::failed(
            MISE,
            format!(
                "a mise shim for {member} is on PATH ({}) but mise is not; run `mise reshim`, \
                 then rerun",
                shims[0].display()
            ),
        );
    };
    if let Err(why) = check(host.runner.run(&mise, &["reshim"])) {
        return Step::failed(MISE, format!("`mise reshim` failed: {why}"));
    }
    let still: Vec<String> = host
        .which_all(member)
        .into_iter()
        .filter(|p| is_mise_shim(host, p))
        .map(|p| p.display().to_string())
        .collect();
    if still.is_empty() {
        Step::done(MISE, "ran `mise reshim`; no shim is left".into())
    } else {
        Step::failed(
            MISE,
            format!(
                "after `mise reshim` a {member} shim still resolves: {}. A mise tool still \
                 provides it; remove that tool (`mise ls`), then rerun",
                still.join(", ")
            ),
        )
    }
}

/// Step 5: remove the member's install-record entry; the file is never deleted.
///
/// Test: `unwritable_record_exits_2_and_a_second_run_repairs_13842`,
/// `second_run_and_repair_run_exit_zero_13842`.
pub(crate) fn forget_record(host: &Host<'_>, member: &str) -> Step {
    let path = match &host.record_path {
        Ok(path) => path,
        Err(why) => return Step::failed(FORGET, format!("install record: {why}")),
    };
    match crate::commands::deployment_record::forget_member(path, member) {
        Ok(true) => Step::done(FORGET, format!("removed {member} from {}", path.display())),
        Ok(false) => Step::noop(FORGET, format!("the install record holds no {member}")),
        Err(why) => Step::failed(FORGET, why),
    }
}

/// Step 6a: drop the member's key from the current directory's `.mcp.json`.
///
/// What: every other key is kept; a file that does not parse fails the run
/// rather than being rewritten. Other projects' files are never touched.
/// Test: `full_uninstall_removes_binaries_record_plist_and_mcp_13842`.
pub(crate) fn mcp_project(host: &Host<'_>, member: &str) -> Step {
    let path = host.cwd.join(MCP_FILE);
    let mut doc = match read_mcp(&path) {
        Ok(Some(doc)) => doc,
        Ok(None) => return Step::noop(MCP_PROJECT, format!("no {}", path.display())),
        Err(why) => return Step::failed(MCP_PROJECT, why),
    };
    let removed = doc
        .get_mut("mcpServers")
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|servers| servers.remove(member))
        .is_some();
    if !removed {
        return Step::noop(
            MCP_PROJECT,
            format!("{} has no {member} entry", path.display()),
        );
    }
    match trusty_common::claude_config::write_json_atomic(&path, &doc) {
        Ok(()) => Step::done(
            MCP_PROJECT,
            format!("removed the {member} key from {}", path.display()),
        ),
        Err(e) => Step::failed(MCP_PROJECT, format!("{e:#}")),
    }
}

/// Reads a `.mcp.json`: `Ok(None)` when absent, `Err` when it is not an object.
pub(crate) fn read_mcp(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(doc) if doc.is_object() => Ok(Some(doc)),
        Ok(_) => Err(format!("{} is not a JSON object", path.display())),
        Err(e) => Err(format!("{} is not JSON: {e}", path.display())),
    }
}

/// Step 6b: `tm mcp remove <member>`, the user-wide entry.
///
/// What: skipped with a reason when tm is not on PATH; a failing tm fails the
/// run. tm answers 0 for an entry it does not have, so a rerun passes.
/// Test: `tm_failure_exits_2_and_a_second_run_repairs_13842`,
/// `absent_tm_is_skipped_with_a_reason_13842`.
pub(crate) fn mcp_tm(host: &Host<'_>, member: &str) -> Step {
    let Some(tm) = host.which("tm") else {
        return Step::skipped(
            MCP_TM,
            format!("tm is not on PATH, so no tm-wide {member} entry was removed"),
        );
    };
    match check(host.runner.run(&tm, &["mcp", "remove", member])) {
        Ok(out) => Step::done(MCP_TM, format!("tm: {}", out.stdout.trim())),
        Err(why) => Step::failed(
            MCP_TM,
            format!("`tm mcp remove {member}` failed: {why}; rerun once tm answers"),
        ),
    }
}

/// What still counts as the member being on the host, if anything.
///
/// What: a PATH hit (the PATH half of both `probe::resolve_binary_path` and
/// `stable_set::is_on_host`), else an executable at `<install_dir>/<member>`
/// (`resolve_binary_path`'s half), else any entry there, even a directory or a
/// dangling symlink (`is_on_host`'s half).
/// Test: `final_check_names_a_dangling_symlink_or_a_directory_13842`.
pub(crate) fn leftover(host: &Host<'_>, member: &str) -> Option<PathBuf> {
    use crate::commands::{probe::installed_executable, stable_set::present_in};
    if let Some(hit) = host.which(member) {
        return Some(hit);
    }
    let dir = host.install_dir.as_ref()?;
    installed_executable(dir, member).or_else(|| present_in(dir, member).then(|| dir.join(member)))
}

/// Step 7: nothing named `member` resolves and nothing sits in the install dir.
///
/// Test: `final_check_leftover_directory_exits_2_naming_it_13842`.
pub(crate) fn final_check(host: &Host<'_>, member: &str) -> Step {
    match leftover(host, member) {
        None => Step::done(
            FINAL,
            format!("nothing named {member} resolves on PATH or sits in the install dir"),
        ),
        Some(path) => Step::failed(
            FINAL,
            format!(
                "{} is still present, so the next bare `tctl upgrade` would reinstall \
                 {member}; remove it, then rerun",
                path.display()
            ),
        ),
    }
}

/// The dry-run plan: every changing step, described and not run.
///
/// Test: `dry_run_changes_nothing_and_lists_every_step_13842`.
pub(crate) fn plan(host: &Host<'_>, pre: &Preflight, member: &str) -> Vec<Step> {
    let labels = trusty_common::launchd_labels::retired_labels_for_member(member).join(", ");
    let mut remove: Vec<String> = targets(host, pre, member)
        .into_iter()
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .map(|p| p.display().to_string())
        .collect();
    if cargo_can_uninstall(host, pre, member) {
        remove.insert(0, format!("`cargo uninstall {member}`"));
    }
    let has_shim = pre.hits.iter().any(|h| h.class == HitClass::MiseShim);
    let recorded = match &host.record_path {
        Ok(path) => format!("remove {member} from {} if it is there", path.display()),
        Err(why) => format!("cannot: {why}"),
    };
    let tm = match host.which("tm") {
        Some(_) => format!("run `tm mcp remove {member}`"),
        None => "skip: tm is not on PATH".to_owned(),
    };
    vec![
        Step::planned(EVICT, format!("boot out and delete {labels} (macOS)")),
        Step::planned(
            REMOVE,
            if remove.is_empty() {
                "nothing to remove".to_owned()
            } else {
                remove.join(", ")
            },
        ),
        Step::planned(
            MISE,
            if has_shim {
                "run `mise reshim`"
            } else {
                "no mise shim"
            }
            .to_owned(),
        ),
        Step::planned(FORGET, recorded),
        Step::planned(
            MCP_PROJECT,
            format!(
                "remove the {member} key from {}",
                host.cwd.join(MCP_FILE).display()
            ),
        ),
        Step::planned(MCP_TM, tm),
        Step::planned(FINAL, format!("check nothing named {member} is left")),
    ]
}

/// `Ok` for a command that exited 0; otherwise its stderr (or stdout).
pub(crate) fn check(result: std::io::Result<RunOutput>) -> Result<RunOutput, String> {
    match result {
        Ok(out) if out.success => Ok(out),
        Ok(out) => {
            let text = if out.stderr.trim().is_empty() {
                out.stdout.trim()
            } else {
                out.stderr.trim()
            };
            Err(format!("exit {:?}: {text}", out.code))
        }
        Err(e) => Err(e.to_string()),
    }
}
