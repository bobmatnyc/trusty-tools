//! `POST /api/console/assistants/{id}/ask` through the real router (#11748).
//!
//! Why: the ask route is the one console route that runs a model, served with
//! no login; every failure path must be a refusal, never a `200`.
//! What: each case seeds a temp assistants root and a temp `0700` data
//! directory, and — where a daemon is meant to run — a fake ask daemon on
//! `trusty-agents-<id>.sock` that speaks the one-line protocol and records
//! what it saw. No real `ta` daemon runs. Requests go through the production
//! loopback guard (`guard_loopback_listener`); the ungated case serves the
//! bare router on `127.0.0.1:0` with neither guard.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tower::ServiceExt;
use trusty_console::assistants_uds::ask::AskLimits;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

/// Stands for the listener's own origin, `http://<bound addr>`; the port is
/// only known once [`post_ask`] binds.
const ORIGIN: &str = "self";

// ─── log capture ─────────────────────────────────────────────────────────────

static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct LogSink;

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOGS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Install one global INFO subscriber for this test binary.
fn capture_logs() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(|| LogSink)
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

fn logged() -> String {
    String::from_utf8_lossy(&LOGS.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
}

// ─── fixtures ────────────────────────────────────────────────────────────────

/// One case's assistants root and data directory.
struct Fixture {
    _root: tempfile::TempDir,
    _data: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
}

impl Fixture {
    /// A root holding instance homes `ids`, and an empty `0700` data dir.
    fn new(ids: &[&str]) -> Self {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let data_dir = tempfile::tempdir().expect("tempdir");
        for id in ids {
            let home = root_dir.path().join(id);
            std::fs::create_dir_all(&home).expect("mkdir");
            std::fs::write(home.join("instructions.md"), "be helpful\n").expect("write");
        }
        std::fs::set_permissions(data_dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod");
        Self {
            root: root_dir.path().to_path_buf(),
            data: data_dir.path().to_path_buf(),
            _root: root_dir,
            _data: data_dir,
        }
    }

    fn socket(&self, id: &str) -> PathBuf {
        self.data.join(format!("trusty-agents-{id}.sock"))
    }

    fn state(&self) -> AppState {
        AppState::new(vec![])
            .with_assistants_root(self.root.clone())
            .with_assistants_data_dir(self.data.clone())
    }
}

/// What the fake daemon saw on its one connection.
#[derive(Debug)]
struct Seen {
    request: Value,
    /// The client closed its write half before the reply was sent.
    eof_before_reply: bool,
}

/// Bind a `0600` socket at `path` and serve one connection: read the request
/// line, check for an early EOF, wait `delay`, then write `reply` verbatim.
fn fake_daemon(path: &Path, delay: Duration, reply: Vec<u8>) -> JoinHandle<Seen> {
    let listener = UnixListener::bind(path).expect("bind fake daemon");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.expect("read request");
        let mut probe = [0u8; 1];
        // #11748: the daemon cancels on EOF, so the client must not send one.
        let eof_before_reply = matches!(
            tokio::time::timeout(Duration::from_millis(150), read.read(&mut probe)).await,
            Ok(Ok(0))
        );
        tokio::time::sleep(delay).await;
        let _ = write.write_all(&reply).await;
        let _ = write.flush().await;
        Seen {
            request: serde_json::from_str(&line).expect("request is JSON"),
            eof_before_reply,
        }
    })
}

fn reply_line(value: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).expect("json");
    line.push(b'\n');
    line
}

fn answer(text: &str) -> Vec<u8> {
    reply_line(&json!({"protocol": 1, "daemon_pid": 4242, "outcome": "answer", "answer": text}))
}

/// POST `body` to `/api/console/assistants/{id}/ask` on the loopback listener.
async fn post_ask(
    state: AppState,
    id: &str,
    body: &str,
    origin: Option<&str>,
) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let mut req = Request::builder()
        .method("POST")
        .uri(format!("/api/console/assistants/{id}/ask"))
        .header("host", host.clone())
        .header("content-type", "application/json");
    if let Some(origin) = origin {
        let origin = if origin == ORIGIN {
            format!("http://{host}")
        } else {
            origin.to_owned()
        };
        req = req.header("origin", origin);
    }
    let resp = router
        .oneshot(req.body(Body::from(body.to_owned())).expect("request"))
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "{status}: not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, value)
}

fn question(text: &str) -> String {
    json!({ "question": text }).to_string()
}

// ─── cases ───────────────────────────────────────────────────────────────────

