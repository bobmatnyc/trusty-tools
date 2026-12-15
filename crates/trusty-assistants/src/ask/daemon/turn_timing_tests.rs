//! One timing line per ask turn, over a real daemon socket (#13441).
//!
//! Why: phone turns took 21-30 s and no record split the time by stage. The
//! line must be written once per turn, on the answer, error and abandoned
//! paths, with stage offsets that never go backwards and with no message text.
//! What: each test serves a daemon with the scripted (or gated) adapter, sends
//! one raw request whose question carries a marker, and reads the captured log.
//! Test: this module IS the test surface.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::sync::Notify;
use trusty_code::llm::InferenceAdapter;

use super::super::turn_timing::{StageOffsets, TurnIds, TurnOutcome, turn_timing_line};
use super::{EngineFactory, Gated, Running, ServeSummary};
use super::{factory, own_uid, raw_ask, serve, short_dir};
use crate::ask::AskEngine;
use crate::ask::AskOrigin;
use crate::ask::daemon::instance_socket_in;
use crate::ask::tests::ask_timing_tests::capture;
use crate::ask::tests::{Scripted, empty_servers, instance, text};

const PROMPT_MARK: &str = "PROMPTMARK13441";
const REPLY_MARK: &str = "REPLYMARK13441";

/// The value of `key=` in `line`; panics naming the line when it is missing.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("no `{key}=` in: {line}"))
}

/// The value of `key=` in `line` as milliseconds; `None` for `none`.
fn stage(line: &str, key: &str) -> Option<u128> {
    match field(line, key) {
        "none" => None,
        v => Some(v.parse().unwrap_or_else(|_| panic!("{key}={v} in: {line}"))),
    }
}

/// The captured `ask turn timing:` lines.
fn timing_lines(out: &str) -> Vec<&str> {
    out.lines()
        .filter(|l| l.contains("ask turn timing: "))
        .collect()
}

#[test]
fn the_line_writes_an_absent_stage_as_none() {
    let ids = TurnIds {
        instance: Some("izzie".into()),
        thread: Some("thr_0123456789abcdef".into()),
        origin: Some(AskOrigin::Chat),
    };
    let stages = StageOffsets {
        handler_start: Some(4),
        first_model_event: None,
        final_reply: None,
    };
    assert_eq!(
        turn_timing_line(&ids, TurnOutcome::Abandoned, stages, Some("client_hung_up")),
        "ask turn timing: instance=izzie thread=thr_0123456789abcdef origin=chat \
         outcome=abandoned submit_ms=0 handler_start_ms=4 first_model_event_ms=none \
         first_client_event_ms=none first_client_event_absent=not_streamed \
         final_reply_ms=none final_reply_absent=client_hung_up"
    );
}

/// One answered turn writes exactly one line: its ids, its stages in
/// non-decreasing order, and neither the question's nor the reply's text.
#[tokio::test]
async fn one_turn_writes_one_ordered_timing_line_with_no_text() {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(vec![text(&format!("{REPLY_MARK} done."))]));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let request = json!({
        "protocol": 1,
        "question": format!("{PROMPT_MARK} say done"),
        "thread_key": "win-1",
        "origin": "chat",
    });
    let reply = raw_ask(&socket, &format!("{request}\n")).await;
    assert!(
        reply["answer"]
            .as_str()
            .is_some_and(|a| a.contains(REPLY_MARK)),
        "{reply}"
    );
    let summary = running.finish().await;
    assert_eq!(summary.answered, 1, "{summary:?}");

    let out = capture.contents();
    let lines = timing_lines(&out);
    assert_eq!(lines.len(), 1, "one line per turn: {out}");
    let line = lines[0];
    assert_eq!(field(line, "instance"), "izzie", "{line}");
    assert_eq!(field(line, "thread"), "ta-ask:izzie:win-1", "{line}");
    assert_eq!(field(line, "origin"), "chat", "{line}");
    assert_eq!(field(line, "outcome"), "answered", "{line}");
    assert_eq!(field(line, "first_client_event_ms"), "none", "{line}");
    assert_eq!(field(line, "first_client_event_absent"), "not_streamed");
    assert!(!line.contains("final_reply_absent"), "{line}");
    let offsets: Vec<u128> = [
        "submit_ms",
        "handler_start_ms",
        "first_model_event_ms",
        "final_reply_ms",
    ]
    .iter()
    .map(|key| stage(line, key).unwrap_or_else(|| panic!("{key} absent: {line}")))
    .collect();
    assert_eq!(offsets[0], 0, "{line}");
    assert!(
        offsets.windows(2).all(|w| w[0] <= w[1]),
        "stages go backwards: {line}"
    );
    for mark in [PROMPT_MARK, REPLY_MARK, "say done"] {
        assert!(!line.contains(mark), "`{mark}` in: {line}");
    }
}

