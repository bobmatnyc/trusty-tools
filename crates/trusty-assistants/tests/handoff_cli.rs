//! `ta handoff` against the built binary (#11650, slice 3c).
//!
//! Why: the production clients — `tm serve --stdio` over MCP and `task.run`
//! on the tcode socket — are only proven by running the binary. No test may
//! reach a real tm daemon or tcode, so tm is a fake `tm` script on `PATH`
//! that speaks MCP over stdio, and tc is a mock server on the socket path
//! `TRUSTY_DATA_DIR_OVERRIDE` resolves. Every run is under a temporary
//! `$HOME` with a short `/tmp` data directory.
//! Test: this file IS the test.

mod common;

use std::path::PathBuf;
use std::process::Output;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;
use trusty_common::uds::server::{RpcError, RpcFallback, RpcRouter, RpcServeOptions, serve_until};

/// A fake `tm serve --stdio`: answers `initialize`, `session_new`,
/// `session_activity`, `session_send` and (#12797) `session_stop`, and logs
/// every request line. After `session_stop` the session reads `stopped`.
const FAKE_TM: &str = r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$FAKE_TM_LOG"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) body='{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fake-tm","version":"0"}}' ;;
    *'"name":"session_new"'*) body='{"content":[{"type":"text","text":"{\"id\":\"tm-fake-1\",\"state\":\"active\"}"}],"isError":false}' ;;
    *'"name":"session_activity"'*) state=active; [ -e "$FAKE_TM_LOG.stopped" ] && state=stopped
      body='{"content":[{"type":"text","text":"{\"id\":\"tm-fake-1\",\"state\":\"'"$state"'\",\"runtime_active\":true}"}],"isError":false}' ;;
    *'"name":"session_stop"'*) : > "$FAKE_TM_LOG.stopped"
      body='{"content":[{"type":"text","text":"{\"id\":\"tm-fake-1\",\"state\":\"stopped\"}"}],"isError":false}' ;;
    *'"name":"session_send"'*) body='{"content":[{"type":"text","text":"{\"id\":\"tm-fake-1\",\"sent\":true,\"submit_state\":\"submitted\"}"}],"isError":false}' ;;
    *) body='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$body"
done
"#;

struct Env {
    home: TempDir,
    data: TempDir,
    bin: TempDir,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("home");
        std::fs::create_dir_all(home.path().join("trusty-agents").join("e2e")).expect("instance");
        let data = tempfile::Builder::new()
            .prefix("ta-")
            .tempdir_in("/tmp")
            .expect("data");
        let bin = tempfile::tempdir().expect("bin");
        let tm = bin.path().join("tm");
        // #10248: no write fd to the stub in this process.
        trusty_common::exec_stub::write_executable(&tm, FAKE_TM).expect("fake tm");
        Self { home, data, bin }
    }

    fn handoff(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        common::ta(&self.home)
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.data.path())
            .env("PATH", path)
            .env("FAKE_TM_LOG", self.tm_log())
            .arg("handoff")
            .args(args)
            .output()
            .expect("run ta handoff")
    }

    fn tm_log(&self) -> PathBuf {
        self.bin.path().join("tm.log")
    }

    fn ledger(&self) -> String {
        std::fs::read_to_string(
            self.home
                .path()
                .join("trusty-agents/e2e/stores/handoffs.jsonl"),
        )
        .unwrap_or_default()
    }

    fn tc_socket(&self) -> PathBuf {
        self.data
            .path()
            .join("trusty-code")
            .join("trusty-code.sock")
    }
}

fn report(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("one JSON report")
}