/// AC1, and the write half stays open until the reply (item 1).
#[tokio::test]
async fn ask_returns_the_answer_and_holds_the_write_half_open() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("forty-two"));
    let (status, body) =
        post_ask(fx.state(), "izzie", &question("what is it?"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // #13193: a loopback ask is never the owner's, and the reply says so.
    assert_eq!(
        body,
        json!({ "instance": "izzie", "answer": "forty-two", "files": [], "owner": false })
    );
    let seen = daemon.await.expect("daemon task");
    assert_eq!(
        seen.request,
        // #13140: a non-owner ask names the console's `chat` origin.
        json!({ "protocol": 1, "question": "what is it?", "origin": "chat" })
    );
    assert!(
        !seen.eof_before_reply,
        "the console closed its write half before the reply"
    );
}

/// #12832 Dc4: the chat thread id goes to the daemon as `files_session` at
/// protocol 4, and the files the ask saved come back in the body.
#[tokio::test]
async fn ask_with_a_thread_id_forwards_it_and_returns_the_files() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 4, "daemon_pid": 4242, "outcome": "answer", "answer": "saved",
        "files": ["article.md", "teaser.md"]
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let body = json!({ "question": "save it", "thread_id": "thr_0123456789abcdef" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        got,
        json!({
            "instance": "izzie", "answer": "saved", "files": ["article.md", "teaser.md"],
            "owner": false
        })
    );
    let seen = daemon.await.expect("daemon task");
    assert_eq!(
        seen.request,
        json!({
            "protocol": 4, "question": "save it", "files_session": "thr_0123456789abcdef",
            "origin": "chat"
        })
    );
}

/// #13525: the engine's reply `drafts` come back in the body unchanged,
/// beside the answer; the page renders their flags and parses nothing.
#[tokio::test]
async fn ask_passes_the_engines_drafts_through_unchanged() {
    let fx = Fixture::new(&["izzie"]);
    let drafts = json!([
        {
            "text": "Hi Lena \u{2014}\n\nI'll include it.",
            "source": { "thread_id": "T02", "message_ids": ["f02c", "f02a"] },
            "flags": [{ "start": 11, "end": 15, "rule": "commitment", "match": "I'll" }]
        },
        {
            "text": "Thanks.",
            "source": { "thread_id": null, "message_ids": [] },
            "flags": []
        }
    ]);
    let reply = reply_line(&json!({
        "protocol": 1, "daemon_pid": 4242, "outcome": "answer", "answer": "digest",
        "drafts": drafts
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let (status, got) = post_ask(fx.state(), "izzie", &question("digest"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        got,
        json!({
            "instance": "izzie", "answer": "digest", "files": [], "owner": false,
            "drafts": drafts
        })
    );
    daemon.await.expect("daemon task");
}

/// #13525: a reply the engine sent without `drafts` has no `drafts` key.
#[tokio::test]
async fn ask_without_drafts_from_the_engine_has_no_drafts_key() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("plain"));
    let (status, got) = post_ask(fx.state(), "izzie", &question("plain"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert!(got.get("drafts").is_none(), "{got}");
    daemon.await.expect("daemon task");
}

/// #13525: the page may ask for a `digest` turn, which the engine runs with
/// no send, draft-creating or handoff tool. `digest` is forwarded as the
/// request's `kind` at protocol 2, so a daemon that cannot honour it refuses
/// the ask; any other kind is `400` and never dialled.
#[tokio::test]
async fn ask_forwards_kind_digest_and_refuses_any_other_kind() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 2, "daemon_pid": 4242, "outcome": "answer", "answer": "digest"
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    for kind in [
        json!("brief"),
        json!("ask"),
        json!("DIGEST"),
        json!(""),
        json!(3),
    ] {
        let body = json!({ "question": "digest", "kind": kind }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {got}");
        assert!(got.to_string().contains("kind"), "{got}");
    }
    let body = json!({ "question": "digest", "kind": "digest" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        daemon.await.expect("daemon task").request,
        json!({ "protocol": 2, "question": "digest", "kind": "digest", "origin": "chat" })
    );
}

/// #14459: the chat server's `shortcut_result` kind is forwarded as is, at
/// protocol 2, so a daemon that does not know it refuses the ask.
#[tokio::test]
async fn ask_forwards_kind_shortcut_result() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 2, "daemon_pid": 4242, "outcome": "answer", "answer": "noted"
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let body = json!({ "question": "result", "kind": "shortcut_result" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        daemon.await.expect("daemon task").request,
        json!({ "protocol": 2, "question": "result", "kind": "shortcut_result", "origin": "chat" })
    );
}

/// #12832 Dc4: a `thread_id` that is not a thread id is `400` and never dialled.
#[tokio::test]
async fn ask_with_a_bad_thread_id_is_400_before_the_daemon() {
    let fx = Fixture::new(&["izzie"]);
    let listener = std::os::unix::net::UnixListener::bind(fx.socket("izzie")).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    for bad in ["ta-ask:izzie", "thr_0123", "../thr_0123456789abcdef"] {
        let body = json!({ "question": "q", "thread_id": bad }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {got}");
        assert!(
            got["error"]
                .as_str()
                .is_some_and(|e| e.contains("thread id")),
            "{got}"
        );
    }
    assert!(
        listener.accept().is_err(),
        "a bad thread id reached the daemon socket"
    );
}

/// #12453: the window-thread key reaches the daemon request as is.
#[tokio::test]
async fn ask_forwards_the_window_thread_key() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("ok"));
    let body = json!({ "question": "yes", "thread_key": "win-1" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    let seen = daemon.await.expect("daemon task");
    assert_eq!(
        seen.request,
        json!({ "protocol": 1, "question": "yes", "thread_key": "win-1", "origin": "chat" })
    );
}

/// #12945: the reported surface goes as its own field, apart from the
/// question, and confers no owner origin: the ask goes as `chat` (#13140).
#[tokio::test]
async fn ask_forwards_client_surface_as_metadata() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("ok"));
    let body = json!({ "question": "which client?", "client_surface": "tui" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        daemon.await.expect("daemon task").request,
        json!({
            "protocol": 1, "question": "which client?", "client_surface": "tui",
            "origin": "chat"
        })
    );
}

/// #12945: an oversized or non-token surface is refused with `400` before any
/// dial, so no daemon request carries the caller's text. The fake daemon
/// serves one connection: the first it sees is the later valid ask.
#[tokio::test]
async fn ask_with_a_bad_client_surface_is_400_and_never_dials() {
    const MARKER: &str = "marker-12945";
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("ok"));
    // Oversized but otherwise a valid token: only the length arm refuses it.
    let oversized = format!("{}{MARKER}", "x".repeat(32));
    for surface in [
        oversized.as_str(),
        "",
        "IPAD-marker-12945",
        "ipad; marker-12945",
        "ipad\nmarker-12945",
        "\u{e9}marker-12945",
    ] {
        let body = json!({ "question": "which client?", "client_surface": surface }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{surface:?}: {got}");
        assert!(got.to_string().contains("client_surface"), "{got}");
    }
    let body = json!({ "question": "which client?", "client_surface": "ipad" }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    let seen = daemon.await.expect("daemon task").request;
    assert_eq!(seen["client_surface"], "ipad", "{seen}");
    assert!(!seen.to_string().to_lowercase().contains(MARKER), "{seen}");
}

/// #14330: upload names go to the daemon at protocol 7, which a daemon
/// without them refuses; that refusal is a visible failure, not an answer.
#[tokio::test]
async fn ask_forwards_attachments_at_protocol_7() {
    let name = "att_0123456789abcdef-shot 1.png";
    let body = json!({
        "question": "look", "thread_id": "thr_0123456789abcdef", "attachments": [name]
    })
    .to_string();
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 7, "daemon_pid": 1, "outcome": "answer", "answer": "seen"
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(
        daemon.await.expect("daemon task").request,
        json!({
            "protocol": 7, "question": "look", "files_session": "thr_0123456789abcdef",
            "origin": "chat", "attachments": [name]
        })
    );

    let fx = Fixture::new(&["izzie"]);
    let old = reply_line(&json!({
        "protocol": 4, "daemon_pid": 1, "outcome": "error", "kind": "protocol_mismatch",
        "message": "the client speaks protocol 7, this daemon speaks 1 to 5"
    }));
    let _daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, old);
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{got}");
    assert_eq!(got["kind"], "protocol_mismatch", "{got}");
}

/// #14330: names that are not upload names, too many of them, and files on
/// an ask that cannot carry them are refused before any dial.
#[tokio::test]
async fn ask_with_bad_attachments_is_400_and_never_dials() {
    let good = "att_0123456789abcdef-a.txt";
    let session = "thr_0123456789abcdef";
    let fx = Fixture::new(&["izzie"]);
    for body in [
        json!({ "question": "q", "attachments": [good] }),
        json!({ "question": "q", "thread_id": session, "attachments": [good], "kind": "digest" }),
        json!({ "question": "q", "thread_id": session, "attachments": vec![good; 6] }),
        json!({ "question": "q", "thread_id": session, "attachments": ["/etc/hosts"] }),
        json!({ "question": "q", "thread_id": session,
                "attachments": ["att_0123456789abcdef-../../x"] }),
        json!({ "question": "q", "thread_id": session, "attachments": ["notes.txt"] }),
    ] {
        // No daemon listens, so a dial would be 503.
        let (status, got) = post_ask(fx.state(), "izzie", &body.to_string(), Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {got}");
        assert!(got.to_string().contains("attachments"), "{got}");
    }
}

/// #14330: a file the daemon refuses is `422` with the daemon's reason.
#[tokio::test]
async fn ask_with_a_refused_file_is_422_with_the_reason() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 7, "daemon_pid": 1, "outcome": "error", "kind": "attachment",
        "message": "a.pdf: PDF files are not supported"
    }));
    let _daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let body = json!({
        "question": "q", "thread_id": "thr_0123456789abcdef",
        "attachments": ["att_0123456789abcdef-a.pdf"]
    });
    let (status, got) = post_ask(fx.state(), "izzie", &body.to_string(), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{got}");
    assert_eq!(got["kind"], "attachment", "{got}");
    assert_eq!(got["error"], "a.pdf: PDF files are not supported", "{got}");
}

/// #12453: a malformed window-thread key is refused before any dial.
#[tokio::test]
async fn ask_with_a_bad_thread_key_is_400() {
    let fx = Fixture::new(&["izzie"]);
    let long = "k".repeat(65);
    for key in ["", "../x", "a b", long.as_str()] {
        let body = json!({ "question": "yes", "thread_key": key }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key:?}: {got}");
    }
}

#[tokio::test]
async fn ask_with_a_daemon_error_is_502_with_its_kind() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 1, "daemon_pid": 1, "outcome": "error", "kind": "ask",
        "message": "model call failed reading /Users/someone/.secret/key"
    }));
    let _daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["kind"], "ask");
    assert!(
        !body.to_string().contains("/Users/"),
        "a path leaked: {body}"
    );
}

