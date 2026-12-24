//! #13800: an embedder init that outlasts the startup deadline still installs,
//! and reads as `initializing` (not `error`) while it runs.
//!
//! Why: a first python start bootstraps its venv inside the init task; the
//! deadline used to drop the task's handle, so the late result was lost and
//! the daemon stayed `embedder=error` until a restart. AC2 of the issue also
//! asks that the wait read as pending, and only a real failure as an error.
//! What: a fake init gated on a oneshot channel, driven by the real
//! `await_embedder_init` under tokio's paused clock, so the 60 s deadline
//! passes with no wall-clock sleep. `/health` is read through
//! `health_report` and `POST /indexes` through `create_index_report`, the
//! transport-free cores both transports call.
//! Test: the tests below.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::oneshot;

use super::embedder_init_wait::await_embedder_init;
use crate::core::registry::IndexRegistry;
use crate::service::server::{create_index_report, health_report, CreateIndexRequest};
use crate::service::SearchAppState;

const DEADLINE: Duration = Duration::from_secs(60);

type Gate = oneshot::Sender<Result<u32, String>>;

/// Starts `await_embedder_init` over a gated fake init and lets the virtual
/// clock run past the deadline. Returns the gate and the waiter.
async fn start_past_deadline(
    state: &SearchAppState,
) -> (Gate, tokio::task::JoinHandle<Option<u32>>) {
    let (gate, released) = oneshot::channel::<Result<u32, String>>();
    let init = tokio::spawn(async move {
        released
            .await
            .unwrap_or_else(|_| Err("gate dropped".to_string()))
    });
    let waiter = tokio::spawn(await_embedder_init(state.clone(), DEADLINE, init));
    // Paused clock: this sleep advances virtual time only.
    tokio::time::sleep(DEADLINE + Duration::from_secs(5)).await;
    assert!(
        !waiter.is_finished(),
        "the waiter must keep waiting past the deadline"
    );
    assert!(
        !state.is_embedder_ready(),
        "never ready before init finishes"
    );
    (gate, waiter)
}

/// The `embedder` field of `/health`.
async fn health_embedder(state: &SearchAppState) -> String {
    let report = health_report(Arc::new(state.clone())).await;
    report
        .get("embedder")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `POST /indexes`' refusal `(status, error text)` for an allowlisted root.
async fn create_refusal(state: &SearchAppState) -> (u16, String) {
    let dir = tempfile::Builder::new()
        .prefix("ts-13800-")
        .tempdir_in(crate::allowlist::test_fixtures::base_dir())
        .expect("tempdir under the test roots base");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    crate::allowlist::test_fixtures::approve(&root);
    let req: CreateIndexRequest =
        serde_json::from_value(serde_json::json!({ "id": "demo-13800", "root_path": root }))
            .expect("request");
    let (status, body) = create_index_report(&Arc::new(state.clone()), req)
        .await
        .expect_err("no embedder is installed, so the create is refused");
    let text = body
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (status.as_u16(), text)
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn late_init_success_after_the_deadline_is_returned() {
    let state = SearchAppState::new(IndexRegistry::new());
    let (gate, waiter) = start_past_deadline(&state).await;

    gate.send(Ok(7)).expect("waiter still holds the receiver");
    let outcome = waiter.await.expect("waiter task");
    assert_eq!(
        outcome,
        Some(7),
        "a bootstrap that finishes after the deadline must still be installed"
    );
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn late_init_failure_after_the_deadline_stays_an_error() {
    let state = SearchAppState::new(IndexRegistry::new());
    let (gate, waiter) = start_past_deadline(&state).await;

    gate.send(Err("venv bootstrap failed".to_string()))
        .expect("waiter still holds the receiver");
    let outcome = waiter.await.expect("waiter task");
    assert_eq!(outcome, None, "a failed init is never installed");
    let err = state.current_embedder_error().unwrap_or_default();
    assert!(
        err.contains("venv bootstrap failed"),
        "the init's own failure is recorded, got {err:?}"
    );
    assert!(!state.is_embedder_ready());
    assert_eq!(health_embedder(&state).await, "error");
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn health_reads_initializing_past_the_deadline() {
    let state = SearchAppState::new(IndexRegistry::new());
    let (gate, waiter) = start_past_deadline(&state).await;

    assert_eq!(
        health_embedder(&state).await,
        "initializing",
        "a running init past the deadline is pending, not an error"
    );
    assert_eq!(state.current_embedder_error(), None);

    gate.send(Err("venv bootstrap failed".to_string()))
        .expect("waiter still holds the receiver");
    assert_eq!(waiter.await.expect("waiter task"), None);
    assert_eq!(
        health_embedder(&state).await,
        "error",
        "only the init's own failure reads as an error"
    );
}

#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn create_index_answers_initializing_past_the_deadline() {
    let state = SearchAppState::new(IndexRegistry::new());
    let (gate, waiter) = start_past_deadline(&state).await;

    let (status, text) = create_refusal(&state).await;
    assert_eq!(status, 503);
    assert!(
        text.contains("embedder initializing"),
        "the wait is a retryable initializing answer, got {text:?}"
    );

    gate.send(Err("venv bootstrap failed".to_string()))
        .expect("waiter still holds the receiver");
    assert_eq!(waiter.await.expect("waiter task"), None);
    let (status, text) = create_refusal(&state).await;
    assert_eq!(status, 503);
    assert!(
        text.contains("embedder init failed") && text.contains("venv bootstrap failed"),
        "a real failure keeps the failure answer, got {text:?}"
    );
}