/// Why: item 1 — no default target, and an unknown one is a clear error.
/// Test: itself.
#[test]
fn handoff_without_a_target_is_refused() {
    let env = Env::new();
    let out = env.handoff(&["e2e", "do", "it"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("there is no default target"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = env.handoff(&["e2e", "--to", "tx", "do", "it"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown handoff target `tx`"));
    assert!(env.ledger().is_empty());
}

/// Why: item 2 through the real MCP client — the first tm handoff creates
/// the session, the second sends into it; the task text arrives unchanged.
/// Test: itself.
#[test]
fn handoff_to_tm_creates_then_reuses_the_session() {
    let env = Env::new();
    let first = report(&env.handoff(&["e2e", "--to", "tm", "--", "plan the \"release\""]));
    assert_eq!(first["handle"], "tm-fake-1");
    assert_eq!(first["tm_session"], json!({"kind": "created"}));
    let second = report(&env.handoff(&["e2e", "--to", "tm", "then ship"]));
    assert_eq!(second["handle"], "tm-fake-1");
    assert_eq!(second["tm_session"], json!({"kind": "reused"}));

    let log = std::fs::read_to_string(env.tm_log()).expect("tm log");
    let calls: Vec<Value> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["method"] == "tools/call")
        .map(|v| v["params"].clone())
        .collect();
    assert_eq!(calls.len(), 3, "{log}");
    assert_eq!(calls[0]["name"], "session_new");
    assert_eq!(calls[0]["arguments"]["task"], "plan the \"release\"");
    assert_eq!(calls[0]["arguments"]["ephemeral"], false);
    assert_eq!(calls[1]["name"], "session_activity");
    assert_eq!(calls[2]["name"], "session_send");
    assert_eq!(calls[2]["arguments"]["text"], "then ship");
    assert_eq!(env.ledger().lines().count(), 4);
}

/// Why (#11742): `-h` after the flags is task text; the handoff is sent and
/// usage is not printed.
/// Test: itself.
#[test]
fn a_help_word_in_the_task_is_sent_not_treated_as_help() {
    let env = Env::new();
    let out = report(&env.handoff(&["e2e", "--to", "tm", "do", "-h"]));
    assert_eq!(out["handle"], "tm-fake-1");
    let log = std::fs::read_to_string(env.tm_log()).expect("tm log");
    let task = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["params"]["name"] == "session_new")
        .map(|v| v["params"]["arguments"]["task"].clone());
    assert_eq!(task, Some(json!("do -h")), "{log}");
}

/// Records every `task.run` and answers a fixed session id.
struct MockTcode(Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl RpcFallback for MockTcode {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        if method != "task.run" {
            return Err(RpcError::new(-32601, "method not found"));
        }
        self.0.lock().expect("seen").push(params);
        Ok(json!({"session_id": "tc-sess-7", "status": "running"}))
    }
}

/// Why: items 3 and 4 through the real tc client — `task.run`'s session id
/// is printed, and a retry with the same key dispatches nothing.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_to_tc_prints_the_handle_once_per_key() {
    let env = Env::new();
    let socket = env.tc_socket();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(MockTcode(Arc::clone(&seen))));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });

    let run = |env: &Env| env.handoff(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]);
    let first = tokio::task::block_in_place(|| report(&run(&env)));
    assert_eq!(
        (&first["handle"], &first["replayed"]),
        (&json!("tc-sess-7"), &json!(false))
    );
    let again = tokio::task::block_in_place(|| report(&run(&env)));
    assert_eq!(again["replayed"], true);
    // #13648: the one `task.run` carries the handoff's managed session id.
    let seen = seen.lock().expect("seen").clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["task_description"], "build it");
    let managed = seen[0]["managed_session_id"].as_str().unwrap_or_default();
    assert!(uuid::Uuid::parse_str(managed).is_ok(), "{seen:?}");
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13006 — `ta handoff verify` answers bad stdin with exit 2 and the
/// single line `fail malformed`, before any Keychain read or store access,
/// so this runs on every host without the login Keychain.
/// Test: itself.
#[test]
fn handoff_verify_refuses_bad_stdin_with_exit_2_and_one_line() {
    use std::io::Write as _;
    use std::process::Stdio;
    let env = Env::new();
    let inputs: [&[u8]; 4] = [b"", b"[]", b"{\"contract\":2}", b"not json"];
    for input in inputs {
        let mut child = common::ta(&env.home)
            .env("TRUSTY_DATA_DIR_OVERRIDE", env.data.path())
            .args(["handoff", "verify"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ta");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input).expect("write stdin");
        drop(stdin);
        let out = child.wait_with_output().expect("wait");
        assert_eq!(out.status.code(), Some(2), "{input:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "fail malformed\n");
        assert!(!env.data.path().join("approval-proof-nonces.v1").exists());
    }
}

/// Answers `task.run` with `tc-sess-7` and `session.status` with `status`;
/// records every method called (#12797).
struct StatusTcode {
    methods: Arc<Mutex<Vec<String>>>,
    status: Arc<Mutex<Value>>,
}

#[async_trait]
impl RpcFallback for StatusTcode {
    async fn call(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
        self.methods
            .lock()
            .expect("methods")
            .push(method.to_string());
        match method {
            "task.run" => Ok(json!({"session_id": "tc-sess-7", "status": "running"})),
            "session.status" => Ok(self.status.lock().expect("status").clone()),
            _ => Err(RpcError::new(-32601, "method not found")),
        }
    }
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Why: #12797 AC1 to AC4 through the real tc client — `--status` and
/// `--result` read `session.status` and never call `task.run`; the ledger
/// bytes do not change; a session is read by id; the same key in a fresh
/// process replays without a second dispatch.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_read_tc_without_dispatching() {
    let env = Env::new();
    let socket = env.tc_socket();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let status = Arc::new(Mutex::new(json!({"id": "tc-sess-7", "status": "running"})));
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let mock = StatusTcode {
        methods: Arc::clone(&methods),
        status: Arc::clone(&status),
    };
    let router = Arc::new(RpcRouter::new().fallback(mock));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let run = |args: &[&str]| tokio::task::block_in_place(|| env.handoff(args));

    let first = report(&run(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]));
    assert_eq!(first["handle"], "tc-sess-7");
    let ledger = env.ledger();

    let shown = report(&run(&["e2e", "--status", "k1"]));
    assert_eq!(
        shown,
        json!({"key": "k1", "target": "tc", "ledger": "dispatched",
               "handle": "tc-sess-7", "state": "running", "finished": false})
    );
    assert_eq!(
        stdout(&run(&["e2e", "--result", "k1"])),
        "not finished\nstate: running\n"
    );
    *status.lock().expect("status") = json!({"id": "tc-sess-7", "status": "finished",
        "result": {"status": "passed", "summary": "changed 2 files"}});
    assert_eq!(
        stdout(&run(&["e2e", "--result", "k1"])),
        "changed 2 files\n"
    );
    let by_id = ["e2e", "--result", "--session", "tc-sess-7", "--to", "tc"];
    assert_eq!(stdout(&run(&by_id[..])), "changed 2 files\n");

    let again = report(&run(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]));
    assert_eq!(again["replayed"], true);
    let seen = methods.lock().expect("methods").clone();
    assert_eq!(
        seen.iter().filter(|m| *m == "task.run").count(),
        1,
        "{seen:?}"
    );
    assert_eq!(seen.len(), 5, "{seen:?}");
    assert_eq!(env.ledger(), ledger, "no ledger byte changed");
    let approvals = env
        .home
        .path()
        .join("trusty-agents/e2e/stores/approvals.jsonl");
    assert!(!approvals.exists());
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #12797 AC2 — an unknown key exits non-zero with a plain message and
/// creates no ledger.
/// Test: itself.
#[test]
fn handoff_status_of_an_unknown_key_exits_nonzero() {
    let env = Env::new();
    for flag in ["--status", "--result"] {
        let out = env.handoff(&["e2e", flag, "nope"]);
        assert_eq!(out.status.code(), Some(1), "{flag}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("no handoff with key `nope`"),
            "{flag}: {stderr}"
        );
        assert!(out.stdout.is_empty(), "{flag}");
    }
    assert!(!env.home.path().join("trusty-agents/e2e/stores").exists());
}

/// Why: #12797 — tm's live state comes from `session_activity` alone; a tm
/// session has no per-task end, so `--result` says so instead of guessing.
/// Test: itself.
#[test]
fn handoff_status_reads_the_tm_session_state_only() {
    let env = Env::new();
    report(&env.handoff(&["e2e", "--to", "tm", "--key", "t1", "plan", "it"]));
    let shown = report(&env.handoff(&["e2e", "--status", "t1"]));
    assert_eq!(
        (&shown["ledger"], &shown["handle"], &shown["state"]),
        (&json!("dispatched"), &json!("tm-fake-1"), &json!("active"))
    );
    assert_eq!(
        stdout(&env.handoff(&["e2e", "--result", "t1"])),
        "result unavailable: tm reports no per-task output\nstate: active\n"
    );
    let log = std::fs::read_to_string(env.tm_log()).expect("tm log");
    let calls: Vec<Value> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["method"] == "tools/call")
        .map(|v| v["params"].clone())
        .collect();
    assert_eq!(calls.len(), 3, "{log}");
    assert_eq!(calls[0]["name"], "session_new");
    for call in &calls[1..] {
        assert_eq!(call["name"], "session_activity", "{log}");
        assert_eq!(call["arguments"]["lines"], 1, "{log}");
    }
}

/// Answers `task.run` with `tc-sess-<n>`, `session.status` from a map, and
/// `session.cancel` by marking the session `cancelled`; records every method
/// called (#12797).
#[derive(Clone, Default)]
struct CancelTcode {
    methods: Arc<Mutex<Vec<String>>>,
    statuses: Arc<Mutex<std::collections::HashMap<String, String>>>,
}

impl CancelTcode {
    fn count(&self, method: &str) -> usize {
        let methods = self.methods.lock().expect("methods");
        methods.iter().filter(|m| *m == method).count()
    }
}

#[async_trait]
impl RpcFallback for CancelTcode {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.methods
            .lock()
            .expect("methods")
            .push(method.to_string());
        let mut statuses = self.statuses.lock().expect("statuses");
        let id = params["session_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        match method {
            "task.run" => {
                let id = format!("tc-sess-{}", statuses.len() + 1);
                statuses.insert(id.clone(), "running".to_string());
                Ok(json!({"session_id": id, "status": "running"}))
            }
            "session.status" => match statuses.get(&id) {
                Some(status) => Ok(json!({"id": id, "status": status})),
                None => Err(RpcError::new(-32007, "session not found")),
            },
            "session.cancel" => {
                statuses.insert(id.clone(), "cancelled".to_string());
                Ok(json!({"id": id, "status": "cancelled"}))
            }
            _ => Err(RpcError::new(-32601, "method not found")),
        }
    }
}

