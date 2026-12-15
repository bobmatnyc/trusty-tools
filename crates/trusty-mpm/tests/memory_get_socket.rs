//! `tm memory get <drawer-id>` against a stub daemon on a socket (#13438).
//!
//! Why: the verb's contract is its exit status. A found drawer prints its
//! content and fields and exits 0; an id absent from an opened palace exits
//! `EXIT_DRAWER_NOT_FOUND` (4); every failure to get an answer — an
//! unparsable id, a daemon error, a dead socket, an answer with no `found` —
//! exits non-zero and never 4.
//! What: drives the BINARY through `memory_verbs_socket`'s stub and runner,
//! plus a stub here that refuses every call with one error.
//! Test: this file IS the test module.

use std::path::Path;
use std::process::Output;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_common::uds::server::{RpcError, RpcFallback, RpcRouter, RpcServeOptions, serve_until};

use crate::memory_verbs_socket::{only_call, run_tm, serve};

/// A well-formed drawer id.
const DRAWER: &str = "3f2a6c1e-9b7d-4e21-8a5f-0c4d2e6b8a91";
/// The method `tm memory get` must call.
const METHOD: &str = "memory.drawer_get";
/// The not-found exit; mirrors `core::memory_get::EXIT_DRAWER_NOT_FOUND`.
const NOT_FOUND_EXIT: i32 = 4;

/// The stub's `found: true` answer, shaped like trusty-memory's.
fn found_body(palace: &str) -> Value {
    json!({
        "palace_id": palace,
        "drawer_id": DRAWER,
        "found": true,
        "drawer": {
            "drawer_id": DRAWER,
            "content": "the staging rollback runbook lives in ops/rollback.md",
            "importance": 0.5,
            "tags": ["runbook", "staging"],
            "created_at": "2026-12-12T17:35:12+00:00",
            "drawer_type": "Insight",
            "expires_at": null,
            "fact_key": null,
        }
    })
}

/// Assert `out` failed as an error: non-zero, and not the not-found code.
fn assert_error_exit(out: &Output, what: &str) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!out.status.success(), "{what} must not exit 0: {stderr}");
    assert_ne!(
        out.status.code(),
        Some(NOT_FOUND_EXIT),
        "{what} must be an error, never not-found: {stderr}"
    );
    stderr
}

/// Why (#13438 criterion 3): a stored drawer prints its content and fields,
/// read from the palace the session named, by the folded method.
/// Test: itself. Fails while `tm memory get` does not exist.
#[tokio::test(flavor = "multi_thread")]
async fn get_prints_the_drawer_content_and_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("memory.sock");
    let (_stop, calls) = serve(&socket, found_body("session-palace")).await;

    let out = run_tm(&socket, Some("session-palace"), &["get", DRAWER]).await;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (method, params) = only_call(&calls);
    assert_eq!(method, METHOD);
    assert_eq!(
        params,
        json!({ "palace_id": "session-palace", "drawer_id": DRAWER })
    );
    for expected in [
        DRAWER,
        "the staging rollback runbook lives in ops/rollback.md",
        "Insight",
        "runbook",
        "2026-12-12T17:35:12",
    ] {
        assert!(stdout.contains(expected), "missing {expected:?}: {stdout}");
    }

    let out = run_tm(&socket, Some("session-palace"), &["get", DRAWER, "--json"]).await;
    assert!(out.status.success());
    let envelope: Value = serde_json::from_slice(&out.stdout).expect("parseable JSON");
    assert_eq!(envelope["verb"], json!("get"));
    assert_eq!(envelope["palace"], json!("session-palace"));
    assert_eq!(envelope["result"]["found"], json!(true));
    assert_eq!(envelope["count"], Value::Null);
}

