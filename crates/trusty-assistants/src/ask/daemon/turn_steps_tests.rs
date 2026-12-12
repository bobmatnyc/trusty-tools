//! The step clock of a whole daemon turn, over a real daemon socket (#13419).
//!
//! Why: a chat ask took 92 s end to end and logged no `ask steps:` line: the
//! step clock covered only a thread ask's own work, never the daemon's turn,
//! and never a plain ask.
//! What: each test serves a daemon, sends one raw request and reads the
//! captured log. The slow tests run on tokio's paused clock: the client
//! leaves the reply unread, or hangs up, after a set wait, so a 61 s turn
//! takes no wall time.
//! Test: this module IS the test surface.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use trusty_code::llm::InferenceAdapter;

use super::{EngineFactory, Gated, factory, own_uid, raw_ask, serve, short_dir};
use crate::ask::daemon::instance_socket_in;
use crate::ask::tests::ask_timing_tests::capture;
use crate::ask::tests::{Scripted, empty_servers, instance, text};
use crate::ask::threads::{Begin, OpenTurns};
use crate::ask::{AskEngine, Origin, ThreadRef, ThreadStore};

/// The warn line's prefix; the debug step list uses another.
const LINE: &str = "ask steps:";
/// The debug step list's prefix.
const LIST: &str = "ask step list: ";
const QUESTION: &str = "QUESTIONMARK13419 say done";
const REPLY_MARK: &str = "REPLYMARK13419";
/// Over any default Unix socket send buffer, so the reply write waits until
/// the client reads.
const BIG_REPLY_BYTES: usize = 8 * 1024 * 1024;

/// The `ask steps:` lines in `out`.
fn step_lines(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.contains(LINE)).collect()
}

/// The value of `key=` in `line`; panics naming the line when it is missing.
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_else(|| panic!("no `{key}=` in: {line}"))
}

/// The one `ask steps:` line of `out`, checked for what every such line
/// shares: warn level, a total over 60 s, no question or reply text.
fn one_slow_line(out: &str) -> &str {
    let lines = step_lines(out);
    assert_eq!(lines.len(), 1, "one step line per turn: {out}");
    let line = lines[0];
    assert!(line.contains("WARN"), "{line}");
    let total: u128 = field(line, "total_ms").parse().expect("total_ms");
    assert!(total > 60_000, "{line}");
    for text in [QUESTION, "QUESTIONMARK13419", "say done", REPLY_MARK] {
        assert!(!line.contains(text), "`{text}` in: {line}");
    }
    line
}

/// A daemon thread turn whose reply is already stored, so the ask returns
/// at once with no model call. Its large reply goes to a client that reads
/// one byte, waits `hold` on tokio's clock, then reads the rest. Returns the
/// captured log.
async fn slow_reader_turn(hold: Duration) -> String {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let thread = ThreadRef {
        origin: Origin::Owner,
        key: "recap-1".into(),
    };
    let reply = format!("{REPLY_MARK} ").repeat(BIG_REPLY_BYTES / (REPLY_MARK.len() + 1));
    let store = ThreadStore::for_home(&home);
    let Begin::Run(open) = store
        .begin(&thread, QUESTION, OpenTurns::Refuse)
        .expect("begin")
    else {
        panic!("a fresh thread runs its turn");
    };
    open.done(&reply).expect("done");
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let llm = Arc::new(Scripted::new(Vec::new()));
    let running = serve(
        &socket,
        factory(&home, &llm, empty_servers(&tmp)),
        own_uid(),
        None,
    )
    .await;

    let stream = trusty_common::uds::connect_hardened(&socket)
        .await
        .expect("connect");
    let (mut read, mut write) = stream.into_split();
    let request = json!({
        "protocol": 3,
        "question": QUESTION,
        "thread": {"origin": "owner", "key": "recap-1"},
        "origin": "chat",
    });
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    // No timer is pending until the first byte arrives, so the paused clock
    // stands still while the daemon answers; its write then waits on the
    // full socket buffer through `hold`.
    let mut first = [0u8; 1];
    read.read_exact(&mut first).await.expect("first byte");
    tokio::time::sleep(hold).await;
    let mut rest = Vec::new();
    read.read_to_end(&mut rest).await.expect("the rest");
    drop(write);
    let raw = String::from_utf8([&first[..], &rest[..]].concat()).expect("utf-8 reply");
    let value: Value = serde_json::from_str(raw.trim_end()).expect("one reply line");
    assert_eq!(
        value["answer"].as_str().map(str::len),
        Some(reply.len()),
        "the stored reply"
    );
    assert!(llm.requests().is_empty(), "the ask made no model call");

    tokio::time::resume();
    let summary = running.finish().await;
    assert_eq!(summary.answered, 1, "{summary:?}");
    capture.contents()
}

