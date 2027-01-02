//! The real `serve` asks its daemon to warm the pinned index (#14194).
//!
//! Why: the unit tests cover the request; only the running binary shows that
//! `serve` sends it.
//! What: a stand-in daemon on a scratch socket records every call while the
//! real binary serves MCP on piped stdio. It never answers the warm request,
//! so the MCP answer also proves that `serve` does not wait for it.
//! Test: `cargo test -p trusty-search --test integration serve_session_warm_14194::`.

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};
use trusty_common::uds::server::{serve_until, RpcError, RpcFallback, RpcRouter, RpcServeOptions};

use crate::test_daemon;

const BOUND: Duration = Duration::from_secs(30);

struct Recorder(std::sync::Mutex<mpsc::Sender<(String, Value)>>);

#[async_trait::async_trait]
impl RpcFallback for Recorder {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let _ = self.0.lock().unwrap().send((method.to_string(), params));
        if method == "search.warm.start" {
            std::future::pending::<()>().await;
        }
        Ok(json!({ "status": "ok" }))
    }
}

/// Why: deleting the one call in `serve` must turn a test red.
/// What: `serve --index mine` answers `initialize` while the warm request is
/// unanswered, and that request carries exactly the pinned id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_sends_one_warm_request_for_its_pin_and_does_not_wait() {
    let dir = tempfile::tempdir().expect("scratch dir");
    let socket = dir.path().join("ts.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let (tx, calls) = mpsc::channel();
    let router =
        std::sync::Arc::new(RpcRouter::new().fallback(Recorder(std::sync::Mutex::new(tx))));
    tokio::spawn(async move {
        serve_until(
            &listener,
            router,
            RpcServeOptions::default(),
            std::future::pending::<()>(),
        )
        .await;
    });

    let mut child = test_daemon::command()
        .args(["serve", "--index", "mine"])
        .current_dir(dir.path())
        .env("TRUSTY_SEARCH_SOCKET", &socket)
        .env("TRUSTY_DATA_DIR", dir.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir.path())
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": { "name": "t", "version": "0" } },
    });
    writeln!(stdin, "{initialize}").expect("write");
    let (line_tx, line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut first = String::new();
        let _ = BufReader::new(stdout).read_line(&mut first);
        let _ = line_tx.send(first);
    });
    let outcome = tokio::task::spawn_blocking(move || {
        let answer = line.recv_timeout(BOUND);
        let mut warms = Vec::new();
        // The request may follow the answer: `serve` does not order the two.
        while warms.is_empty() {
            match calls.recv_timeout(BOUND) {
                Ok((method, params)) if method == "search.warm.start" => warms.push(params),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(500));
        warms.extend(
            calls
                .try_iter()
                .filter(|(m, _)| m == "search.warm.start")
                .map(|(_, p)| p),
        );
        (answer, warms)
    })
    .await;
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let (answer, warms) = outcome.expect("collector");
    let answer = answer.expect("serve answers initialize");
    assert!(answer.contains("\"id\":1"), "{answer}");
    assert_eq!(warms, vec![json!({ "index_ids": ["mine"] })]);
}