/// Why (#13438 criterion 4): after a forget the daemon answers `found: false`;
/// the verb exits with its own not-found code, prints no drawer, and under
/// `--json` still prints the envelope.
/// Test: itself. Fails while `tm memory get` does not exist.
#[tokio::test(flavor = "multi_thread")]
async fn get_of_a_missing_drawer_exits_with_the_not_found_code() {
    for json_flag in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("memory.sock");
        let body = json!({ "palace_id": "p", "drawer_id": DRAWER, "found": false, "drawer": null });
        let (_stop, calls) = serve(&socket, body).await;

        let mut args = vec!["get", DRAWER];
        if json_flag {
            args.push("--json");
        }
        let out = run_tm(&socket, Some("p"), &args).await;
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(NOT_FOUND_EXIT),
            "json={json_flag}: {stderr}"
        );
        assert!(
            stderr.contains(&format!("drawer {DRAWER} not found in palace p")),
            "json={json_flag}: {stderr}"
        );
        assert_eq!(only_call(&calls).0, METHOD);
        if json_flag {
            let envelope: Value = serde_json::from_slice(&out.stdout).expect("parseable JSON");
            assert_eq!(envelope["result"]["found"], json!(false));
        } else {
            assert!(
                out.stdout.is_empty(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
}

/// Why (#13438 criterion 5): an unparsable id fails before anything is sent,
/// as an error.
/// Test: itself. Fails while `tm memory get` does not exist only on the
/// "nothing sent" half; clap's usage error is not 4 either.
#[tokio::test(flavor = "multi_thread")]
async fn get_with_an_unparsable_id_is_an_error_and_sends_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("memory.sock");
    let (_stop, calls) = serve(&socket, found_body("p")).await;

    let out = run_tm(&socket, Some("p"), &["get", "not-a-uuid"]).await;
    let stderr = assert_error_exit(&out, "an unparsable id");
    assert!(stderr.contains("drawer id must be a UUID"), "{stderr}");
    assert!(
        calls.lock().expect("calls").is_empty(),
        "nothing may be sent"
    );
}

/// Why (#13438 criterion 5): a daemon that answers an error — here the
/// palace-open failure trusty-memory reports as `-32004` — is an error exit,
/// never the not-found code, though the wire code is named not-found.
/// Test: itself. Fails while `tm memory get` does not exist (on the message).
#[tokio::test(flavor = "multi_thread")]
async fn get_reports_a_daemon_error_as_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("memory.sock");
    let _stop = serve_refusing(&socket, -32004, "palace 'p' not found").await;

    let out = run_tm(&socket, Some("p"), &["get", DRAWER]).await;
    let stderr = assert_error_exit(&out, "a daemon error");
    assert!(
        stderr.contains(METHOD) && stderr.contains(&socket.display().to_string()),
        "the error must name the method and the socket: {stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Why (#13438 criterion 5): no daemon is an error naming the socket.
/// Test: itself. Fails while `tm memory get` does not exist (on the message).
#[tokio::test(flavor = "multi_thread")]
async fn get_with_a_dead_daemon_is_an_error_naming_the_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("absent.sock");

    let out = run_tm(&socket, Some("p"), &["get", DRAWER]).await;
    let stderr = assert_error_exit(&out, "a dead daemon");
    assert!(
        stderr.contains(&socket.display().to_string()) && stderr.contains(METHOD),
        "{stderr}"
    );
}

/// Why (#13438 criterion 5): an answer without a boolean `found` — a daemon
/// of another shape — cannot be read as a miss.
/// Test: itself. Fails while `tm memory get` does not exist (on the message).
#[tokio::test(flavor = "multi_thread")]
async fn get_with_an_unreadable_answer_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("memory.sock");
    let (_stop, _calls) = serve(&socket, json!({ "status": "not_found" })).await;

    let out = run_tm(&socket, Some("p"), &["get", DRAWER]).await;
    let stderr = assert_error_exit(&out, "an unreadable answer");
    assert!(stderr.contains("found"), "{stderr}");
}

/// A stub daemon refusing every verb call with one error.
struct Refusing {
    code: i64,
    message: &'static str,
}

#[async_trait]
impl RpcFallback for Refusing {
    async fn call(&self, method: &str, _params: Value) -> Result<Value, RpcError> {
        // #9538: the client asks for the protocol before its first call.
        if method == trusty_common::memory_rpc::METHOD_PROTOCOL {
            let max = *trusty_common::memory_rpc::SUPPORTED_MEMORY_PROTOCOLS.end();
            return Ok(json!({ "protocol_version": max }));
        }
        Err(RpcError::new(self.code, self.message.to_string()))
    }
}

/// Bind a [`Refusing`] stub at `socket`, serving until the guard is dropped.
async fn serve_refusing(
    socket: &Path,
    code: i64,
    message: &'static str,
) -> tokio::sync::oneshot::Sender<()> {
    let listener = trusty_common::uds::bind_hardened(socket).expect("bind the stub socket");
    let router = Arc::new(RpcRouter::new().fallback(Refusing { code, message }));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = rx.await;
        })
        .await;
    });
    tx
}