/// The `kind` of every ledger line, in order.
fn ledger_kinds(env: &Env) -> Vec<String> {
    env.ledger()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| v["kind"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Why: #12797 AC1 and AC3 through the real binary and the real tc client —
/// `--cancel` calls `session.cancel` once between a `cancel_intent` and a
/// `cancelled` row; `--status` then reads `cancelled`; a second `--cancel`
/// and a re-dispatch of the key are refused with no call. A `cancel_intent`
/// left by a crash after the call reconciles with no second call.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_cancel_stops_a_tc_handoff_once_and_reconciles() {
    let env = Env::new();
    let socket = env.tc_socket();
    let mock = CancelTcode::default();
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(mock.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let run = |args: &[&str]| tokio::task::block_in_place(|| env.handoff(args));

    let first = report(&run(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]));
    assert_eq!(first["handle"], "tc-sess-1");
    let cancelled = report(&run(&["e2e", "--cancel", "k1"]));
    assert_eq!(
        cancelled,
        json!({"key": "k1", "target": "tc", "outcome": "cancelled", "handle": "tc-sess-1"})
    );
    assert_eq!(mock.count("session.cancel"), 1);
    assert_eq!(
        ledger_kinds(&env),
        ["intent", "done", "cancel_intent", "cancelled"]
    );
    let shown = report(&run(&["e2e", "--status", "k1"]));
    assert_eq!(shown["ledger"], "cancelled");

    let ledger = env.ledger();
    // Already cancelled: the same reason line, exit zero, no second call.
    let again = report(&run(&["e2e", "--cancel", "k1"]));
    assert_eq!(again["outcome"], "refused", "{again}");
    assert_eq!(again["reason"], "it is already cancelled; nothing was sent");
    let redispatch = run(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]);
    assert!(!redispatch.status.success());
    assert!(
        String::from_utf8_lossy(&redispatch.stderr).contains("was cancelled"),
        "{}",
        String::from_utf8_lossy(&redispatch.stderr)
    );
    assert_eq!(env.ledger(), ledger, "no ledger byte changed");
    assert_eq!(mock.count("session.cancel"), 1);
    assert_eq!(mock.count("task.run"), 1);

    // A crash after the target call: the intent is on disk, the session is
    // stopped, `cancelled` is missing.
    report(&run(&["e2e", "--to", "tc", "--key", "k2", "build", "it"]));
    mock.statuses
        .lock()
        .expect("statuses")
        .insert("tc-sess-2".into(), "cancelled".into());
    let intent = json!({"kind": "cancel_intent", "v": 1, "key": "k2",
                        "at": "2026-01-01T00:00:00Z"});
    let path = env
        .home
        .path()
        .join("trusty-agents/e2e/stores/handoffs.jsonl");
    let mut text = env.ledger();
    text.push_str(&format!("{intent}\n"));
    std::fs::write(&path, text).expect("append intent");
    let reconciled = report(&run(&["e2e", "--cancel", "k2"]));
    assert_eq!(reconciled["outcome"], "reconciled", "{reconciled}");
    assert_eq!(mock.count("session.cancel"), 1, "never cancelled twice");
    assert_eq!(
        ledger_kinds(&env).last().map(String::as_str),
        Some("cancelled")
    );
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #12797 AC2 — an unknown key exits non-zero with a plain message,
/// calls nothing and creates no ledger.
/// Test: itself.
#[test]
fn handoff_cancel_of_an_unknown_key_exits_nonzero_and_writes_nothing() {
    let env = Env::new();
    let out = env.handoff(&["e2e", "--cancel", "nope"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no handoff with key `nope`"), "{stderr}");
    assert!(out.stdout.is_empty());
    assert!(!env.home.path().join("trusty-agents/e2e/stores").exists());
    assert!(!env.tm_log().exists(), "tm was never started");
}

/// Why: #12797 — a tm handoff is cancelled with `session_stop` on the
/// recorded session, once; a second `--cancel` calls nothing.
/// Test: itself.
#[test]
fn handoff_cancel_stops_a_tm_session_once() {
    let env = Env::new();
    report(&env.handoff(&["e2e", "--to", "tm", "--key", "t1", "plan", "it"]));
    let cancelled = report(&env.handoff(&["e2e", "--cancel", "t1"]));
    assert_eq!(
        (&cancelled["outcome"], &cancelled["handle"]),
        (&json!("cancelled"), &json!("tm-fake-1"))
    );
    let again = report(&env.handoff(&["e2e", "--cancel", "t1"]));
    assert_eq!(again["outcome"], "refused");
    let log = std::fs::read_to_string(env.tm_log()).expect("tm log");
    let calls: Vec<Value> = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["method"] == "tools/call")
        .map(|v| v["params"].clone())
        .collect();
    let names: Vec<&str> = calls.iter().filter_map(|c| c["name"].as_str()).collect();
    assert_eq!(
        names,
        ["session_new", "session_activity", "session_stop"],
        "{log}"
    );
    assert_eq!(calls[2]["arguments"]["session_id"], "tm-fake-1");
    assert_eq!(
        ledger_kinds(&env),
        ["intent", "done", "cancel_intent", "cancelled"]
    );
}

/// Why: #12797 — a finished handoff ends not cancelled, so `--cancel` exits
/// non-zero with the plain reason, calls no `session_stop` and changes no
/// ledger byte. The proposed, declined and failed classes are covered where
/// the ledger states are built (`cancel_tests.rs`).
/// Test: itself.
#[test]
fn handoff_cancel_of_a_finished_key_exits_nonzero_and_calls_nothing() {
    let env = Env::new();
    report(&env.handoff(&["e2e", "--to", "tm", "--key", "f1", "plan", "it"]));
    // The fake tm reads a session as stopped once this marker exists.
    std::fs::write(format!("{}.stopped", env.tm_log().display()), "").expect("mark stopped");
    let ledger = env.ledger();
    let out = env.handoff(&["e2e", "--cancel", "f1"]);
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("already finished"), "{stderr}");
    assert_eq!(env.ledger(), ledger, "no ledger byte changed");
    let log = std::fs::read_to_string(env.tm_log()).expect("tm log");
    assert!(!log.contains("session_stop"), "{log}");
}

/// Why: #12797 — `--result` for a key whose tc run ended without a result
/// exits 3 from the real binary; the error escaping `ta handoff` applies
/// must keep that status. A finished key still exits 0 with its result.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_result_exits_3_for_no_result_and_0_for_a_finished_key() {
    let env = Env::new();
    let socket = env.tc_socket();
    let status = Arc::new(Mutex::new(json!({"id": "tc-sess-7", "status": "failed",
        "result": {"status": "failed", "summary": "never shown"}})));
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let mock = StatusTcode {
        methods: Arc::new(Mutex::new(Vec::new())),
        status: Arc::clone(&status),
    };
    let router = Arc::new(RpcRouter::new().fallback(mock));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let run = |args: &[&str]| tokio::task::block_in_place(|| env.handoff(args));
    report(&run(&["e2e", "--to", "tc", "--key", "k1", "build", "it"]));

    let ended = run(&["e2e", "--result", "k1"]);
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(3), "stderr: {stderr}");
    assert_eq!(
        String::from_utf8_lossy(&ended.stdout),
        "no result\nstate: failed\n"
    );
    assert!(stderr.contains("no result"), "{stderr}");

    *status.lock().expect("status") = json!({"id": "tc-sess-7", "status": "finished",
        "result": {"status": "passed", "summary": "changed 2 files"}});
    let done = run(&["e2e", "--result", "k1"]);
    assert_eq!(done.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&done.stdout), "changed 2 files\n");
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13648 — `--result` for a known key whose target cannot be read
/// printed `state unavailable: …` and exited 0, so a script read it as a
/// result. It keeps the text and exits 4; #13604: `--status` exits 4 too.
/// Test: itself.
#[test]
fn handoff_result_exits_nonzero_when_the_state_is_unavailable() {
    let env = Env::new();
    let stores = env.home.path().join("trusty-agents/e2e/stores");
    std::fs::create_dir_all(&stores).expect("stores");
    let rows = [
        r#"{"kind":"intent","v":1,"key":"k1","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it"}"#,
        r#"{"kind":"done","v":1,"key":"k1","at":"2026-12-01T00:00:01Z","result":{"outcome":"dispatched","handle":"tc-sess-7"}}"#,
    ];
    std::fs::write(
        stores.join("handoffs.jsonl"),
        format!("{}\n", rows.join("\n")),
    )
    .expect("ledger");

    // No tcode answers on the socket.
    let out = env.handoff(&["e2e", "--result", "k1"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("state unavailable: "), "{text}");
    assert_eq!(
        out.status.code(),
        Some(4),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = env.handoff(&["e2e", "--status", "k1"]);
    assert_eq!(status.status.code(), Some(4), "{status:?}");
}

/// Why: #13648 — after a tcode restart `session.status` answers `-32007`.
/// `--status --session <id>` then prints its JSON line with no state, says
/// so on stderr and exits 4, so a script never reads it as a live state.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_of_an_unreadable_session_exits_4() {
    let env = Env::new();
    let socket = env.tc_socket();
    // No session is known, so `session.status` answers -32007.
    let mock = CancelTcode::default();
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(mock.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let args = ["e2e", "--status", "--session", "tc-gone", "--to", "tc"];
    let out = tokio::task::block_in_place(|| env.handoff(&args));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "stderr: {stderr}");
    assert!(stderr.contains("state unavailable"), "{stderr}");
    let shown: Value = serde_json::from_slice(&out.stdout).expect("one JSON report");
    assert_eq!(shown["handle"], "tc-gone", "{shown}");
    assert!(shown["state_unavailable"].is_string(), "{shown}");
    assert!(shown.get("state").is_none(), "no state claimed: {shown}");
    assert!(shown.get("finished").is_none(), "{shown}");
    // #13604: `--result` for the same session exits 4 too.
    let args = ["e2e", "--result", "--session", "tc-gone", "--to", "tc"];
    let out = tokio::task::block_in_place(|| env.handoff(&args));
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert_eq!(mock.count("session.status"), 2);
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13648 — after a tcode restart the status read of a dispatched key
/// answers `-32007`. `--cancel` exits non-zero, writes no `cancel_intent`
/// or `cancelled` row and never sends `session.cancel`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_cancel_of_an_unreadable_tc_key_sends_and_writes_nothing() {
    let env = Env::new();
    let stores = env.home.path().join("trusty-agents/e2e/stores");
    std::fs::create_dir_all(&stores).expect("stores");
    let rows = [
        r#"{"kind":"intent","v":1,"key":"k1","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it"}"#,
        r#"{"kind":"done","v":1,"key":"k1","at":"2026-12-01T00:00:01Z","result":{"outcome":"dispatched","handle":"tc-sess-7"}}"#,
    ];
    std::fs::write(
        stores.join("handoffs.jsonl"),
        format!("{}\n", rows.join("\n")),
    )
    .expect("ledger");
    let ledger = env.ledger();
    let socket = env.tc_socket();
    // The restarted tcode holds no `tc-sess-7`: `session.status` is -32007.
    let mock = CancelTcode::default();
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(mock.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let out = tokio::task::block_in_place(|| env.handoff(&["e2e", "--cancel", "k1"]));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "stderr: {stderr}");
    assert!(stderr.contains("nothing was sent or written"), "{stderr}");
    assert_eq!(env.ledger(), ledger, "no ledger byte changed");
    assert_eq!(ledger_kinds(&env), ["intent", "done"]);
    assert_eq!(mock.count("session.status"), 1);
    assert_eq!(mock.count("session.cancel"), 0, "session.cancel never sent");
    let _ = stop.send(());
    server.await.expect("server");
}

/// #13601: the rows of key `k1`, dispatched to tc as `tc-sess-7`.
const K1_ROWS: [&str; 2] = [
    r#"{"kind":"intent","v":1,"key":"k1","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it"}"#,
    r#"{"kind":"done","v":1,"key":"k1","at":"2026-12-01T00:00:01Z","result":{"outcome":"dispatched","handle":"tc-sess-7"}}"#,
];

/// Write `body` as the instance's handoff ledger; returns the stores dir.
fn seed_ledger(env: &Env, body: &str) -> PathBuf {
    let stores = env.home.path().join("trusty-agents/e2e/stores");
    std::fs::create_dir_all(&stores).expect("stores");
    std::fs::write(stores.join("handoffs.jsonl"), body).expect("ledger");
    stores
}

/// The file names in `dir`, sorted.
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    out.sort();
    out
}

