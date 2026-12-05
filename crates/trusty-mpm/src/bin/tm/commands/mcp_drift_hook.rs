//! Process glue for the stale-MCP-server check (#12715).
//!
//! Why: the decision lives in `trusty_mpm::core::mcp_version_drift`; this
//! module supplies the live inputs — the hook's `claude` ancestor, its tmux
//! session name, the session's configured servers — and the `tm doctor` rows.
//! What: [`on_session_start`] writes the launch record, [`on_session_end`]
//! removes it, [`prompt_notice`] is the `UserPromptSubmit` notice and
//! [`doctor_rows`] the doctor rows. Every arm is fail-open: an error is one
//! stderr line, never a notice and never a blocked turn.
//! Test: `core::mcp_version_drift` unit tests;
//! `tests/tm_hook_mcp_drift_12715.rs` end to end through the binary.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_mpm::core::doctor::DoctorCheck;
use trusty_mpm::core::mcp_version_drift::{self as drift, ClaudeIdentity};
use trusty_mpm::core::mcp_version_drift_render as render;

/// The `claude` this hook runs under, if the process table shows one.
fn current_claude() -> Option<ClaudeIdentity> {
    trusty_mpm::core::twin_arming::nearest_claude_ancestor(std::process::id())
        .ok()
        .flatten()
        .map(|c| ClaudeIdentity {
            pid: c.pid,
            start_time: c.start_time,
        })
}

/// The tmux session name of this hook's pane, if any.
fn session_name() -> Option<String> {
    let pane: OsString = std::env::var_os("TMUX_PANE")?;
    trusty_mpm::core::turn_task_stamp::tmux_session(&pane)
}

/// The session's configured trusty-* stdio servers, for the hook's cwd.
fn servers(cwd: &Path) -> Vec<(String, PathBuf)> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let composed = trusty_mpm::core::session_mcp_scope::session_mcp_path(cwd);
    drift::session_servers(
        cwd,
        config_dir.as_deref(),
        composed.as_deref().filter(|p| p.is_file()),
        drift::hook_path_env().as_deref(),
    )
}

/// The hook's cwd: the payload's `cwd`, else the process cwd.
fn hook_cwd(payload: Option<&Value>) -> Option<PathBuf> {
    payload
        .and_then(|p| p["cwd"].as_str())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
}

/// `SessionStart`: record the versions this session's servers launch with.
///
/// What: only for `source` `startup`/`resume` (a new `claude` process);
/// `clear`/`compact` keep the running servers. Fail-open.
/// Test: `tests/tm_hook_mcp_drift_12715.rs`.
pub(crate) fn on_session_start(session_id: &str, payload: Option<&Value>) {
    let source = payload
        .and_then(|p| p["source"].as_str())
        .unwrap_or("startup");
    if !matches!(source, "startup" | "resume") {
        return;
    }
    let (Some(dir), Some(cwd)) = (drift::records_dir(), hook_cwd(payload)) else {
        return;
    };
    let result = drift::write_launch_record(
        &dir,
        session_id,
        session_name(),
        current_claude(),
        &servers(&cwd),
        drift::probe_installed_version,
    );
    if let Err(e) = result {
        eprintln!("trusty-mpm: mcp version record skipped (#12715): {e}");
    }
}

/// `SessionEnd`: drop the session's record. Fail-open.
pub(crate) fn on_session_end(session_id: &str) {
    if let Some(dir) = drift::records_dir()
        && let Err(e) = drift::remove_record(&dir, session_id)
    {
        eprintln!("trusty-mpm: mcp version record not removed (#12715): {e}");
    }
}

/// `UserPromptSubmit`: the stale-server notice for this session, if any.
///
/// What: [`drift::on_prompt`] over the live inputs, rendered by
/// [`render::notice_json`]. `None` for no session id, no state dir, an error
/// (logged) or no drift.
/// Test: `tests/tm_hook_mcp_drift_12715.rs`.
pub(crate) fn prompt_notice(payload: &Value) -> Option<Value> {
    let session_id = payload["session_id"].as_str().filter(|s| !s.is_empty())?;
    let dir = drift::records_dir()?;
    let cwd = hook_cwd(Some(payload))?;
    let event = payload["hook_event_name"]
        .as_str()
        .unwrap_or("UserPromptSubmit");
    match drift::on_prompt(
        &dir,
        session_id,
        session_name(),
        current_claude(),
        || servers(&cwd),
        drift::probe_installed_version,
    ) {
        Ok(found) => render::notice_json(event, &found),
        Err(e) => {
            eprintln!("trusty-mpm: mcp version check skipped (#12715): {e}");
            None
        }
    }
}

/// `tm doctor`'s stale-MCP-server rows: one per drift in a live session.
///
/// What: a record counts when its `claude` pid still runs with the recorded
/// start time. No drift, no row.
/// Test: `doctor_skips_a_record_whose_claude_is_gone` (core).
pub(crate) fn doctor_rows() -> Vec<DoctorCheck> {
    let Some(dir) = drift::records_dir() else {
        return Vec::new();
    };
    let is_live = |c: &ClaudeIdentity| {
        trusty_mpm::core::twin_arming::process_facts(c.pid)
            .is_ok_and(|f| f.start_time == c.start_time)
    };
    let found = drift::live_drifts(&dir, is_live, drift::probe_installed_version);
    render::doctor_rows(&found)
}