/// Why: #13419 AC2 — the ask returned at once, yet the turn took 61 s
/// writing its reply. The clock spans the whole turn, so exactly one warn
/// line names `write_reply`, a step after the ask. Fails on 6386402fd5,
/// whose clock covered only the thread ask and logged nothing.
#[tokio::test(start_paused = true)]
async fn a_slow_reply_write_after_a_fast_thread_ask_logs_one_step_line() {
    let out = slow_reader_turn(Duration::from_secs(61)).await;
    let line = one_slow_line(&out);
    assert_eq!(field(line, "slowest"), "write_reply", "{line}");
}

/// Why: #13419 — a whole turn of exactly 60 s logs no step line.
#[tokio::test(start_paused = true)]
async fn a_turn_of_sixty_seconds_logs_no_step_line() {
    let out = slow_reader_turn(Duration::from_secs(60)).await;
    assert!(step_lines(&out).is_empty(), "{out}");
}

/// Why: #13419 — a turn whose client hung up after 61 s mid model call
/// still logs its one line, naming the model loop the drop cut short.
#[tokio::test(start_paused = true)]
async fn an_abandoned_slow_turn_logs_one_step_line() {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let dir = short_dir();
    let socket = instance_socket_in(&dir.path().join("d"), home.id());
    let gated = Arc::new(Gated {
        calls: AtomicUsize::new(0),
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
    let request =
        json!({"protocol": 1, "question": QUESTION, "thread_key": "win-1", "origin": "chat"});
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("send");
    started.notified().await;
    tokio::time::sleep(Duration::from_secs(61)).await;
    drop(stream);

    tokio::time::resume();
    let summary = running.finish().await;
    assert_eq!(summary.abandoned, 1, "{summary:?}");
    let out = capture.contents();
    let line = one_slow_line(&out);
    assert_eq!(field(line, "slowest"), "model_loop", "{line}");
}

/// A log capture that also keeps the step clock's debug step list.
fn capture_steps() -> (
    crate::test_env::CaptureWriter,
    tracing::subscriber::DefaultGuard,
    tracing::Dispatch,
) {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info,trusty_assistants::ask::step_timing=debug")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    (capture, guard, second)
}

/// Why: #13419 — the live slow turn was a plain ask, which had no clock. Its
/// settle chain, turn-log write and the daemon's own work are named steps of
/// the turn's one clock.
#[tokio::test]
async fn a_plain_turn_names_its_settle_steps() {
    let (capture, _guard, _second) = capture_steps();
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
    let request =
        json!({"protocol": 1, "question": QUESTION, "thread_key": "win-1", "origin": "chat"});
    let reply = raw_ask(&socket, &format!("{request}\n")).await;
    assert!(
        reply["answer"]
            .as_str()
            .is_some_and(|a| a.contains(REPLY_MARK)),
        "{reply}"
    );
    running.finish().await;

    let out = capture.contents();
    let lists: Vec<&str> = out.lines().filter(|l| l.contains(LIST)).collect();
    assert_eq!(lists.len(), 1, "one clock per turn: {out}");
    for step in [
        "ask_lock_wait",
        "engine_build",
        "model_loop",
        "guard_answer",
        "writing_settle",
        "settle_turn_saves",
        "writing_flow",
        "pending_action",
        "log_plain_turn",
        "write_reply",
    ] {
        assert!(
            lists[0].contains(&format!("{step}:")),
            "{step}: {}",
            lists[0]
        );
    }
    assert!(step_lines(&out).is_empty(), "a fast turn: {out}");
}
