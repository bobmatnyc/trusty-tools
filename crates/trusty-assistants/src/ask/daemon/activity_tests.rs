//! The live step lines of a daemon turn, over a real daemon socket (#14098).
//!
//! Why: the chat clients showed no sign of work before the answer, because
//! the daemon sent one reply line and no step event.
//! What: each turn test serves a daemon with the scripted adapter, sends one
//! raw request and reads every line until the daemon closes the connection.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::activity::{
    self, ActivityLine, MAX_TOOL_NAME_LEN, Sink, StepEvent, StepKind, StepState, UNNAMED_TOOL,
    safe_tool_name,
};
use super::{factory, own_uid, serve, short_dir};
use crate::ask::OKG_SEARCH_TOOL_NAME;
use crate::ask::daemon::instance_socket_in;
use crate::ask::tests::{Scripted, empty_servers, instance, text, tool_call};

/// Every line one request gets, until the daemon closes the connection.
async fn all_lines(socket: &Path, request: &Value) -> Vec<Value> {
    let stream = trusty_common::uds::connect_hardened(socket)
        .await
        .expect("connect");
    let (mut read, mut write) = stream.into_split();
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    let mut raw = String::new();
    read.read_to_string(&mut raw).await.expect("read");
    drop(write);
    raw.lines()
        .map(|l| serde_json::from_str(l).expect("one JSON value per line"))
        .collect()
}

/// One turn with `script` and the request `extra` fields; every line back.
async fn turn(script: Vec<trusty_code::llm::ChatResponse>, extra: Value) -> Vec<Value> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(script));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;
    let mut request = json!({"protocol": 1, "question": "QUESTION14098 find x"});
    if let (Some(request), Some(extra)) = (request.as_object_mut(), extra.as_object()) {
        request.extend(extra.clone());
    }
    let lines = all_lines(&socket, &request).await;
    running.finish().await;
    lines
}

/// `(kind, state, name)` of each activity line, in order.
fn steps(lines: &[Value]) -> Vec<(String, String, Option<String>)> {
    lines
        .iter()
        .filter_map(|l| l.get("activity"))
        .map(|a| {
            (
                a["kind"].as_str().expect("kind").to_string(),
                a["state"].as_str().expect("state").to_string(),
                a["name"].as_str().map(str::to_string),
            )
        })
        .collect()
}

fn step(kind: &str, state: &str, name: Option<&str>) -> (String, String, Option<String>) {
    (kind.into(), state.into(), name.map(str::to_string))
}

/// Why: #14098 requirement 1 — the model start, the tool start and finish
/// and the next model call reach the client in order, before the reply.
#[tokio::test]
async fn a_progress_turn_writes_model_and_tool_events_in_order() {
    let script = vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "SECRETARG14098" })),
        text("ANSWER14098"),
    ];
    let lines = turn(script, json!({"progress": true})).await;
    let tool = Some(OKG_SEARCH_TOOL_NAME);
    let got = steps(&lines);
    assert_eq!(got.len(), 6, "{lines:#?}");
    assert_eq!(got[0], step("model", "running", None));
    assert_eq!(got[1], step("model", "done", None));
    assert_eq!(got[2], step("tool", "running", tool));
    // The tool itself may fail offline; it settles either way.
    assert_eq!((got[3].0.as_str(), got[3].2.as_deref()), ("tool", tool));
    assert_ne!(got[3].1, "running", "{lines:#?}");
    assert_eq!(got[4], step("model", "running", None));
    assert_eq!(got[5], step("model", "done", None));
    let last = lines.last().expect("a reply line");
    assert_eq!(last["answer"], "ANSWER14098", "the reply line is last");
    assert_eq!(
        lines.len(),
        7,
        "six step lines and one reply line: {lines:#?}"
    );
    for line in &lines[..6] {
        let text = line.to_string();
        assert!(!text.contains("SECRETARG14098"), "{text}");
        assert!(!text.contains("QUESTION14098"), "{text}");
        assert!(!text.contains("ANSWER14098"), "{text}");
    }
}

/// Why: #14098 requirement 1 — a client that did not ask gets the reply line
/// alone, as before.
#[tokio::test]
async fn a_turn_without_progress_writes_only_its_reply_line() {
    for extra in [json!({}), json!({"progress": false})] {
        let script = vec![
            tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
            text("ANSWER14098"),
        ];
        let lines = turn(script, extra).await;
        assert_eq!(lines.len(), 1, "{lines:#?}");
        assert_eq!(lines[0]["answer"], "ANSWER14098");
        assert!(lines[0].get("activity").is_none());
    }
}

/// Why: #14098 requirement 1 — a model call that fails settles as failed
/// before the error reply, so no client is left with an open step.
#[tokio::test]
async fn a_failed_model_call_settles_its_step_before_the_error_reply() {
    let lines = turn(Vec::new(), json!({"progress": true})).await;
    assert_eq!(
        steps(&lines),
        vec![
            step("model", "running", None),
            step("model", "failed", None)
        ],
        "{lines:#?}"
    );
    assert_eq!(lines.last().expect("reply")["outcome"], "error");
}

/// Why: #14098 — a step cut off by a drop still sends its end.
#[tokio::test]
async fn a_dropped_step_settles_as_failed() {
    let (sink, mut events) = Sink::channel();
    let open = activity::open_on(Some(sink), StepKind::Tool, Some("mcp__gw__gmail_search"));
    drop(open);
    let running = events.recv().await.expect("running");
    let failed = events.recv().await.expect("failed");
    assert_eq!(running.state, StepState::Running);
    assert_eq!(running.ms, None);
    assert_eq!(failed.state, StepState::Failed);
    assert_eq!(failed.name.as_deref(), Some("gmail_search"));
    assert!(failed.ms.is_some());
    assert!(activity::open_on(None, StepKind::Model, None).is_none());
}

#[test]
fn a_tool_name_loses_its_mcp_prefix_and_odd_names_are_unnamed() {
    assert_eq!(
        safe_tool_name("mcp__gworkspace__gmail_search"),
        "gmail_search"
    );
    assert_eq!(
        safe_tool_name("mcp__metro-north__get_train_schedule"),
        "get_train_schedule"
    );
    assert_eq!(safe_tool_name("okg_search"), "okg_search");
    assert_eq!(safe_tool_name("/private/path"), UNNAMED_TOOL);
    assert_eq!(safe_tool_name("a b"), UNNAMED_TOOL);
    assert_eq!(safe_tool_name(""), UNNAMED_TOOL);
    assert_eq!(
        safe_tool_name(&"x".repeat(MAX_TOOL_NAME_LEN + 1)),
        UNNAMED_TOOL
    );
}

#[test]
fn an_event_line_carries_kind_state_name_and_ms_only() {
    let line = ActivityLine {
        activity: StepEvent {
            kind: StepKind::Tool,
            state: StepState::Done,
            name: Some("gmail_search".into()),
            at_ms: 12,
            ms: Some(3),
        },
    };
    assert_eq!(
        serde_json::to_value(&line).expect("json"),
        json!({"activity": {"kind": "tool", "state": "done", "name": "gmail_search", "at_ms": 12, "ms": 3}})
    );
    let model = StepEvent {
        kind: StepKind::Model,
        state: StepState::Running,
        name: None,
        at_ms: 0,
        ms: None,
    };
    assert_eq!(
        serde_json::to_value(&model).expect("json"),
        json!({"kind": "model", "state": "running", "at_ms": 0})
    );
}
