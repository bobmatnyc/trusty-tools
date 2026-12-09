//! The words for a stale trusty-* MCP server (#12715): the prompt-hook notice
//! and the `tm doctor` rows.
//!
//! Why: the hook and the doctor must name the same fix, so both render from
//! one place.
//! What: [`fix_text`] — reload the server in the session (`/mcp`, select the
//! server, Reconnect), or, for a tm-managed session with a tmux name, restart
//! it with `tm session restart <name>`. [`notice_json`] is the
//! `UserPromptSubmit` response; [`doctor_rows`] one `Warn` row per drift.
//! Automatic restart is out of scope.
//! Test: `mcp_version_drift_tests.rs`.

use serde_json::{Value, json};

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::mcp_version_drift::Drift;

/// Stable `tm doctor` row name.
pub const CHECK_NAME: &str = "mcp_version_drift";

/// The fix for one drift, with the exact command for each route that applies.
///
/// Test: `a_binary_replaced_under_a_running_server_is_reported`.
pub fn fix_text(drift: &Drift) -> String {
    let reload = format!(
        "reload the MCP server: run `/mcp` in the session, select `{}`, choose Reconnect",
        drift.server
    );
    match &drift.session_name {
        Some(name) => format!("{reload}; or restart the session: `tm session restart {name}`"),
        None => format!("{reload}; or restart the session: exit `claude` and relaunch it"),
    }
}

/// One line naming the server, both versions and the fix.
fn drift_line(drift: &Drift) -> String {
    format!(
        "MCP server `{}` is running {} but {} is installed. Fix: {}.",
        drift.server,
        drift.running,
        drift.installed,
        fix_text(drift)
    )
}

/// The notice text for `drifts`, `None` when there are none.
pub fn notice_text(drifts: &[Drift]) -> Option<String> {
    if drifts.is_empty() {
        return None;
    }
    let lines: Vec<String> = drifts.iter().map(drift_line).collect();
    Some(format!(
        "Stale MCP server (#12715): this session launched before an upgrade.\n{}",
        lines.join("\n")
    ))
}

/// The `UserPromptSubmit` hook response for `drifts`: `systemMessage` for the
/// user, `additionalContext` for the model. `None` when there are no drifts.
///
/// Test: `equal_versions_raise_no_notice_and_no_row`.
pub fn notice_json(event: &str, drifts: &[Drift]) -> Option<Value> {
    let text = notice_text(drifts)?;
    Some(json!({
        "systemMessage": text,
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": text,
        }
    }))
}

/// Merge `notice` into an existing hook response `base`, if any.
///
/// What: the notice's `systemMessage` is set and its context appended after
/// `base`'s `additionalContext` on a new line.
/// Test: `a_notice_merges_after_the_task_stamp`.
pub fn merge_notice(base: Option<Value>, notice: Option<Value>) -> Option<Value> {
    let (mut base, notice) = match (base, notice) {
        (base, None) => return base,
        (None, notice) => return notice,
        (Some(b), Some(n)) => (b, n),
    };
    let extra = notice["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let joined = match base["hookSpecificOutput"]["additionalContext"].as_str() {
        Some(prior) if !prior.is_empty() => format!("{prior}\n{extra}"),
        _ => extra,
    };
    base["hookSpecificOutput"]["additionalContext"] = Value::String(joined);
    base["systemMessage"] = notice["systemMessage"].clone();
    Some(base)
}

/// One `Warn` row per drift, naming the session, server, both versions and
/// the fix. Empty when nothing is stale.
///
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `equal_versions_raise_no_notice_and_no_row`.
pub fn doctor_rows(drifts: &[Drift]) -> Vec<DoctorCheck> {
    drifts
        .iter()
        .map(|d| {
            let session = d.session_name.as_deref().unwrap_or(&d.session_id);
            DoctorCheck::new(
                CHECK_NAME,
                CheckStatus::Warn,
                format!("session `{session}`: {}", drift_line(d)),
            )
        })
        .collect()
}