/// A mock tcode on the env's socket that knows `tc-sess-7` as running, so a
/// read that fell back past a bad ledger would answer; returns the mock and
/// its stop handle.
fn serve_k1_tcode(
    env: &Env,
) -> (
    CancelTcode,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let mock = CancelTcode::default();
    mock.statuses
        .lock()
        .expect("statuses")
        .insert("tc-sess-7".to_string(), "running".to_string());
    let listener = trusty_common::uds::bind_hardened(&env.tc_socket()).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(mock.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    (mock, stop, server)
}

/// #13601: `--status` and `--result` for `k1` both exit 1 with `want` on
/// stderr and nothing on stdout, and neither tcode nor tm is called.
fn assert_unreadable_ledger(env: &Env, mock: &CancelTcode, want: &str) {
    for flag in ["--status", "--result"] {
        let out = tokio::task::block_in_place(|| env.handoff(&["e2e", flag, "k1"]));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{flag}: stderr: {stderr}");
        assert!(stderr.contains(want), "{flag}: {stderr}");
        assert!(out.stdout.is_empty(), "{flag}: {out:?}");
    }
    let methods = mock.methods.lock().expect("methods").clone();
    assert!(methods.is_empty(), "tcode called: {methods:?}");
    assert!(!env.tm_log().exists(), "tm never ran");
}

/// Why: #13601 — a ledger line that is not JSON makes `--status` and
/// `--result` report the ledger corrupt and exit 1; they read no target,
/// dispatch nothing and change no ledger byte (no quarantine file either).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_of_a_corrupt_ledger_exit_1_and_change_nothing() {
    let env = Env::new();
    let body = format!("{}\n{}\n{{not json\n", K1_ROWS[0], K1_ROWS[1]);
    let stores = seed_ledger(&env, &body);
    let (mock, stop, server) = serve_k1_tcode(&env);

    assert_unreadable_ledger(&env, &mock, "line 3 is corrupt");
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    assert_eq!(names(&stores), ["handoffs.jsonl"]);
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13601 — a partial ledger: a record cut short, with later writes
/// after it, is corrupt; `--status` and `--result` exit 1, read no target,
/// dispatch nothing and change no ledger byte.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_of_a_truncated_record_exit_1_and_change_nothing() {
    let env = Env::new();
    let cut = &K1_ROWS[1][..40];
    let body = format!("{}\n{cut}\n{}\n", K1_ROWS[0], K1_ROWS[1]);
    let stores = seed_ledger(&env, &body);
    let (mock, stop, server) = serve_k1_tcode(&env);

    assert_unreadable_ledger(&env, &mock, "line 2 is corrupt");
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    assert_eq!(names(&stores), ["handoffs.jsonl"]);
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13601 — a ledger the process may not read makes `--status` and
/// `--result` report it unusable and exit 1; they read no target, dispatch
/// nothing and change no ledger byte. Skipped where the process reads a
/// mode-000 file anyway (root).
/// Test: itself.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_of_an_unreadable_ledger_exit_1_and_change_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let body = format!("{}\n{}\n", K1_ROWS[0], K1_ROWS[1]);
    let stores = seed_ledger(&env, &body);
    let path = stores.join("handoffs.jsonl");
    let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m));
    mode(0o000).expect("chmod");
    if std::fs::read(&path).is_ok() {
        eprintln!("skipped: this process reads mode-000 files");
        return;
    }
    let (mock, stop, server) = serve_k1_tcode(&env);

    assert_unreadable_ledger(&env, &mock, "could not be used");
    mode(0o600).expect("chmod back");
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    assert_eq!(names(&stores), ["handoffs.jsonl"]);
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13601 — with no tcode socket at the real resolved path, `--status`
/// and `--result` for a dispatched tc key report the state unavailable and
/// exit 4; nothing is dispatched, no socket is created and no ledger byte
/// changes.
/// Test: itself.
#[test]
fn handoff_status_and_result_with_the_tcode_socket_missing_exit_4() {
    let env = Env::new();
    let body = format!("{}\n{}\n", K1_ROWS[0], K1_ROWS[1]);
    let stores = seed_ledger(&env, &body);
    let socket = env.tc_socket();
    assert!(!socket.exists(), "no tcode socket");

    let status = env.handoff(&["e2e", "--status", "k1"]);
    let stderr = String::from_utf8_lossy(&status.stderr);
    assert_eq!(status.status.code(), Some(4), "stderr: {stderr}");
    assert!(stderr.contains("state unavailable"), "{stderr}");
    let shown: Value = serde_json::from_slice(&status.stdout).expect("one JSON report");
    assert_eq!(shown["ledger"], "dispatched", "{shown}");
    assert!(shown["state_unavailable"].is_string(), "{shown}");
    assert!(shown.get("state").is_none(), "no state claimed: {shown}");

    let result = env.handoff(&["e2e", "--result", "k1"]);
    let text = String::from_utf8_lossy(&result.stdout);
    assert_eq!(result.status.code(), Some(4), "{result:?}");
    assert!(text.starts_with("state unavailable: "), "{text}");

    assert!(!socket.exists(), "no socket was created");
    assert!(!env.tm_log().exists(), "tm never ran");
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    assert_eq!(names(&stores), ["handoffs.jsonl"]);
}

