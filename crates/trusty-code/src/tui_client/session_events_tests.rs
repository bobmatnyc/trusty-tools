//! Tests for [`super::EngineState::pump_session_events`]' reconnect (#6637).
//!
//! Why: `trusty_common::uds`'s stream contract says a stream ends on a
//! terminal FRAME and never on EOF, so a socket that closes mid-tail reports
//! `UdsRpcError::NoResponse` rather than a clean end. A client that treated
//! that as a finished turn would render a truncated answer as a complete one —
//! the exact Fail-Open branch the contract exists to close. This asserts the
//! pump reconnects instead, and re-requests from the `seq` it last forwarded.
//! What: a hand-rolled stub daemon on a real socket that answers the first
//! `session.events` with one frame and then hangs up mid-stream, and the second
//! with the terminal `SessionDone`. The second request's `after_seq` is
//! captured and asserted.
//!
//! #12453 (I2): a second stub replays a two-turn session log and pins that
//! turn two's request resumes from turn one's last `seq`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::unbounded_channel;
use tokio::time::timeout;
use trusty_code_tui::ReplEvent;
use trusty_common::uds::test_support::bind_hardened_stub;

use super::EngineState;
use crate::tui_client::uds_rpc::UdsRpcClient;

/// Every `after_seq` the stub observed, in request order.
type SeenCursors = Arc<Mutex<Vec<Option<u64>>>>;

/// One `session.events` frame, as the daemon writes it.
fn item_frame(id: &Value, seq: u64, event: Value) -> String {
    let envelope = json!({
        "session_id": "sess-1",
        "seq": seq,
        "at": "2026-09-08T00:00:00Z",
        "kind": event["type"],
        "event": event,
    });
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": id, "stream": "item", "result": envelope})
    )
}

/// A stub daemon that truncates its first stream and completes its second.
///
/// Why hand-rolled rather than the real daemon: the property under test is a
/// mid-stream hang-up, which the real server never does on purpose. Writing the
/// frames directly is the only way to produce one deterministically.
async fn spawn_truncating_daemon(dir: &Path, seen: SeenCursors) -> PathBuf {
    // `connect_hardened` verifies the bits before it writes a byte, so a stub
    // that skipped them would be refused by the client rather than exercised.
    // #7215: the shared stub bind sets them.
    let (listener, socket) = bind_hardened_stub(dir).expect("bind the stub socket");
    tokio::spawn(async move {
        let mut answered = 0u32;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            let attempt = answered;
            answered += 1;
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let request: Value = match serde_json::from_str(&line) {
                    Ok(request) => request,
                    Err(_) => return,
                };
                let id = request["id"].clone();
                if request["method"] != "session.events" {
                    // `task.run` and anything else: one ordinary response.
                    let body = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "result": {}}));
                    let _ = reader.get_mut().write_all(body.as_bytes()).await;
                    let _ = reader.get_mut().flush().await;
                    return;
                }

                seen.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(request["params"]["after_seq"].as_u64());

                if attempt == 0 {
                    // One frame, then hang up with no terminal frame.
                    let frame = item_frame(
                        &id,
                        7,
                        json!({
                            "type": "session_input",
                            "session_id": "sess-1",
                            "input": "partial",
                        }),
                    );
                    let _ = reader.get_mut().write_all(frame.as_bytes()).await;
                    let _ = reader.get_mut().flush().await;
                    return;
                }

                let frame = item_frame(
                    &id,
                    8,
                    json!({"type": "session_done", "session_id": "sess-1", "status": "finished"}),
                );
                let _ = reader.get_mut().write_all(frame.as_bytes()).await;
                let _ = reader.get_mut().flush().await;
                // The client returns on the terminal session event, so the
                // stream's own `end` frame is never read; writing it anyway
                // keeps the stub honest about the wire contract.
                let end = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "stream": "end"}));
                let _ = reader.get_mut().write_all(end.as_bytes()).await;
                let _ = reader.get_mut().flush().await;
            });
        }
    });
    socket
}

