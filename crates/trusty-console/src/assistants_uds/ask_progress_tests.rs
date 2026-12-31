//! The live step stream's checks, offline (#14098).
//!
//! The route cases (header gating, the stream, a daemon hang-up) run through
//! the real router in `tests/assistants_ask.rs`.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::ask::{AskFailure, AskLimits};
use super::ask_progress::{
    MAX_TOOL_NAME_LEN, OpenSteps, StepEvent, StepKind, StepState, activity_of, wanted,
};
use super::owner_origin::AskIdentity;

/// The daemon source the mirror follows.
const DAEMON_ACTIVITY: &str = "trusty-assistants/src/ask/daemon/activity.rs";

fn event(kind: StepKind, state: StepState, name: Option<&str>) -> StepEvent {
    StepEvent {
        kind,
        state,
        name: name.map(str::to_string),
        at_ms: 5,
        ms: None,
    }
}

#[test]
fn only_the_header_value_1_asks_for_the_stream() {
    let mut headers = HeaderMap::new();
    assert!(!wanted(&headers));
    for (value, want) in [("1", true), ("0", false), ("true", false), (" 1", false)] {
        headers.insert("X-TA-Progress", HeaderValue::from_static(value));
        assert_eq!(wanted(&headers), want, "{value:?}");
    }
}

#[test]
fn an_activity_line_is_checked_and_a_reply_line_is_not_one() {
    let ok = br#"{"activity":{"kind":"tool","state":"done","name":"gmail_search","at_ms":3,"ms":2,"args":"x"}}"#;
    let got = activity_of(ok).expect("an activity line").expect("valid");
    assert_eq!(got.name.as_deref(), Some("gmail_search"));
    assert_eq!(
        serde_json::to_value(&got).expect("json"),
        json!({"kind": "tool", "state": "done", "name": "gmail_search", "at_ms": 3, "ms": 2})
    );
    let long = "x".repeat(MAX_TOOL_NAME_LEN + 1);
    for bad in [
        json!({"activity": {"kind": "tool", "state": "done", "name": "a b", "at_ms": 3}}),
        json!({"activity": {"kind": "tool", "state": "done", "name": long, "at_ms": 3}}),
        json!({"activity": {"kind": "secret", "state": "done", "at_ms": 3}}),
        json!({"activity": "text"}),
    ] {
        assert_eq!(activity_of(bad.to_string().as_bytes()), Some(None), "{bad}");
    }
    let reply = br#"{"protocol":1,"daemon_pid":9,"outcome":"answer","answer":"hi"}"#;
    assert_eq!(activity_of(reply), None);
    assert_eq!(activity_of(b"not json"), None);
}

#[test]
fn open_steps_settle_in_start_order_and_an_ended_step_is_gone() {
    let mut open = OpenSteps::default();
    open.track(&event(StepKind::Model, StepState::Running, None));
    open.track(&event(StepKind::Model, StepState::Done, None));
    open.track(&event(StepKind::Tool, StepState::Running, Some("a")));
    open.track(&event(StepKind::Tool, StepState::Running, Some("b")));
    open.track(&event(StepKind::Tool, StepState::Failed, Some("a")));
    let settled = open.settle(StepState::Failed);
    assert_eq!(
        settled,
        vec![event(StepKind::Tool, StepState::Failed, Some("b"))]
    );
    assert!(open.settle(StepState::Done).is_empty());
}

/// The console mirrors the daemon's event; a field or name rule that drifts
/// fails here.
#[test]
fn the_mirrored_event_matches_the_daemon_source() {
    let path = trusty_common::test_harness::test_repo_root()
        .expect("the running checkout's workspace root")
        .join("crates")
        .join(DAEMON_ACTIVITY);
    let text = std::fs::read_to_string(&path).expect("read the daemon source");
    for needle in [
        "pub kind: StepKind,",
        "pub state: StepState,",
        "pub name: Option<String>,",
        "pub at_ms: u64,",
        "pub ms: Option<u64>,",
        "pub activity: StepEvent,",
        &format!("pub const MAX_TOOL_NAME_LEN: usize = {MAX_TOOL_NAME_LEN};"),
        "#[serde(rename_all = \"snake_case\")]\npub enum StepKind {\n    /// One model request.\n    Model,\n    /// One tool call.\n    Tool,\n}",
        "    Running,",
        "    Done,",
        "    Failed,",
    ] {
        assert!(
            text.contains(needle),
            "`{needle}` is not in {}",
            path.display()
        );
    }
}

/// A fake daemon on a fresh socket that writes `lines` after the request.
fn daemon(
    lines: Vec<u8>,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    tokio::task::JoinHandle<Value>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let socket = dir.path().join("ask.sock");
    let listener = UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read)
            .read_line(&mut line)
            .await
            .expect("read");
        write.write_all(&lines).await.expect("write");
        serde_json::from_str(&line).expect("request is JSON")
    });
    (dir, socket, task)
}

/// Why: #14098 — the exchange hands each step line to the sink and reads
/// the reply line after them; without a sink a step line is a bad reply.
#[tokio::test]
async fn the_exchange_hands_step_lines_to_the_sink_then_reads_the_reply() {
    let lines = concat!(
        r#"{"activity":{"kind":"model","state":"running","at_ms":1}}"#,
        "\n",
        r#"{"protocol":1,"daemon_pid":9,"outcome":"answer","answer":"hi"}"#,
        "\n"
    );
    let (_dir, socket, task) = daemon(lines.as_bytes().to_vec());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let answered = super::ask::ask_socket_with_surface(
        &socket,
        "q",
        None,
        None,
        None,
        Vec::new(),
        None,
        Vec::new(),
        AskIdentity::UNNAMED,
        false,
        AskLimits::default(),
        Some(&tx),
    )
    .await
    .expect("answered");
    assert_eq!(answered.answer, "hi");
    let request = task.await.expect("daemon");
    assert_eq!(request["progress"], true);
    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("an event")
        .expect("open");
    assert_eq!(
        got,
        event(StepKind::Model, StepState::Running, None).with_at(1)
    );

    let (_dir, socket, task) = daemon(lines.as_bytes().to_vec());
    let plain = super::ask::ask_socket(&socket, "q", None, None, AskLimits::default()).await;
    assert!(
        matches!(
            plain,
            Err(AskFailure::BadReply(_)) | Err(AskFailure::ProtocolMismatch { .. })
        ),
        "{plain:?}"
    );
    assert!(task.await.expect("daemon").get("progress").is_none());
}

trait WithAt {
    fn with_at(self, at_ms: u64) -> Self;
}

impl WithAt for StepEvent {
    fn with_at(self, at_ms: u64) -> Self {
        Self { at_ms, ..self }
    }
}
