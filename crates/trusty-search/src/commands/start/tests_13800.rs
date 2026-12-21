//! #13800: an embedder init that outlasts the startup deadline still installs.
//!
//! Why: a first python start bootstraps its venv inside the init task; the
//! deadline used to drop the task's handle, so the late result was lost and
//! the daemon stayed `embedder=error` until a restart.
//! What: a fake init gated on a oneshot channel, driven by the real
//! `await_embedder_init` under tokio's paused clock, so the 60 s deadline
//! passes with no wall-clock sleep. The test releases the gate after the
//! deadline and checks the outcome.
//! Test: the tests below.

use std::time::Duration;

use tokio::sync::oneshot;

use super::init_wait::await_embedder_init;
use crate::core::registry::IndexRegistry;
use crate::service::SearchAppState;

const DEADLINE: Duration = Duration::from_secs(60);

/// Starts `await_embedder_init` over a gated fake init and lets the virtual
/// clock run past the deadline. Returns the gate and the waiter.
async fn start_past_deadline(
    state: &SearchAppState,
) -> (
    oneshot::Sender<Result<u32, String>>,
    tokio::task::JoinHandle<Option<u32>>,
) {
    let (gate, released) = oneshot::channel::<Result<u32, String>>();
    let init = tokio::spawn(async move {
        released
            .await
            .unwrap_or_else(|_| Err("gate dropped".to_string()))
    });
    let waiter = tokio::spawn(await_embedder_init(state.clone(), DEADLINE, init));
    // Paused clock: this sleep advances virtual time only.
    tokio::time::sleep(DEADLINE + Duration::from_secs(5)).await;
    let err = state.current_embedder_error().unwrap_or_default();
    assert!(
        err.contains("timed out after 60s"),
        "the deadline must be recorded while init runs, got {err:?}"
    );
    assert!(
        !state.is_embedder_ready(),
        "never ready before init finishes"
    );
    (gate, waiter)
}

#[tokio::test(start_paused = true)]
async fn late_init_success_after_the_deadline_is_returned() {
    let state = SearchAppState::new(IndexRegistry::new());
    let (gate, waiter) = start_past_deadline(&state).await;
    assert!(
        !waiter.is_finished(),
        "the waiter must keep waiting past the deadline"
    );

    gate.send(Ok(7)).expect("waiter still holds the receiver");
    let outcome = waiter.await.expect("waiter task");
    assert_eq!(
        outcome,
        Some(7),
        "a bootstrap that finishes after the deadline must still be installed"
    );
}

#[tokio::test(start_paused = true)]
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
        "the init's own failure replaces the deadline message, got {err:?}"
    );
    assert!(!state.is_embedder_ready());
}