/// A mock tcode on the env's socket that knows no session, so every
/// `session.status` answers `-32007`, as after a restart; returns the mock
/// and its stop handle.
fn serve_empty_tcode(
    env: &Env,
) -> (
    CancelTcode,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let mock = CancelTcode::default();
    let listener = trusty_common::uds::bind_hardened(&env.tc_socket()).expect("bind mock tcode");
    let router = Arc::new(RpcRouter::new().fallback(mock.clone()));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    (mock, stop, server)
}

/// #13604: tc keys with no handle (`k1` failed, `k2` outcome unknown, both
/// with a managed session id) and a cancelled key with a handle (`k3`).
const NO_HANDLE_ROWS: [&str; 7] = [
    r#"{"kind":"intent","v":1,"key":"k1","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it","managed_session_id":"6f1c2a00-0000-4000-8000-000000000001"}"#,
    r#"{"kind":"done","v":1,"key":"k1","at":"2026-12-01T00:00:01Z","result":{"outcome":"failed","error":"tcode was down"}}"#,
    r#"{"kind":"intent","v":1,"key":"k2","at":"2026-12-01T00:00:02Z","target":"tc","task":"build it","managed_session_id":"6f1c2a00-0000-4000-8000-000000000002"}"#,
    r#"{"kind":"done","v":1,"key":"k2","at":"2026-12-01T00:00:03Z","result":{"outcome":"outcome_unknown","error":"connection reset"}}"#,
    r#"{"kind":"intent","v":1,"key":"k3","at":"2026-12-01T00:00:04Z","target":"tc","task":"build it"}"#,
    r#"{"kind":"done","v":1,"key":"k3","at":"2026-12-01T00:00:05Z","result":{"outcome":"dispatched","handle":"tc-sess-9"}}"#,
    r#"{"kind":"cancelled","v":1,"key":"k3","at":"2026-12-01T00:00:06Z"}"#,
];

