//! #13387 — the first query on a cold index whose restore outlasts the query
//! deadline answers `index_loading`, never `query_timeout`.
//!
//! Why: the lazy-load wait was bounded by the cold-reload timeout and the
//! restore bound, not by the query deadline. With a restore bound above the
//! deadline, the deadline fired first and the query ended `query_timeout` at
//! stage=resolve.
//! What: holds the detached restore open on a channel the test releases, runs
//! `search_report` under a short query deadline with a 60 s restore bound,
//! then releases the restore and queries again.
//! Test: this file.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;

use super::index_resolve::{TEST_DETACHED_RESTORE_HOLD, TEST_DETACHED_RESTORE_STARTS};
use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::query_timeout::{with_query_deadline, QueryTimeoutConfig};

const RESTORE_BOUND_ENV: &str = "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS";

/// The query deadline under test; the restore bound is set far above it.
pub(super) const QUERY_DEADLINE: Duration = Duration::from_secs(2);

/// Sets a 60 s restore bound and arms the restore hold; undoes both on drop,
/// even on panic, so a failing run leaves no blocked thread or stale env.
/// #13392: shared with `tests_13392`.
pub(super) struct HoldGuard {
    prior_bound: Option<String>,
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl HoldGuard {
    pub(super) fn arm(id: &str) -> Self {
        let prior_bound = std::env::var(RESTORE_BOUND_ENV).ok();
        // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var(RESTORE_BOUND_ENV, "60") };
        let (release, held) = std::sync::mpsc::channel();
        *TEST_DETACHED_RESTORE_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), held));
        TEST_DETACHED_RESTORE_STARTS.store(0, Ordering::SeqCst);
        Self {
            prior_bound,
            release: Some(release),
        }
    }

    /// Lets the held restore run to completion.
    pub(super) fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        self.release();
        *TEST_DETACHED_RESTORE_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        // SAFETY: as in `arm`.
        match self.prior_bound.take() {
            Some(v) => unsafe { std::env::set_var(RESTORE_BOUND_ENV, v) },
            None => unsafe { std::env::remove_var(RESTORE_BOUND_ENV) },
        }
    }
}

fn query(text: &str) -> crate::core::indexer::SearchQuery {
    serde_json::from_value(serde_json::json!({ "text": text })).expect("SearchQuery")
}

/// One search under `cfg`'s deadline, flattened to `(status, body)`.
pub(super) async fn search_under_deadline(
    state: &Arc<SearchAppState>,
    id: &str,
    cfg: &QueryTimeoutConfig,
) -> (StatusCode, serde_json::Value) {
    let search = super::search::search_report(state, id, query("held restore"));
    match with_query_deadline(cfg, search).await {
        Ok(Ok(body)) => (StatusCode::OK, body),
        Ok(Err(refusal)) | Err(refusal) => refusal,
    }
}

/// The first query on a cold index whose restore is held past the query
/// deadline answers `503 index_loading`; once released, the restore registers
/// the index and a later query is served.
///
/// Why (#13387): pre-fix the lazy-load wait was 30 s against a 60 s restore
/// bound, so the 2 s query deadline fired first and the first assertion reads
/// `query_timeout` (408) instead of `index_loading`.
/// What: a 60 s restore bound, a 2 s query deadline, the detached restore held
/// on a channel; asserts 503 `index_loading` with `retry_after_secs` before the
/// deadline, one restore started; releases; waits for registration; asserts the
/// next query is served and the id is not marked failed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn first_query_past_the_deadline_answers_loading_not_timeout_13387() {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13387-hold-");
    let name = "held-restore-13387";
    let id = IndexId::new(name.to_string());
    let mut entry = PersistedIndex::new(name.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry]);
    let cfg = QueryTimeoutConfig::from_duration(QUERY_DEADLINE);

    let mut hold = HoldGuard::arm(name);
    let started = Instant::now();
    let (status, body) = search_under_deadline(&state, name, &cfg).await;
    let elapsed = started.elapsed();
    assert_eq!(
        body["error"], "index_loading",
        "a restore past the query deadline must answer index_loading, not {status} \
         after {elapsed:?}: {body}"
    );
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert!(body["retry_after_secs"].is_u64(), "{body}");
    assert!(
        elapsed < QUERY_DEADLINE,
        "index_loading must arrive before the query deadline: {elapsed:?}"
    );
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        1,
        "the restore started and is held open"
    );
    assert!(
        state.registry.get(&id).is_none(),
        "the held restore has not registered"
    );

    hold.release();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while state.registry.get(&id).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the detached restore never registered the index"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(hold);

    let (status, body) = search_under_deadline(&state, name, &cfg).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a registered index is served: {body}"
    );
    assert!(body["results"].is_array(), "{body}");
    assert!(
        !state.cold_store.is_failed(&id),
        "a slow restore is not a failure"
    );
}