/// A truncated tail must reconnect and resume above the last forwarded `seq`,
/// never be reported as a finished turn.
#[tokio::test]
async fn stream_client_reconnects_after_a_truncated_tail() {
    let dir = tempfile::tempdir().expect("socket tempdir");
    let seen: SeenCursors = Arc::new(Mutex::new(Vec::new()));
    let socket = spawn_truncating_daemon(dir.path(), seen.clone()).await;

    let state = EngineState::new(UdsRpcClient::new(socket), None, false);
    let (tx, mut rx) = unbounded_channel();
    timeout(
        Duration::from_secs(30),
        state.pump_session_events("sess-1", &tx),
    )
    .await
    .expect("the pump must finish within the budget")
    .expect("the reconnect must carry the turn to its terminal event");

    let cursors = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        cursors,
        vec![None, Some(7)],
        "the first request opens bare and the reconnect resumes above the forwarded seq"
    );

    // The truncation is visible to the user, not swallowed.
    let mut saw_connection_lost = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, ReplEvent::ConnectionLost { .. }) {
            saw_connection_lost = true;
        }
    }
    assert!(
        saw_connection_lost,
        "a truncated tail must render as ConnectionLost, not silently"
    );
}

/// A daemon that accepts the connection and then never writes a frame must not
/// hang the pump forever — #3494's property, restated for this transport.
///
/// The per-frame budget is shortened for the test rather than waited out:
/// `STREAM_FRAME_TIMEOUT` is fifteen minutes, and a paused clock cannot help
/// because the reader is parked on a socket read rather than on a timer. What
/// is asserted is the SHAPE — the budget expires, the reconnects exhaust, the
/// pump returns an error and the TUI sees it — which does not depend on the
/// budget's size.
#[tokio::test]
async fn session_stream_silence_is_bounded_not_infinite() {
    let dir = tempfile::tempdir().expect("socket tempdir");
    let (listener, socket) = bind_hardened_stub(dir.path()).expect("bind the silent socket");

    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            // Held open, never written to: the wedged-daemon shape.
            std::mem::forget(stream);
        }
    });

    let state = EngineState::new(
        UdsRpcClient::new(socket).with_stream_frame_timeout(Duration::from_millis(200)),
        None,
        false,
    );
    let (tx, mut rx) = unbounded_channel();
    let result = timeout(
        Duration::from_secs(120),
        state.pump_session_events("sess-1", &tx),
    )
    .await
    .expect("the pump must return rather than hang");
    assert!(
        result.is_err(),
        "exhausting the reconnect budget against a silent daemon must be an error"
    );

    let mut saw_connection_lost = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, ReplEvent::ConnectionLost { .. }) {
            saw_connection_lost = true;
        }
    }
    assert!(
        saw_connection_lost,
        "a wedged daemon must surface as ConnectionLost rather than a silent hang"
    );

    accept_task.abort();
}

/// #7216: opening a stream is bounded by the unary call budget, not by the
/// per-frame budget. The frame budget is an hour here, so only a separate open
/// budget can end a write the daemon never drains. The paused clock waits out
/// the budget; the socket write itself stays real.
#[tokio::test(start_paused = true)]
async fn stream_open_is_bounded_by_the_call_timeout_not_the_frame_budget() {
    let dir = tempfile::tempdir().expect("socket tempdir");
    // Bound and never accepted: a request larger than the socket buffers
    // blocks its write, the wedged-daemon shape for the open step.
    let (_listener, socket) = bind_hardened_stub(dir.path()).expect("bind the unread stub");
    let client = UdsRpcClient::new(socket).with_stream_frame_timeout(Duration::from_secs(3600));
    let pad = "x".repeat(32 * 1024 * 1024);

    let opened = timeout(
        Duration::from_secs(60),
        client.open_stream::<Value>("session.events", json!({ "pad": pad })),
    )
    .await
    .expect("the open must be bounded by the call budget, not the hour-long frame budget");

    match opened {
        Err(crate::tui_client::error::EngineError::Transport { source, .. }) => assert!(
            matches!(
                *source,
                trusty_common::uds::UdsRpcError::Timeout { timeout, .. }
                    if timeout == crate::tui_client::uds_rpc::DEFAULT_CALL_TIMEOUT
            ),
            "expected a Timeout at DEFAULT_CALL_TIMEOUT, got {source:?}"
        ),
        other => panic!("expected a transport Timeout, got {other:?}"),
    }
}

