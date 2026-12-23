//! #14103: `tm secrets set` against a mirrored daemon, over a canned-JSON
//! fake socket.
//!
//! Why: tm builds trusty-secrets without `cli-backends`, and the public test
//! server reads `mirror_onepassword` from the account's own machine file, so
//! no in-process server here can answer a mirrored `set`. The fake answers
//! each method with a fixed JSON-RPC frame. It covers the CLI, its rendering
//! and its exit codes, not the daemon method; trusty-secrets'
//! `dual_write_tests.rs` covers that.
//! What: [`fake`] binds a hardened socket in a `TempDir` and answers each
//! request by method name; `secrets.scopes` always answers with the
//! fixture's project and owner vaults. Every request is recorded with its
//! `value` removed. No test touches the Keychain, `op` or a real secret.
//! Test: itself.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use trusty_secrets::api::methods::method;

use super::*;

/// One method's canned answer: `{"result": ..}` or `{"error": ..}`.
type Answers = Vec<(&'static str, Value)>;

/// A socket that answers each method with a fixed frame.
struct FakeSocket {
    tmp: TempDir,
    client: OnDemandSecrets,
    /// Every request received, `params.value` removed.
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeSocket {
    /// The method names received, in order.
    fn methods(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .map(|r| r["method"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// Run `tm secrets <args>` with `clipboard` against this socket.
    async fn run(&self, clipboard: &'static str, args: &[&str]) -> Outcome {
        run_in(&self.client, self.tmp.path(), clipboard, "", args).await
    }
}

/// A successful answer.
fn ok(result: Value) -> Value {
    json!({ "result": result })
}

/// Serve `answers` on a fresh socket.
async fn fake(mut answers: Answers) -> FakeSocket {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("run");
    trusty_common::uds::prepare_socket_dir(&dir).expect("socket dir");
    let socket = dir.join("s.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    answers.push((
        method::SCOPES,
        ok(json!({ "scopes": [
            { "kind": "project", "vault": PROJECT_VAULT },
            { "kind": "owner", "vault": OWNER_VAULT },
        ]})),
    ));
    let answers = Arc::new(answers);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (seen, answers) = (Arc::clone(&seen), Arc::clone(&answers));
            tokio::spawn(async move { answer(stream, &seen, &answers).await });
        }
    });
    let client = client_at(tmp.path(), &socket);
    FakeSocket {
        tmp,
        client,
        requests,
    }
}

/// Answer one connection; a probe that sends nothing gets nothing.
async fn answer(stream: tokio::net::UnixStream, seen: &Mutex<Vec<Value>>, answers: &Answers) {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    if BufReader::new(read).read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let mut request: Value = serde_json::from_str(&line).expect("a JSON-RPC frame");
    if let Some(params) = request["params"].as_object_mut() {
        params.remove("value");
    }
    let name = request["method"].as_str().unwrap_or_default().to_owned();
    let mut frame = answers
        .iter()
        .find(|(m, _)| *m == name)
        .map(|(_, body)| body.clone())
        .unwrap_or_else(|| json!({ "error": { "code": -32601, "message": "no such method" } }));
    frame["jsonrpc"] = json!("2.0");
    frame["id"] = request["id"].clone();
    seen.lock().expect("requests").push(request);
    let _ = write.write_all(format!("{frame}\n").as_bytes()).await;
}

/// The daemon's `set` answer when 1Password does not open
/// (trusty-secrets `dual_write::set`, `Mirror::Unavailable`).
fn stopped_unavailable() -> Value {
    ok(json!({
        "outcome": "stopped",
        "masked": "",
        "backends": [
            { "backend": "keychain", "outcome": "skipped" },
            { "backend": "onepassword", "outcome": "failed", "reason": "unavailable" },
        ],
    }))
}

/// Why: #14103 — a stopped mirrored `set` printed `(stored) secret set K:`
/// and exited 0, though nothing was written. Red before the fix.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_stopped_prints_stopped_not_stored() {
    let fx = fake(vec![(method::SET, stopped_unavailable())]).await;
    let outcome = fx.run(VALUE, &["set", "K"]).await;
    assert!(!outcome.out.contains("(stored)"), "{}", outcome.out);
    let err = outcome
        .err
        .as_deref()
        .expect("a stopped set must not succeed");
    assert!(
        err.contains("(stopped) secret set K: nothing written"),
        "{err}"
    );
    assert_eq!(fx.methods(), [method::SCOPES, method::SET]);
}