/// A provider error still writes the one line, with `outcome=error`, no
/// first model event, and the error reply reaching the client.
#[tokio::test]
async fn a_provider_error_still_writes_the_line_with_outcome_error() {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    // An empty script: the first model request is a provider error.
    let llm = Arc::new(Scripted::new(Vec::new()));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let request = json!({"protocol": 1, "question": format!("{PROMPT_MARK} fail")});
    let reply = raw_ask(&socket, &format!("{request}\n")).await;
    assert_eq!(reply["outcome"], "error", "{reply}");
    let summary = running.finish().await;
    assert_eq!((summary.answered, summary.failed), (0, 1), "{summary:?}");

    let out = capture.contents();
    let lines = timing_lines(&out);
    assert_eq!(lines.len(), 1, "one line per turn: {out}");
    let line = lines[0];
    assert_eq!(field(line, "outcome"), "error", "{line}");
    assert_eq!(field(line, "origin"), "none", "{line}");
    assert_eq!(field(line, "thread"), "ta-ask:izzie", "{line}");
    assert_eq!(stage(line, "first_model_event_ms"), None, "{line}");
    let handler = stage(line, "handler_start_ms").expect("handler started");
    let replied = stage(line, "final_reply_ms").expect("error reply written");
    assert!(handler <= replied, "{line}");
    assert!(!line.contains(PROMPT_MARK), "{line}");
    assert!(!line.contains("script exhausted"), "{line}");
}

/// A daemon whose first model call blocks until dropped, and a connected
/// client whose request carries [`PROMPT_MARK`]; returns once that call has
/// started. The temp dirs are returned so they outlive the daemon.
async fn mid_model_call() -> (Running, UnixStream, tempfile::TempDir, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dir = short_dir();
    let socket: PathBuf = instance_socket_in(&dir.path().join("d"), home.id());
    let gated = Arc::new(Gated {
        calls: std::sync::atomic::AtomicUsize::new(0),
        started: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        dropped: Arc::new(Notify::new()),
    });
    let started = Arc::clone(&gated.started);
    let llm: Arc<dyn InferenceAdapter> = gated;
    let servers = empty_servers(&tmp);
    let factory: EngineFactory = Arc::new(move || {
        Ok(AskEngine::new(home.clone(), Arc::clone(&llm)).with_mcp_config(servers.clone()))
    });
    let running = serve(&socket, factory, own_uid(), None).await;
    let mut stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let request = json!({"protocol": 1, "question": format!("{PROMPT_MARK} think slowly")});
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the model call started");
    (running, stream, tmp, dir)
}

/// The one captured timing line of an abandoned turn, checked for what every
/// abandoned turn shares; `why` is its `final_reply_absent`.
fn assert_abandoned(out: &str, summary: &ServeSummary, why: &str) {
    assert_eq!(summary.abandoned, 1, "{summary:?}");
    let lines = timing_lines(out);
    assert_eq!(lines.len(), 1, "one line per turn: {out}");
    let line = lines[0];
    assert_eq!(field(line, "outcome"), "abandoned", "{line}");
    assert_eq!(stage(line, "final_reply_ms"), None, "{line}");
    assert_eq!(field(line, "final_reply_absent"), why, "{line}");
    // The blocked call never answered, so there is no first model event.
    assert_eq!(stage(line, "first_model_event_ms"), None, "{line}");
    assert!(stage(line, "handler_start_ms").is_some(), "{line}");
    assert!(!line.contains(PROMPT_MARK), "{line}");
    assert!(!line.contains("think slowly"), "{line}");
}

/// A client hang-up mid model call writes the one line, as abandoned.
#[tokio::test]
async fn a_hang_up_mid_model_call_writes_one_abandoned_timing_line() {
    let (capture, _guard, _second) = capture();
    let (running, stream, _tmp, _dir) = mid_model_call().await;
    drop(stream);
    // The daemon exits idle only once the dropped ask's handler has returned.
    let summary = running.finish().await;
    assert_abandoned(&capture.contents(), &summary, "client_hung_up");
}

/// A daemon stop mid model call writes the one line, as abandoned.
#[tokio::test]
async fn a_stop_mid_model_call_writes_one_abandoned_timing_line() {
    let (capture, _guard, _second) = capture();
    let (mut running, _stream, _tmp, _dir) = mid_model_call().await;
    let _ = running.stop.take().expect("stop").send(());
    // The serve task ends only after every handler has returned.
    let summary = tokio::time::timeout(Duration::from_secs(20), running.task)
        .await
        .expect("exits")
        .expect("join");
    assert_abandoned(&capture.contents(), &summary, "daemon_stopping");
}