/// Why: #13604 — the ledger states how a failed or cancelled key ended, so a
/// tcode that is down, or answers `-32007`, leaves nothing unknown: `--status`
/// exits 0 and `--result` 3, and neither prints `state_unavailable`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_of_a_failed_or_cancelled_key_exits_0_when_tcode_cannot_be_read() {
    let env = Env::new();
    let body = format!("{}\n", NO_HANDLE_ROWS.join("\n"));
    seed_ledger(&env, &body);
    let check = |when: &str| {
        for (key, ledger) in [("k1", "failed"), ("k3", "cancelled")] {
            let status = env.handoff(&["e2e", "--status", key]);
            assert_eq!(status.status.code(), Some(0), "{when} {key}: {status:?}");
            let shown: Value = serde_json::from_slice(&status.stdout).expect("one JSON report");
            assert_eq!(shown["ledger"], ledger, "{when}: {shown}");
            assert!(shown.get("state_unavailable").is_none(), "{when}: {shown}");
            assert!(shown.get("state").is_none(), "no state claimed: {shown}");

            let result = env.handoff(&["e2e", "--result", key]);
            assert_eq!(result.status.code(), Some(3), "{when} {key}: {result:?}");
            assert_eq!(
                String::from_utf8_lossy(&result.stdout),
                format!("no result\nstate: {ledger}\n"),
                "{when}"
            );
        }
    };

    assert!(!env.tc_socket().exists(), "no tcode socket");
    check("tcode down");
    let (mock, stop, server) = serve_empty_tcode(&env);
    tokio::task::block_in_place(|| check("tcode answers -32007"));
    // Each `--status` and `--result` read tcode once; nothing else was sent.
    assert_eq!(mock.count("session.status"), 4);
    assert_eq!(mock.methods.lock().expect("methods").len(), 4);
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13604 criterion 3 — a key whose outcome is unknown has no handle,
/// and only tcode can say how it stands. With tcode down, or answering
/// `-32007`, `--status` and `--result` report the state unavailable and exit
/// 4, never 0 or 3.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_of_an_unknown_outcome_tcode_cannot_confirm_exit_4() {
    let env = Env::new();
    let body = format!("{}\n", NO_HANDLE_ROWS.join("\n"));
    seed_ledger(&env, &body);
    let check = |when: &str| {
        let status = env.handoff(&["e2e", "--status", "k2"]);
        assert_eq!(status.status.code(), Some(4), "{when}: {status:?}");
        let shown: Value = serde_json::from_slice(&status.stdout).expect("one JSON report");
        assert_eq!(shown["ledger"], "outcome_unknown", "{when}: {shown}");
        assert!(shown["state_unavailable"].is_string(), "{when}: {shown}");
        assert!(shown.get("handle").is_none(), "{when}: {shown}");
        assert!(shown.get("state").is_none(), "no state claimed: {shown}");

        let result = env.handoff(&["e2e", "--result", "k2"]);
        assert_eq!(result.status.code(), Some(4), "{when}: {result:?}");
        let text = String::from_utf8_lossy(&result.stdout);
        assert!(text.starts_with("state unavailable: "), "{when}: {text}");
    };

    assert!(!env.tc_socket().exists(), "no tcode socket");
    check("tcode down");
    let (mock, stop, server) = serve_empty_tcode(&env);
    tokio::task::block_in_place(|| check("tcode answers -32007"));
    assert_eq!(mock.count("session.status"), 2);
    assert_eq!(mock.methods.lock().expect("methods").len(), 2);
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    let _ = stop.send(());
    server.await.expect("server");
}

