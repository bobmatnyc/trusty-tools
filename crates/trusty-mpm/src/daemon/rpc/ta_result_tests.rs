//! Tests for `mpm.channels.result.send` on the daemon (#13316 S1).
//!
//! Why: the method must exist on the socket router only, and a caller the
//! kernel does not name as the pinned `ta` must be refused with the closed
//! error name, one audit line and nothing sent.
//! What: the real method over a hermetic daemon state; the real HTTP router
//! for the absent route.
//! Test: this is the test module.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use trusty_common::uds::server::{RpcResponse, RpcRouter};

use super::{METHODS, register, result_send_op, to_rpc};
use crate::channels::audit_log::audit_path;
use crate::channels::result_ledger::results_path;
use crate::channels::result_send::{RESULT_SEND_METHOD, ResultError};
use crate::daemon::error::{CODE_FORBIDDEN, CODE_UPSTREAM_FAILED};
use crate::daemon::services::delegation_repair_caller::RepairPeer;
use crate::daemon::services::ta_caller_proof::TaPeer;
use crate::daemon::state::DaemonState;

async fn daemon() -> (Arc<DaemonState>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonical");
    let state = Arc::new(DaemonState::with_root_isolated_managed(root).await);
    (state, tmp)
}

fn params() -> Value {
    json!({ "key": "inst/task-1", "label": "Nightly plan", "body": "done" })
}

/// The method is on this family's socket router, under its documented name.
#[tokio::test]
async fn the_result_method_is_served_on_the_socket_router() {
    let (state, _tmp) = daemon().await;
    let router = register(RpcRouter::new(), &state);
    let names: Vec<&str> = router.method_names().collect();
    assert_eq!(names, METHODS);
    assert_eq!(METHODS, [RESULT_SEND_METHOD]);
}

/// 🔴 #13316 ruling: socket only; no HTTP path answers the method.
#[tokio::test(flavor = "multi_thread")]
async fn the_result_method_has_no_http_route() {
    let (state, _tmp) = daemon().await;
    for uri in [
        "/api/v1/channels/result-send",
        "/api/v1/channels/result",
        "/api/v1/channels/results",
        "/api/v1/channels/result/send",
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(params().to_string()))
            .expect("request");
        let router = crate::daemon::api::router(Arc::clone(&state)).layer(MockConnectInfo(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ));
        let response = router.oneshot(request).await.expect("the router answers");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

/// 🔴 A dispatch with no kernel peer (as over HTTP `/rpc`) and an HTTP
/// peer are `caller_unproven`: -32003, named in `data`, one audit line,
/// no ledger.
#[tokio::test(flavor = "multi_thread")]
async fn an_http_or_pidless_peer_is_caller_unproven_over_the_method() {
    let (state, _tmp) = daemon().await;
    let home = state.user_home().expect("pinned home");
    let router = register(RpcRouter::new(), &state);
    let frame =
        json!({"jsonrpc": "2.0", "id": 1, "method": RESULT_SEND_METHOD, "params": params()});
    let response: RpcResponse = router.dispatch(frame.to_string().as_bytes()).await;
    let error = response.error.expect("refused");
    assert_eq!(error.code, CODE_FORBIDDEN, "{}", error.message);
    let data = error.data.expect("data");
    assert_eq!(data["error"], "caller_unproven");
    assert_eq!(data["retryable"], false);

    let http = result_send_op(&state, TaPeer::Http, params()).await;
    assert_eq!(http.expect_err("refused").code(), "caller_unproven");
    let pidless = TaPeer::Socket(RepairPeer::Unproven("no peer pid".into()));
    let got = result_send_op(&state, pidless, params()).await;
    assert_eq!(got.expect_err("refused").code(), "caller_unproven");

    let audit = std::fs::read_to_string(audit_path(&home)).expect("audit lines");
    assert_eq!(audit.lines().count(), 3, "one per refusal: {audit}");
    assert!(
        audit
            .lines()
            .all(|l| l.contains("caller_unproven") && l.contains("result")),
        "{audit}"
    );
    assert!(!results_path(&home).exists(), "the ledger is never opened");
}

/// The JSON-RPC error carries the status's code and the closed name.
#[test]
fn a_refusal_carries_its_name_in_data() {
    let e = to_rpc(ResultError::SendOutcomeUnknown("timeout".into()));
    assert_eq!(e.code, CODE_UPSTREAM_FAILED);
    let data = e.data.expect("data");
    assert_eq!(data["error"], "send_outcome_unknown");
    assert_eq!(data["retryable"], true);
    let e = to_rpc(ResultError::KeyConflict("k".into()));
    assert_eq!(e.code, crate::daemon::error::CODE_CONFLICT);
}
