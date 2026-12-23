//! `calendar_availability` tool tests (#13773): what it reads, as whom, and
//! that an unread calendar is missing, never free.
//!
//! Why: the pure rules live in `availability_tests`; these check the tool's
//! calls through the recording fake and its result shape. Synthetic names.
//! Test: this module IS the test.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry};

use super::*;
use crate::ask::gw_backend::BackendError;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, RecordingCalendar, alpha_row, alpha_source};
use crate::assistants::{AssistantHome, AssistantInstanceId};

const OWNER_CAL: &str = "owner-cal@example.com";

fn row(id: &str, start: &str, end: &str) -> Value {
    json!({"id": id,
           "start": {"dateTime": format!("2026-12-07T{start}:00Z")},
           "end": {"dateTime": format!("2026-12-07T{end}:00Z")}})
}

/// Fixture A of #13773: window 09:00-12:00, 30 minutes, 10 minutes each side.
fn fixture_a_args() -> Value {
    json!({"start": "2026-12-07T09:00:00Z", "end": "2026-12-07T12:00:00Z",
           "duration_minutes": 30, "buffer_before_minutes": 10, "buffer_after_minutes": 10})
}

fn tool(
    owner: bool,
    lists: HashMap<String, Result<Value, BackendError>>,
) -> (tempfile::TempDir, Arc<RecordingCalendar>, AvailabilityTool) {
    let fake = Arc::new(RecordingCalendar {
        lists,
        ..RecordingCalendar::default()
    });
    let extra = if owner {
        format!("owner_calendar = \"{OWNER_CAL}\"\n")
    } else {
        String::new()
    };
    let (dir, source) = alpha_source(&alpha_row(&extra), Ok(true));
    (dir, fake.clone(), AvailabilityTool::new(source, fake))
}

/// Reads both calendars as the bound account over the window plus its buffer
/// reach, lists only, and returns fixture A's one slot.
#[tokio::test]
async fn the_tool_lists_both_calendars_with_buffer_reach() {
    let own = json!({"timeZone": "UTC", "items": [row("a", "08:30", "09:05"), row("c", "11:00", "12:00")]});
    let owner = json!({"timeZone": "UTC", "items": [row("b", "09:45", "10:10")]});
    let (_dir, fake, tool) = tool(
        true,
        HashMap::from([
            ("primary".to_string(), Ok(own)),
            (OWNER_CAL.to_string(), Ok(owner)),
        ]),
    );
    let result = tool.execute(fixture_a_args()).await;
    assert!(!result.is_error(), "{result:?}");
    let body: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(body["complete"], true);
    assert_eq!(body["calendars"], json!(["own", "owner"]));
    assert_eq!(
        body["slots"],
        json!([{"start": "2026-12-07T10:20:00+00:00", "end": "2026-12-07T10:50:00+00:00",
                "latest_start": "2026-12-07T10:20:00+00:00"}])
    );
    let calls = fake.calls();
    let seen: Vec<(&str, &str, &str)> = calls
        .iter()
        .map(|c| (c.op, c.account.as_str(), c.calendar_id.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("list", ALPHA_ACCOUNT, "primary"),
            ("list", ALPHA_ACCOUNT, OWNER_CAL)
        ]
    );
    assert_eq!(calls[0].fields["time_min"], "2026-12-07T08:50:00+00:00");
    assert_eq!(calls[0].fields["time_max"], "2026-12-07T12:10:00+00:00");
}

/// A failed owner read is reported as missing and withholds every slot; it
/// is not a tool error and not free time.
#[tokio::test]
async fn a_failed_owner_read_is_missing_not_free() {
    let (_dir, _fake, tool) = tool(
        true,
        HashMap::from([(OWNER_CAL.to_string(), Err(BackendError::Request))]),
    );
    let result = tool.execute(fixture_a_args()).await;
    assert!(!result.is_error(), "{result:?}");
    let body: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(body["complete"], false);
    assert_eq!(body["slots"], json!([]));
    assert_eq!(body["missing"][0]["calendar"], "owner");
}