/// Why: #13604 — a key whose outcome is unknown and that stores no session id
/// (a tc row older than #13648, every tm and Architect key) has no target to
/// read. `--status` exits 0 and `--result` 3, and both say in words that the
/// outcome is unknown and no session is linked, never `state_unavailable`.
/// Test: itself.
#[test]
fn handoff_status_and_result_of_an_unknown_outcome_with_no_session_say_so() {
    const NOTE: &str =
        "the outcome is unknown and no session is linked to this key, so no target was read";
    let env = Env::new();
    let targets = ["tc", "tm", "architect"];
    let body: String = targets
        .iter()
        .map(|target| {
            let intent = json!({"kind": "intent", "v": 1, "key": target,
                "at": "2026-12-01T00:00:00Z", "target": target, "task": "build it"});
            let done = json!({"kind": "done", "v": 1, "key": target,
                "at": "2026-12-01T00:00:01Z",
                "result": {"outcome": "outcome_unknown", "error": "connection reset"}});
            format!("{intent}\n{done}\n")
        })
        .collect();
    seed_ledger(&env, &body);

    for target in targets {
        let status = env.handoff(&["e2e", "--status", target]);
        assert_eq!(status.status.code(), Some(0), "{target}: {status:?}");
        let shown: Value = serde_json::from_slice(&status.stdout).expect("one JSON report");
        assert_eq!(
            shown,
            json!({"key": target, "target": target, "ledger": "outcome_unknown", "note": NOTE})
        );

        let result = env.handoff(&["e2e", "--result", target]);
        assert_eq!(result.status.code(), Some(3), "{target}: {result:?}");
        assert_eq!(
            String::from_utf8_lossy(&result.stdout),
            format!("no result\nstate: outcome_unknown\nnote: {NOTE}\n"),
            "{target}"
        );
    }
    assert!(!env.tm_log().exists(), "tm never ran");
    assert!(!env.tc_socket().exists(), "no socket was created");
    assert_eq!(env.ledger(), body, "no ledger byte changed");
}