/// #12453: a stopped instance is `409` with the reason, refused before its
/// socket is dialed even though a daemon serves it; another instance answers.
#[tokio::test]
async fn ask_to_a_stopped_instance_is_409_and_never_dials() {
    let fx = Fixture::new(&["izzie", "other"]);
    std::fs::write(fx.root.join("izzie").join("stopped.json"), b"{}").expect("marker");
    let stopped = fake_daemon(
        &fx.socket("izzie"),
        Duration::ZERO,
        answer("must not answer"),
    );
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["kind"], "stopped");
    assert_eq!(body["instance"], "izzie");
    assert!(
        body["reason"]
            .as_str()
            .is_some_and(|r| r.contains("ta stop")),
        "{body}"
    );
    assert!(
        !body.to_string().contains(&fx.root.display().to_string()),
        "a path leaked: {body}"
    );
    assert!(
        !stopped.is_finished(),
        "the stopped instance's socket was dialed"
    );
    stopped.abort();

    let running = fake_daemon(&fx.socket("other"), Duration::ZERO, answer("still here"));
    let (status, body) = post_ask(fx.state(), "other", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["answer"], "still here");
    running.await.expect("daemon task");
}

/// #14124: `architect` is `409` `relay_only`, refused before its socket is
/// dialed even though a daemon serves it; another instance answers.
#[tokio::test]
async fn ask_to_the_relay_only_instance_is_409_and_never_dials() {
    let fx = Fixture::new(&["architect", "izzie"]);
    let served = fake_daemon(
        &fx.socket("architect"),
        Duration::ZERO,
        answer("must not answer"),
    );
    for text in ["marker question", "/code marker question"] {
        let (status, body) = post_ask(fx.state(), "architect", &question(text), Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["kind"], "relay_only", "{body}");
        assert_eq!(body["instance"], "architect");
        let error = body["error"].as_str().unwrap_or("");
        assert!(error.contains("Architect relay"), "{body}");
        assert!(error.contains("Architect chat"), "{body}");
        assert!(!body.to_string().contains("marker question"), "{body}");
        assert!(!error.contains('/'), "a path leaked: {body}");
    }
    assert!(!served.is_finished(), "the architect socket was dialed");
    served.abort();

    let running = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("still here"));
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["answer"], "still here");
    running.await.expect("daemon task");
}