/// The daemon's session log for two turns: `seq` 1–2 are turn one, 3–4 turn
/// two, each closed by its own `session_done`.
fn two_turn_log() -> Vec<(u64, Value)> {
    let message = |text: &str| json!({"type": "message", "session_id": "sess-1", "text": text});
    let done = json!({"type": "session_done", "session_id": "sess-1", "status": "finished"});
    vec![
        (1, message("turn one")),
        (2, done.clone()),
        (3, message("turn two")),
        (4, done),
    ]
}

/// A stub daemon that replays its session log the way the real ring buffer
/// does: every frame above the request's `after_seq`, or all of it when the
/// request carries none. The first `session.events` sees only turn one's
/// frames; the second sees both turns, as the daemon would after turn two ran.
async fn spawn_two_turn_daemon(dir: &Path, seen: SeenCursors) -> PathBuf {
    let (listener, socket) = bind_hardened_stub(dir).expect("bind the stub socket");
    tokio::spawn(async move {
        let mut answered = 0usize;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                continue;
            }
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let id = request["id"].clone();
            let after_seq = request["params"]["after_seq"].as_u64();
            seen.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(after_seq);
            let log_len = if answered == 0 { 2 } else { 4 };
            answered += 1;
            for (seq, event) in two_turn_log().into_iter().take(log_len) {
                if after_seq.is_some_and(|after| seq <= after) {
                    continue;
                }
                let frame = item_frame(&id, seq, event);
                let _ = reader.get_mut().write_all(frame.as_bytes()).await;
            }
            let end = format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "stream": "end"}));
            let _ = reader.get_mut().write_all(end.as_bytes()).await;
            let _ = reader.get_mut().flush().await;
        }
    });
    socket
}

/// Drain every `AssistantOutput` chunk the pump sent, as `(chunk, done)`.
fn drain_outputs(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ReplEvent>) -> Vec<(String, bool)> {
    let mut outputs = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let ReplEvent::AssistantOutput { chunk, done, .. } = event {
            outputs.push((chunk, done));
        }
    }
    outputs
}

/// #12453 (I2), D1: two turns in one session. Turn one ends at `seq` 2; turn
/// two's `session.events` request must resume from that cursor
/// (`after_seq == 2`), and turn two ends only on its own `session_done`, with
/// none of turn one's frames forwarded again.
#[tokio::test]
async fn a_second_turn_resumes_after_the_first_turns_last_seq() {
    let dir = tempfile::tempdir().expect("socket tempdir");
    let seen: SeenCursors = Arc::new(Mutex::new(Vec::new()));
    let socket = spawn_two_turn_daemon(dir.path(), seen.clone()).await;
    let state = EngineState::new(UdsRpcClient::new(socket), None, false);

    let (tx, mut rx) = unbounded_channel();
    timeout(
        Duration::from_secs(30),
        state.pump_session_events("sess-1", &tx),
    )
    .await
    .expect("turn one must finish within the budget")
    .expect("turn one must end on its session_done");
    assert_eq!(
        drain_outputs(&mut rx),
        vec![("turn one".to_string(), false), (String::new(), true)],
        "turn one forwards its text and ends on its own done"
    );
    assert_eq!(state.feed().after_seq(), Some(2), "turn one ends at seq 2");

    timeout(
        Duration::from_secs(30),
        state.pump_session_events("sess-1", &tx),
    )
    .await
    .expect("turn two must finish within the budget")
    .expect("turn two must end on its session_done");

    let cursors = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        cursors,
        vec![None, Some(2)],
        "turn two's session.events must carry after_seq == turn one's last seq"
    );
    assert_eq!(
        drain_outputs(&mut rx),
        vec![("turn two".to_string(), false), (String::new(), true)],
        "turn two forwards only its own frames and ends on its own done"
    );
    assert_eq!(state.feed().after_seq(), Some(4));
}
