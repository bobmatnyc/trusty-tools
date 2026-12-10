//! The permission status report: three TCC permissions, read without a prompt (#13162).
//!
//! Why: an operator or agent otherwise learns a permission is missing only
//! from a failed action. cua-driver 0.23.2's `check_permissions` reports
//! Accessibility and Screen Recording but not Event Synthesizing.
//! What: the agent calls the driver tool [`DRIVER_TOOL`] (FILTER row, named in
//! the grant, uncounted). The broker never forwards the agent's arguments: it
//! sends [`driver_args`], which asks for the read-only status. [`report`]
//! maps the driver's booleans and the broker's own
//! `CGPreflightPostEventAccess` ([`crate::host::HostProbe::post_event_access`])
//! to `granted`, `denied` or `unknown`. A preflight never prompts; the
//! request APIs are never called. Event Synthesizing is the broker process's
//! status, since macOS exposes no public preflight of another process; the
//! reply names whose status each entry is. The broker posts no input events
//! itself, so its Event Synthesizing status neither gates nor predicts
//! whether the driver can deliver input; [`EVENT_SYNTHESIZING_NOTE`] says so
//! in every report.
//! Test: `tests/permissions.rs`.

use serde_json::{Map, Value, json};

use crate::policy::{PolicyError, Scope};

/// The driver tool the report is built on.
pub const DRIVER_TOOL: &str = "check_permissions";

/// The only daemon arguments of a permission check: status only, no prompt,
/// no ScreenCaptureKit probe.
pub fn driver_args() -> Value {
    json!({"prompt": false, "probe_direct_capture": false})
}

/// FILTER check: only the driver's two prompt flags may be named (fail closed).
///
/// `no_prompt` runs first and refuses either flag when true.
/// Test: `permission_args_refuse_unknown_keys`.
pub fn permission_args(args: &Map<String, Value>, _: &Scope) -> Result<(), PolicyError> {
    match args
        .keys()
        .find(|k| !matches!(k.as_str(), "prompt" | "probe_direct_capture"))
    {
        Some(extra) => Err(PolicyError {
            code: "bad_args",
            detail: format!("{extra} is not allowed"),
        }),
        None => Ok(()),
    }
}

/// `granted` for true, `denied` for false, `unknown` for anything else.
///
/// Test: `status_maps_each_value`.
pub fn status(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "granted",
        Some(false) => "denied",
        None => "unknown",
    }
}

/// The caveat every report carries beside `event_synthesizing` (#13162).
///
/// Why: an agent could read `granted` as "input will work" or `denied` as
/// "input will fail"; neither follows, since the driver posts the events.
pub const EVENT_SYNTHESIZING_NOTE: &str = "event_synthesizing is the broker's own status; \
     the broker posts no input, so this value does not gate or predict the driver's input";

/// The agent's report from the driver's `check_permissions` result and the
/// broker's post-event preflight.
///
/// What: `accessibility` and `screen_recording` come from the driver's
/// `structuredContent` booleans of the same names; a missing or non-boolean
/// value is `unknown`. `event_synthesizing` is `post_event`. `subjects` says
/// whose permission each entry is; `notes.event_synthesizing` is
/// [`EVENT_SYNTHESIZING_NOTE`]. Nothing else of the driver reply is kept.
/// Postcondition: each of the three entries is `granted`, `denied` or `unknown`.
/// Test: `report_maps_each_status`.
pub fn report(driver_result: &Value, post_event: Option<bool>) -> Value {
    let flag = |k: &str| {
        driver_result
            .pointer(&format!("/structuredContent/{k}"))
            .and_then(Value::as_bool)
    };
    let sc = json!({
        "accessibility": status(flag("accessibility")),
        "screen_recording": status(flag("screen_recording")),
        "event_synthesizing": status(post_event),
        "subjects": {"accessibility": "driver", "screen_recording": "driver",
            "event_synthesizing": "broker"},
        "notes": {"event_synthesizing": EVENT_SYNTHESIZING_NOTE},
    });
    json!({"content": [{"type": "text", "text": sc.to_string()}], "structuredContent": sc})
}
