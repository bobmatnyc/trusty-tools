//! #13392 — a query queued on the loading gate behind a deadline-less holder
//! answers `index_loading` before its query deadline, never `query_timeout`.
//!
//! Why: #13387 capped the restore wait by the query deadline, but the loading
//! gate was acquired before that timeout, so a query queued behind a write
//! holding the gate waited unbounded and the deadline fired first.
//! What: a write (no query deadline) holds the gate on a restore held open by
//! a channel; a query under a 2 s deadline arrives behind it.
//! Test: this file.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;

use super::index_resolve::{resolve_or_load_index, TEST_DETACHED_RESTORE_STARTS};
use super::state::SearchAppState;
use super::tests_13387::{search_under_deadline, HoldGuard, QUERY_DEADLINE};
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::query_timeout::QueryTimeoutConfig;

/// A query behind a write that holds the loading gate answers
/// `503 index_loading` before its deadline; the write still completes.
///
/// Why (#13392): pre-fix `get_or_load_index` awaited `gate.lock()` outside its
/// `tokio::time::timeout`, so the query waited on the write's 30 s cold-reload
/// wait and the 2 s query deadline ended it `408 query_timeout`.
/// What: spawns a write-path resolve, waits until its restore is held (so it
/// owns the gate), runs one search under a 2 s deadline, asserts
/// `index_loading` before the deadline and no second restore, then releases
/// the restore and asserts the write resolves and the index is registered.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn query_behind_a_gate_holding_write_answers_loading_not_timeout_13392() {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13392-gate-");
    let name = "gate-held-13392";
    let id = IndexId::new(name.to_string());
    let mut entry = PersistedIndex::new(name.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry]);
    let cfg = QueryTimeoutConfig::from_duration(QUERY_DEADLINE);

    let mut hold = HoldGuard::arm(name);
    // A write runs outside any query scope: no deadline, the full
    // cold-reload wait, and it holds the loading gate for all of it.
    let write = tokio::spawn({
        let state = Arc::clone(&state);
        let id = id.clone();
        async move { resolve_or_load_index(&state, &id).await }
    });
    let started_by = tokio::time::Instant::now() + Duration::from_secs(10);
    while TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < started_by,
            "the write's restore never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let started = Instant::now();
    let (status, body) = search_under_deadline(&state, name, &cfg).await;
    let elapsed = started.elapsed();
    assert_eq!(
        body["error"], "index_loading",
        "a query queued behind a gate-holding write must answer index_loading, \
         not {status} after {elapsed:?}: {body}"
    );
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert!(
        elapsed < QUERY_DEADLINE,
        "index_loading must arrive before the query deadline: {elapsed:?}"
    );
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        1,
        "the queued query must not start a restore of its own"
    );

    hold.release();
    let write = tokio::time::timeout(Duration::from_secs(30), write)
        .await
        .expect("the write must finish once its restore is released")
        .expect("write task");
    assert!(
        write.is_ok(),
        "the deadline-less write keeps its behaviour and resolves: {:?}",
        write.err().map(|e| e.1 .0)
    );
    assert!(
        state.registry.get(&id).is_some(),
        "the write's restore registered"
    );
    assert!(!state.cold_store.is_failed(&id));
    drop(hold);
}