/// AC2: no socket → 503 with the `ta ask-daemon` hint; nothing is started.
#[tokio::test]
async fn ask_with_no_socket_is_503_with_the_hint() {
    let fx = Fixture::new(&["izzie"]);
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "assistant not running");
    // #11748 review: `ta ask` lets its daemon exit when idle; a hand-run
    // `ta ask-daemon` stays, so the hint names that verb.
    assert_eq!(
        body["hint"],
        "run `ta ask-daemon izzie` in a terminal and leave it running; the console never starts an assistant"
    );
    assert!(
        !fx.socket("izzie").exists(),
        "the console must never start a daemon"
    );
}

/// AC2: a socket file nobody listens on → 503.
#[tokio::test]
async fn ask_with_a_stale_socket_is_503() {
    let fx = Fixture::new(&["izzie"]);
    let path = fx.socket("izzie");
    drop(UnixListener::bind(&path).expect("bind"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    assert!(path.exists(), "the stale socket file stays behind");
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["hint"]
            .as_str()
            .is_some_and(|h| h.contains("`ta ask-daemon izzie`"))
    );
}

#[tokio::test]
async fn ask_to_a_slow_daemon_is_504() {
    let fx = Fixture::new(&["izzie"]);
    let _daemon = fake_daemon(&fx.socket("izzie"), Duration::from_secs(30), answer("late"));
    let limits = AskLimits {
        ask_timeout: Duration::from_millis(400),
        ..AskLimits::default()
    };
    let started = std::time::Instant::now();
    let (status, body) = post_ask(
        fx.state().with_assistants_ask_limits(limits),
        "izzie",
        &question("q"),
        Some(ORIGIN),
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(body["kind"], "timeout");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn ask_with_an_oversize_question_is_413() {
    let fx = Fixture::new(&["izzie"]);
    let big = "x".repeat(trusty_console::assistants_uds::ask_route::MAX_QUESTION_BYTES + 1);
    let (status, body) = post_ask(fx.state(), "izzie", &question(&big), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    let huge = "x".repeat(trusty_console::assistants_uds::ask_route::MAX_ASK_BODY_BYTES + 1);
    let (status, body) = post_ask(fx.state(), "izzie", &question(&huge), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
}

#[tokio::test]
async fn ask_with_a_blank_question_is_400() {
    let fx = Fixture::new(&["izzie"]);
    for body in [
        question("   "),
        "{\"q\":1}".to_owned(),
        "not json".to_owned(),
    ] {
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {got}");
    }
}

#[tokio::test]
async fn ask_with_an_oversize_reply_is_502() {
    let fx = Fixture::new(&["izzie"]);
    let _daemon = fake_daemon(
        &fx.socket("izzie"),
        Duration::ZERO,
        answer(&"y".repeat(4096)),
    );
    let limits = AskLimits {
        max_reply_bytes: 1024,
        ..AskLimits::default()
    };
    let (status, body) = post_ask(
        fx.state().with_assistants_ask_limits(limits),
        "izzie",
        &question("q"),
        Some(ORIGIN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["kind"], "reply_too_large");
}

#[tokio::test]
async fn ask_with_a_hangup_or_garbage_reply_is_502() {
    for (reply, kind) in [
        (Vec::new(), "disconnected"),
        (b"not json\n".to_vec(), "bad_reply"),
        (
            reply_line(
                &json!({"protocol": 2, "daemon_pid": 1, "outcome": "answer", "answer": "a"}),
            ),
            "protocol_mismatch",
        ),
    ] {
        let fx = Fixture::new(&["izzie"]);
        let _daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
        let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{kind}: {body}");
        assert_eq!(body["kind"], kind);
    }
}

/// A socket that fails `ta`'s trust check (world-writable) is never dialled.
#[tokio::test]
async fn ask_to_an_untrusted_socket_is_502_without_a_path() {
    let fx = Fixture::new(&["izzie"]);
    let path = fx.socket("izzie");
    let _listener = UnixListener::bind(&path).expect("bind");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).expect("chmod");
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["kind"], "unreachable");
    assert!(
        !body.to_string().contains(&*fx.data.to_string_lossy()),
        "a path leaked: {body}"
    );
}

#[tokio::test]
async fn ask_for_an_unknown_id_is_404() {
    let fx = Fixture::new(&["izzie", "bob"]);
    let (status, body) = post_ask(fx.state(), "nobody", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["available"], json!(["bob", "izzie"]));
}

/// A directory without `instructions.md` is not an instance, even with a socket.
#[tokio::test]
async fn ask_for_an_unlisted_directory_is_404() {
    let fx = Fixture::new(&[]);
    std::fs::create_dir_all(fx.root.join("hollow")).expect("mkdir");
    let _daemon = fake_daemon(&fx.socket("hollow"), Duration::ZERO, answer("no"));
    let (status, body) = post_ask(fx.state(), "hollow", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn ask_with_an_invalid_id_is_400_before_the_filesystem() {
    // The root does not exist: a 400 proves validation ran first.
    let fx = Fixture::new(&[]);
    let state = AppState::new(vec![])
        .with_assistants_root(fx.root.join("absent"))
        .with_assistants_data_dir(fx.data.join("absent"));
    for id in ["..", "UPPER", "a%2Fb", "-"] {
        let (status, body) = post_ask(state.clone(), id, &question("q"), Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}: {body}");
    }
}

/// AC3: a foreign Origin never reaches the socket.
#[tokio::test]
async fn ask_with_a_foreign_origin_is_403() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("leak"));
    let (status, _) = post_ask(
        fx.state(),
        "izzie",
        &question("q"),
        Some("http://evil.example"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        !daemon.is_finished(),
        "the daemon must not have been dialled"
    );
    daemon.abort();
}

#[tokio::test]
async fn ask_with_no_origin_is_403() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("leak"));
    let (status, body) = post_ask(fx.state(), "izzie", &question("q"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !daemon.is_finished(),
        "the daemon must not have been dialled"
    );
    daemon.abort();
}

/// AC4 / item 5: the bare router served with neither the loopback guard nor
/// the peer gate — so no `AdmittedBy` marker — refuses all three assistants
/// routes. Bound on `127.0.0.1:0`, the only address a test may bind; the
/// refusal comes from the missing marker, not the address.
#[tokio::test]
async fn ungated_listener_cannot_reach_assistants() {
    let fx = Fixture::new(&["izzie"]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let app = build_router(fx.state());
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    for (method, path) in [
        ("GET", "/api/console/assistants"),
        ("GET", "/api/console/assistants/izzie/turns"),
        // #12453: the handoffs route sits behind the same gate.
        ("GET", "/api/console/assistants/izzie/handoffs"),
        ("POST", "/api/console/assistants/izzie/ask"),
    ] {
        let req = client
            .request(method.parse().expect("method"), format!("{base}{path}"))
            .header("origin", base.clone())
            .body(question("q"));
        let status = req.send().await.expect("send").status();
        assert_eq!(
            status.as_u16(),
            403,
            "{method} {path} on an ungated listener"
        );
    }
    server.abort();
}

/// Item 7: one line per ask — instance, peer, length, outcome — and never the
/// question or the answer.
#[tokio::test]
async fn ask_log_names_the_peer_and_never_the_text() {
    capture_logs();
    let fx = Fixture::new(&["logcase"]);
    let secret_q = "QUESTION-TEXT-7f3a";
    let secret_a = "ANSWER-TEXT-91bc";
    let _daemon = fake_daemon(&fx.socket("logcase"), Duration::ZERO, answer(secret_a));
    let (status, _) = post_ask(fx.state(), "logcase", &question(secret_q), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK);
    let logs = logged();
    let line = logs
        .lines()
        .find(|l| l.contains("assistants: ask") && l.contains("instance=\"logcase\""))
        .unwrap_or_else(|| panic!("no ask line in:\n{logs}"));
    for field in [
        "listener=\"loopback\"",
        "peer_login=loopback",
        "question_bytes=18",
        "outcome=\"answer\"",
        "status=200",
        "duration_ms=",
    ] {
        assert!(line.contains(field), "`{field}` missing from: {line}");
    }
    assert!(
        !logs.contains(secret_q),
        "the question text reached the log"
    );
    assert!(!logs.contains(secret_a), "the answer text reached the log");
}

/// A fake daemon that accepts every connection and never replies.
fn silent_daemon(path: &Path) -> JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("bind fake daemon");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    })
}

/// #11748 review: N+1 concurrent asks against a slow daemon get exactly one
/// `429`, and the permits come back once the asks time out.
#[tokio::test]
async fn concurrent_asks_past_the_cap_are_429() {
    const CAP: usize = 2;
    let fx = Fixture::new(&["izzie"]);
    let _daemon = silent_daemon(&fx.socket("izzie"));
    let state = fx
        .state()
        .with_assistants_max_concurrent_asks(CAP)
        .with_assistants_ask_limits(AskLimits {
            ask_timeout: Duration::from_millis(600),
            ..AskLimits::default()
        });
    let mut in_flight = Vec::new();
    for _ in 0..CAP {
        let state = state.clone();
        in_flight.push(tokio::spawn(async move {
            post_ask(state, "izzie", &question("q"), Some(ORIGIN)).await
        }));
    }
    // Let the first CAP asks take their permits and reach the daemon.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (status, body) = post_ask(state.clone(), "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body, json!({ "error": "assistants busy", "kind": "busy" }));
    for task in in_flight {
        let (status, body) = task.await.expect("ask task");
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    }
    // The timed-out asks released their permits: the next ask is not busy.
    let (status, body) = post_ask(state, "izzie", &question("q"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
}

/// #12453 I7: an HTTP client that hangs up mid-ask drops the console's ask,
/// and with it the daemon stream, so the daemon reads EOF, its cancel signal.
///
/// The route is served on a real socket, as in production (`axum::serve`),
/// so the hang-up is a closed TCP connection, not a dropped future in the
/// test. The ask timeout stays at its 180 s default; EOF within 5 s can only
/// come from the dropped request.
#[tokio::test]
async fn a_client_hangup_mid_ask_closes_the_daemon_stream() {
    let fx = Fixture::new(&["izzie"]);
    let path = fx.socket("izzie");
    let uds = UnixListener::bind(&path).expect("bind fake daemon");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let (asked_tx, asked_rx) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(async move {
        let (stream, _) = uds.accept().await.expect("accept");
        let (read, _write) = stream.into_split();
        let mut read = BufReader::new(read);
        let mut line = String::new();
        read.read_line(&mut line).await.expect("read request");
        let _ = asked_tx.send(());
        let mut probe = [0u8; 1];
        // Never replies: only the console closing the stream ends this read.
        tokio::time::timeout(Duration::from_secs(5), read.read(&mut probe)).await
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = guard_loopback_listener(build_router(fx.state()), &listener).expect("guard");
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let body = question("a long one");
    let request = format!(
        "POST /api/console/assistants/izzie/ask HTTP/1.1\r\nHost: {addr}\r\n\
         Origin: http://{addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    client
        .write_all(request.as_bytes())
        .await
        .expect("send request");
    tokio::time::timeout(Duration::from_secs(5), asked_rx)
        .await
        .expect("the daemon got no ask within 5 s")
        .expect("daemon task ended early");
    drop(client); // the HTTP client hangs up mid-ask
    let read = daemon.await.expect("daemon task");
    assert!(
        matches!(read, Ok(Ok(0))),
        "the daemon stream stayed open after the client hung up: {read:?}"
    );
    server.abort();
}

// ─── #14098: the opt-in live step stream ─────────────────────────────────────

/// POST `body` with `X-TA-Progress: <progress>`; status, content type and
/// the raw body text.
async fn post_ask_progress(
    state: AppState,
    id: &str,
    body: &str,
    progress: &str,
) -> (StatusCode, String, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(build_router(state), &listener).expect("loopback guard");
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/console/assistants/{id}/ask"))
        .header("host", host.clone())
        .header("content-type", "application/json")
        .header("origin", format!("http://{host}"))
        .header("x-ta-progress", progress)
        .body(Body::from(body.to_owned()))
        .expect("request");
    let resp = router.oneshot(req).await.expect("router response");
    let status = resp.status();
    let kind = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (
        status,
        kind,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
    )
}

/// One daemon activity line.
fn activity_line(value: Value) -> Vec<u8> {
    reply_line(&json!({ "activity": value }))
}

/// The body's lines as JSON values.
fn ndjson(text: &str) -> Vec<Value> {
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// Why: #14098 requirement 1 — with the header, the daemon's model and tool
/// steps reach the caller in order, checked and re-encoded, then one final
/// line with the plain route's status and body.
#[tokio::test]
async fn ask_with_progress_streams_checked_steps_then_one_final_line() {
    let fx = Fixture::new(&["izzie"]);
    let mut lines = Vec::new();
    lines.extend(activity_line(
        json!({"kind": "model", "state": "running", "at_ms": 1}),
    ));
    lines.extend(activity_line(
        json!({"kind": "model", "state": "done", "at_ms": 9, "ms": 8, "text": "SECRET14098"}),
    ));
    lines.extend(activity_line(
        json!({"kind": "tool", "state": "running", "name": "gmail_search", "at_ms": 10}),
    ));
    // Not a plain name: dropped, never passed on.
    lines.extend(activity_line(
        json!({"kind": "tool", "state": "running", "name": "/private/x", "at_ms": 10}),
    ));
    lines.extend(activity_line(
        json!({"kind": "tool", "state": "done", "name": "gmail_search", "at_ms": 30, "ms": 20}),
    ));
    lines.extend(answer("forty-two"));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, lines);
    let (status, kind, text) =
        post_ask_progress(fx.state(), "izzie", &question("what is it?"), "1").await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(kind, "application/x-ndjson");
    assert_eq!(
        ndjson(&text),
        vec![
            json!({"activity": {"kind": "model", "state": "running", "at_ms": 1}}),
            json!({"activity": {"kind": "model", "state": "done", "at_ms": 9, "ms": 8}}),
            json!({"activity": {"kind": "tool", "state": "running", "name": "gmail_search", "at_ms": 10}}),
            json!({"activity": {"kind": "tool", "state": "done", "name": "gmail_search", "at_ms": 30, "ms": 20}}),
            json!({"status": 200, "body": {"instance": "izzie", "answer": "forty-two", "files": [], "owner": false}}),
        ]
    );
    let seen = daemon.await.expect("daemon task");
    assert_eq!(
        seen.request,
        json!({ "protocol": 1, "question": "what is it?", "origin": "chat", "progress": true })
    );
}

/// Why: #14098 requirement 1 — any header value but `1` is the plain route:
/// one JSON body and no `progress` in the daemon request.
#[tokio::test]
async fn ask_with_another_progress_value_is_the_plain_route() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("forty-two"));
    let (status, kind, text) =
        post_ask_progress(fx.state(), "izzie", &question("what is it?"), "0").await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(kind, "application/json");
    assert_eq!(
        serde_json::from_str::<Value>(&text).expect("json"),
        json!({ "instance": "izzie", "answer": "forty-two", "files": [], "owner": false })
    );
    let seen = daemon.await.expect("daemon task");
    assert_eq!(
        seen.request,
        json!({ "protocol": 1, "question": "what is it?", "origin": "chat" })
    );
}

/// Why: #14098 requirement 1 — a daemon that hangs up mid-step leaves no
/// open step: the console settles it as failed before the final `502` line.
#[tokio::test]
async fn ask_with_progress_settles_the_open_step_when_the_daemon_hangs_up() {
    let fx = Fixture::new(&["izzie"]);
    let lines = activity_line(
        json!({"kind": "tool", "state": "running", "name": "web_search", "at_ms": 4}),
    );
    let _daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, lines);
    let (status, _, text) = post_ask_progress(fx.state(), "izzie", &question("q"), "1").await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let got = ndjson(&text);
    assert_eq!(got.len(), 3, "{text}");
    assert_eq!(
        got[1],
        json!({"activity": {"kind": "tool", "state": "failed", "name": "web_search", "at_ms": 4}})
    );
    assert_eq!(got[2]["status"], 502);
    assert_eq!(got[2]["body"]["kind"], "disconnected");
}

/// Why: #14098 — a refusal before the dial is the plain refusal, header or
/// not; a daemon that is not running is found at the dial, so it is the
/// stream's one final line with the plain `503` body.
#[tokio::test]
async fn ask_with_progress_refuses_before_the_dial_as_before() {
    let fx = Fixture::new(&["izzie"]);
    let (status, kind, text) = post_ask_progress(fx.state(), "nosuch", &question("q"), "1").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(kind, "application/json");
    let (status, kind, text) = post_ask_progress(fx.state(), "izzie", &question("q"), "1").await;
    assert_eq!(
        (status, kind.as_str()),
        (StatusCode::OK, "application/x-ndjson"),
        "{text}"
    );
    let got = ndjson(&text);
    assert_eq!(got.len(), 1, "{text}");
    assert_eq!(got[0]["status"], 503);
    assert_eq!(got[0]["body"]["error"], "assistant not running");
}

#[tokio::test]
async fn reply_feedback_is_scoped_and_separate_from_the_question() {
    let fx = Fixture::new(&["izzie"]);
    let daemon = fake_daemon(
        &fx.socket("izzie"),
        Duration::ZERO,
        reply_line(
            &json!({"protocol": 4, "daemon_pid": 4242, "outcome": "answer", "answer": "ok"}),
        ),
    );
    let key = "thr_0000000000000000";
    let mut body = json!({"question": "continue", "thread_key": key, "thread_id": key,
        "reply_feedback": [["yes", true]]});
    let (status, _) = post_ask(fx.state(), "izzie", &body.to_string(), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    body["reply_feedback"] = json!([["a".repeat(64), false]]);
    let (status, got) = post_ask(fx.state(), "izzie", &body.to_string(), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    let request = daemon.await.expect("daemon task").request;
    assert_eq!(request["question"], "continue");
    assert_eq!(request["reply_feedback"], body["reply_feedback"]);
    assert_eq!(request["origin"], "chat");
}

// ─── #14811: spoken turns ────────────────────────────────────────────────────

/// #14811: `spoken: true` goes to the daemon as `"spoken": true` and
/// `"input": "spoken"` at protocol 9, the highest floor of the ask, with
/// files too.
#[tokio::test]
async fn ask_forwards_spoken_at_protocol_9() {
    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 9, "daemon_pid": 1, "outcome": "answer", "answer": "heard"
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let body = json!({ "question": "yes", "spoken": true }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["answer"], "heard", "{got}");
    assert_eq!(
        daemon.await.expect("daemon task").request,
        json!({ "protocol": 9, "question": "yes", "origin": "chat", "spoken": true,
                "input": "spoken" })
    );

    let fx = Fixture::new(&["izzie"]);
    let reply = reply_line(&json!({
        "protocol": 9, "daemon_pid": 1, "outcome": "answer", "answer": "seen"
    }));
    let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
    let name = "att_0123456789abcdef-a.txt";
    let body = json!({
        "question": "look", "thread_id": "thr_0123456789abcdef", "attachments": [name],
        "spoken": true
    })
    .to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    let seen = daemon.await.expect("daemon task").request;
    assert_eq!(
        (
            seen["protocol"].clone(),
            seen["spoken"].clone(),
            seen["input"].clone()
        ),
        (json!(9), json!(true), json!("spoken"))
    );
}

/// #14811: a typed ask, and one with `spoken: false`, keep their bytes: no
/// `spoken` key and the protocol they had.
#[tokio::test]
async fn a_typed_ask_carries_no_spoken_key() {
    for body in [
        question("yes"),
        json!({ "question": "yes", "spoken": false }).to_string(),
    ] {
        let fx = Fixture::new(&["izzie"]);
        let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, answer("ok"));
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::OK, "{body}: {got}");
        assert_eq!(
            daemon.await.expect("daemon task").request,
            json!({ "protocol": 1, "question": "yes", "origin": "chat" }),
            "{body}"
        );
    }
}

/// #14811: a `spoken` that is not a JSON boolean is `400` before any dial.
/// No daemon listens, so a dial would be `503`.
#[tokio::test]
async fn ask_with_a_non_boolean_spoken_is_400_and_never_dials() {
    let fx = Fixture::new(&["izzie"]);
    for spoken in [
        json!("yes"),
        json!(1),
        Value::Null,
        json!("true"),
        json!([true]),
    ] {
        let body = json!({ "question": "yes", "spoken": spoken }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {got}");
        assert!(got.to_string().contains("spoken"), "{body}: {got}");
    }
}

/// #14811: the mark goes to the daemon as `"input"` at protocol 9. A typed
/// mark goes alone; a spoken one also as `"spoken": true`, so a daemon that
/// reads only the older marker still refuses its yes; `spoken: true` wins
/// over a typed mark.
#[tokio::test]
async fn ask_forwards_the_input_mark_at_protocol_9() {
    let cases = [
        (
            json!({ "question": "yes", "input": "typed" }),
            json!({ "protocol": 9, "question": "yes", "origin": "chat", "input": "typed" }),
        ),
        (
            json!({ "question": "yes", "input": "spoken" }),
            json!({ "protocol": 9, "question": "yes", "origin": "chat", "spoken": true,
                    "input": "spoken" }),
        ),
        (
            json!({ "question": "yes", "input": "typed", "spoken": true }),
            json!({ "protocol": 9, "question": "yes", "origin": "chat", "spoken": true,
                    "input": "spoken" }),
        ),
    ];
    for (body, want) in cases {
        let fx = Fixture::new(&["izzie"]);
        let reply = reply_line(&json!({
            "protocol": 9, "daemon_pid": 1, "outcome": "answer", "answer": "ok"
        }));
        let daemon = fake_daemon(&fx.socket("izzie"), Duration::ZERO, reply);
        let sent = body.to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &sent, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::OK, "{sent}: {got}");
        assert_eq!(daemon.await.expect("daemon task").request, want, "{sent}");
    }
}

/// #14811: an `input` that is not `"typed"` or `"spoken"`, `null` included,
/// is `400` before any dial. No daemon listens, so a dial would be `503`.
#[tokio::test]
async fn ask_with_a_malformed_input_mark_is_400_and_never_dials() {
    let fx = Fixture::new(&["izzie"]);
    for input in [
        json!("Typed"),
        json!("voice"),
        json!(""),
        json!(true),
        Value::Null,
        json!(["typed"]),
    ] {
        let body = json!({ "question": "yes", "input": input }).to_string();
        let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {got}");
        assert!(got.to_string().contains("input"), "{body}: {got}");
    }
}

/// #14811: a daemon built before the spoken protocol answers 1 to 5, 7 and 8
/// and refuses 9. The spoken ask is a `502 protocol_mismatch`, never an
/// answer; the same daemon still answers a typed ask.
#[tokio::test]
async fn a_spoken_ask_to_an_older_daemon_is_refused_not_answered() {
    /// One connection of a daemon that speaks 1 to 5, 7 and 8.
    fn older_daemon(listener: UnixListener) -> JoinHandle<Value> {
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read)
                .read_line(&mut line)
                .await
                .expect("read");
            let request: Value = serde_json::from_str(&line).expect("json");
            let protocol = request["protocol"].as_u64().unwrap_or(0);
            let reply = if matches!(protocol, 1..=5 | 7 | 8) {
                json!({"protocol": protocol, "daemon_pid": 1, "outcome": "answer",
                       "answer": "granted?"})
            } else {
                json!({"protocol": 4, "daemon_pid": 1, "outcome": "error",
                       "kind": "protocol_mismatch",
                       "message": "the client speaks protocol 9, this daemon speaks 1 to 5, 7 and 8"})
            };
            write.write_all(&reply_line(&reply)).await.expect("write");
            request
        })
    }
    let fx = Fixture::new(&["izzie"]);
    let path = fx.socket("izzie");
    let listener = UnixListener::bind(&path).expect("bind");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let daemon = older_daemon(listener);
    let body = json!({ "question": "yes", "spoken": true }).to_string();
    let (status, got) = post_ask(fx.state(), "izzie", &body, Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{got}");
    assert_eq!(got["kind"], "protocol_mismatch", "{got}");
    assert!(got.get("answer").is_none(), "{got}");
    assert_eq!(daemon.await.expect("daemon")["protocol"], 9);

    std::fs::remove_file(&path).expect("unlink");
    let listener = UnixListener::bind(&path).expect("bind");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let daemon = older_daemon(listener);
    let (status, got) = post_ask(fx.state(), "izzie", &question("yes"), Some(ORIGIN)).await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(daemon.await.expect("daemon")["protocol"], 1);
}