/// Why: #13604 — a dispatched key whose handle tcode answers `-32007` for,
/// after a restart, has a target that could not be read, so `--status` and `--result` both exit 4.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_status_and_result_of_a_handle_tcode_does_not_know_exit_4() {
    let env = Env::new();
    let body = format!("{}\n{}\n", K1_ROWS[0], K1_ROWS[1]);
    seed_ledger(&env, &body);
    let (mock, stop, server) = serve_empty_tcode(&env);
    let run = |args: &[&str]| tokio::task::block_in_place(|| env.handoff(args));

    let status = run(&["e2e", "--status", "k1"]);
    let stderr = String::from_utf8_lossy(&status.stderr);
    assert_eq!(status.status.code(), Some(4), "stderr: {stderr}");
    assert!(stderr.contains("state unavailable"), "{stderr}");
    let shown: Value = serde_json::from_slice(&status.stdout).expect("one JSON report");
    assert_eq!(shown["handle"], "tc-sess-7", "{shown}");
    assert!(shown["state_unavailable"].is_string(), "{shown}");

    let result = run(&["e2e", "--result", "k1"]);
    let text = String::from_utf8_lossy(&result.stdout);
    assert_eq!(result.status.code(), Some(4), "{result:?}");
    assert!(text.starts_with("state unavailable: "), "{text}");
    assert_eq!(mock.count("session.status"), 2);
    assert_eq!(env.ledger(), body, "no ledger byte changed");
    let _ = stop.send(());
    server.await.expect("server");
}
