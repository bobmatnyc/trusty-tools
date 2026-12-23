//! The words for a stale trusty-* MCP server (#12715): the prompt-hook notice
//! and the `tm doctor` rows.
//!
//! Why: the hook and the doctor must name the same fix, so both render from
//! one place.
//! What: [`fix_text`] — reload the server in the session (`/mcp`, select the
//! server, Reconnect), or, for a tm-managed session with a tmux name, restart
//! it with `tm session restart <name>`. [`notice_json`] is the
//! `UserPromptSubmit` response; [`doctor_rows`] one `Warn` row per drift.
//! #13370: a server whose version could not be verified gets its own line and
//! row, naming the probe budget and the check to run. #13377: so does one
//! whose probe failed, naming the failed arm (`Wait`, `PipeHeldOpen`).
//! Automatic restart is out of scope.
//! Test: `mcp_version_drift_tests.rs`.

use serde_json::{Value, json};

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::mcp_version_drift::{Check, Drift, Unverified, UnverifiedReason};

/// Stable `tm doctor` row name.
pub const CHECK_NAME: &str = "mcp_version_drift";

/// The fix for one drift, with the exact command for each route that applies.
///
/// Test: `a_binary_replaced_under_a_running_server_is_reported`.
pub fn fix_text(drift: &Drift) -> String {
    fix_for(&drift.server, drift.session_name.as_deref())
}

/// The fix for `server` in the session named `session_name`, if any.
fn fix_for(server: &str, session_name: Option<&str>) -> String {
    let reload = format!(
        "reload the MCP server: run `/mcp` in the session, select `{server}`, choose Reconnect"
    );
    match session_name {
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

/// One line naming an unverified server, why, and what to do.
///
/// Test: `a_probe_timeout_is_reported_not_passed`,
/// `a_probe_wait_error_is_reported_in_the_doctor_row`.
// #13370: a timed-out probe is reported, never passed as "no drift".
fn unverified_line(u: &Unverified) -> String {
    let fix = fix_for(&u.server, u.session_name.as_deref());
    let bin = u.binary.display();
    match &u.reason {
        UnverifiedReason::TimedOut(budget) => format!(
            "MCP server `{}`: tm could not verify its version: `{bin} --version` did not \
             answer within {} ms, so a stale server may go unreported. Check: run \
             `{bin} --version`; if it is newer than the version the server started with, {fix}.",
            u.server,
            budget.as_millis()
        ),
        // #13377: a failed probe names its arm, never passes silently.
        UnverifiedReason::ProbeFailed(failure) => format!(
            "MCP server `{}`: tm could not verify its version: `{bin} --version` {failure}, \
             so a stale server may go unreported. Check: run `{bin} --version`; if it is \
             newer than the version the server started with, {fix}.",
            u.server
        ),
        UnverifiedReason::LaunchUnknown(installed) => format!(
            "MCP server `{}`: tm could not read the version it launched with (its \
             `--version` probe timed out or failed) and {installed} is installed now, so it \
             may be stale. Fix: {fix}.",
            u.server
        ),
    }
}

/// The notice text for `check`, `None` when there is nothing to report.
pub fn notice_text(check: &Check) -> Option<String> {
    let mut parts = Vec::new();
    if !check.drifts.is_empty() {
        let lines: Vec<String> = check.drifts.iter().map(drift_line).collect();
        parts.push(format!(
            "Stale MCP server (#12715): this session launched before an upgrade.\n{}",
            lines.join("\n")
        ));
    }
    if !check.unverified.is_empty() {
        let lines: Vec<String> = check.unverified.iter().map(unverified_line).collect();
        parts.push(format!(
            "MCP server version not verified (#13370).\n{}",
            lines.join("\n")
        ));
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// The `UserPromptSubmit` hook response for `check`: `systemMessage` for the
/// user, `additionalContext` for the model. `None` when there is nothing to
/// report.
///
/// Test: `equal_versions_raise_no_notice_and_no_row`.
pub fn notice_json(event: &str, check: &Check) -> Option<Value> {
    let text = notice_text(check)?;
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

/// One `Warn` row per drift and per unverified server, naming the session,
/// server and the fix. Empty when there is nothing to report.
///
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `equal_versions_raise_no_notice_and_no_row`,
/// `a_probe_timeout_is_reported_not_passed`,
/// `a_probe_wait_error_is_reported_in_the_doctor_row`.
pub fn doctor_rows(check: &Check) -> Vec<DoctorCheck> {
    let row = |session_name: &Option<String>, session_id: &str, line: String| {
        let session = session_name.as_deref().unwrap_or(session_id);
        DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Warn,
            format!("session `{session}`: {line}"),
        )
    };
    let drifts = check
        .drifts
        .iter()
        .map(|d| row(&d.session_name, &d.session_id, drift_line(d)));
    let unverified = check
        .unverified
        .iter()
        .map(|u| row(&u.session_name, &u.session_id, unverified_line(u)));
    drifts.chain(unverified).collect()
}