/// Bad arguments refuse before any calendar call.
#[tokio::test]
async fn bad_tool_arguments_refuse_before_any_call() {
    let mut cases = Vec::new();
    for (key, value) in [
        ("calendar_id", json!("someone-else")),
        ("start", json!("tomorrow")),
        ("duration_minutes", json!(-5)),
        ("buffer_after_minutes", json!(2000)),
        ("end", json!("2026-12-30T00:00:00Z")),
        ("time_zone", json!("Mars/Base")),
    ] {
        let mut args = fixture_a_args();
        args[key] = value;
        cases.push(args);
    }
    let mut no_duration = fixture_a_args();
    no_duration
        .as_object_mut()
        .map(|m| m.remove("duration_minutes"));
    cases.push(no_duration);
    for args in cases {
        let (_dir, fake, tool) = tool(false, HashMap::new());
        let result = tool.execute(args.clone()).await;
        assert!(result.is_error(), "{args} -> {result:?}");
        assert!(fake.calls().is_empty(), "{args}: no call before validation");
    }
}

/// The description states the window-edge rule and that it reads only.
#[test]
fn the_schema_states_the_window_edge_rule() {
    let (_dir, _fake, tool) = tool(false, HashMap::new());
    let description = tool.schema()["function"]["description"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        description.contains("do not apply at the window's start or end"),
        "{description}"
    );
    assert!(description.contains("Reads only"), "{description}");
}

/// The tool registers under its const name and nothing else.
#[test]
fn register_availability_adds_exactly_the_named_tools() {
    let root = tempfile::tempdir().expect("tempdir");
    let id = AssistantInstanceId::new("alpha").expect("id");
    let home = AssistantHome::under(root.path().join("trusty-agents"), id);
    let mut registry = ToolRegistry::new();
    register_availability(&mut registry, &home);
    for name in AVAILABILITY_TOOLS {
        assert!(registry.contains(name), "{name}");
    }
    assert_eq!(registry.schemas().len(), AVAILABILITY_TOOLS.len());
}

/// #13773: with the own read failed and no `time_zone`, times use the owner
/// calendar's zone, never a silent UTC.
#[tokio::test]
async fn a_failed_own_read_takes_the_owner_calendars_zone() {
    let owner = json!({"timeZone": "America/New_York", "items": []});
    let (_dir, _fake, tool) = tool(
        true,
        HashMap::from([
            ("primary".to_string(), Err(BackendError::Request)),
            (OWNER_CAL.to_string(), Ok(owner)),
        ]),
    );
    let result = tool.execute(fixture_a_args()).await;
    assert!(!result.is_error(), "{result:?}");
    let body: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(body["time_zone"], "America/New_York");
    assert_eq!(body["window_start"], "2026-12-07T04:00:00-05:00");
    assert_eq!(body["complete"], false);
    assert_eq!(body["missing"][0]["calendar"], "own");
}

/// #13773: no zone from the argument or any calendar refuses, asking for
/// `time_zone`, rather than answering in UTC.
#[tokio::test]
async fn no_zone_anywhere_refuses_and_asks_for_time_zone() {
    let (_dir, _fake, tool) = tool(
        true,
        HashMap::from([
            ("primary".to_string(), Err(BackendError::Request)),
            (OWNER_CAL.to_string(), Ok(json!({"items": []}))),
        ]),
    );
    let result = tool.execute(fixture_a_args()).await;
    assert!(result.is_error(), "{result:?}");
    assert!(result.content().contains("give `time_zone`"), "{result:?}");
    let mut args = fixture_a_args();
    args["time_zone"] = json!("Europe/Berlin");
    let result = tool.execute(args).await;
    assert!(!result.is_error(), "{result:?}");
}
