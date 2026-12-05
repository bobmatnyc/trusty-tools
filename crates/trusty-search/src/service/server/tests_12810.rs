//! #12810 — a lazy load that outlasts the warm-boot deadline must not latch
//! `index_restore_failed`.
//!
//! Why: the lazy-load path runs its restore under the 10 s warm-boot deadline.
//! On expiry the restore keeps running detached and later registers the index,
//! but the timeout used to read as a permanent failure: the id was marked
//! failed, and the mark outlived the successful registration, so after the next
//! residency park every query answered `index_restore_failed` until a restart.
//! These tests drive the real mechanism — a colocated corpus on disk, the real
//! bounded restore, a real park — with a test hook that makes the detached
//! restore slower than a 1 s deadline.
//!
//! Test: this file.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use super::index_resolve::{
    resolve_or_load_index, TEST_DETACHED_RESTORE_DELAY, TEST_DETACHED_RESTORE_STARTS,
};
use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::cold_park_index;
use crate::service::persistence::PersistedIndex;

const TIMEOUT_ENV: &str = "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS";

/// Restores the deadline env var and disarms the hook, even on panic.
struct HookGuard;

impl HookGuard {
    fn arm(id: &str, delay: Duration) -> Self {
        // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var(TIMEOUT_ENV, "1") };
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), delay));
        TEST_DETACHED_RESTORE_STARTS.store(0, Ordering::SeqCst);
        Self
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        // SAFETY: as in `arm`.
        unsafe { std::env::remove_var(TIMEOUT_ENV) };
        *TEST_DETACHED_RESTORE_DELAY
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

async fn mock_state() -> (Arc<SearchAppState>, Arc<dyn Embedder>) {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(Arc::clone(&embedder)).await;
    (Arc::new(state), embedder)
}

fn colocated_entry(id: &str, root: std::path::PathBuf) -> PersistedIndex {
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    entry
}

/// The `error` field of a refusal, or `"ok"` for a resolved handle.
async fn verdict(state: &Arc<SearchAppState>, id: &IndexId) -> String {
    match resolve_or_load_index(state, id).await {
        Ok(_) => "ok".to_string(),
        Err((_status, body)) => {
            assert_eq!(
                body["retryable"], true,
                "a slow restore must stay retryable, never latch: {}",
                body.0
            );
            body["error"].as_str().unwrap_or("<none>").to_string()
        }
    }
}

/// Park `id` the way the residency sweep does.
async fn park(state: &Arc<SearchAppState>, entry: PersistedIndex) -> bool {
    let id = IndexId::new(entry.id.clone());
    cold_park_index(&id, &state.registry, &state.cold_store, entry, || false).await
}

/// A restore that outlasts the deadline answers `index_loading`, starts no
/// second restore while it runs, then serves — also after a later cold park.
///
/// Why (#12810): pre-fix the first call answers `index_restore_failed`
/// (`retryable: false`), so the first assertion fails against that commit.
/// What: arms a 3 s detached delay under a 1 s deadline; asserts the first two
/// calls are `index_loading` with one restore started; waits for the detached
/// restore to register; asserts `Ok`, no failed mark, the cold entry consumed,
/// and a park-then-query round trip still answers `Ok`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn restore_outlasting_the_deadline_answers_loading_then_serves() {
    let (state, _embedder) = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12810-slow-");
    let name = "slow-restore-12810";
    let id = IndexId::new(name.to_string());
    let entry = colocated_entry(name, root);
    state.cold_store.register_cold_entries(vec![entry.clone()]);

    let guard = HookGuard::arm(name, Duration::from_secs(3));
    assert_eq!(verdict(&state, &id).await, "index_loading");
    assert_eq!(
        verdict(&state, &id).await,
        "index_loading",
        "a query during the detached restore must wait for it, not fail"
    );
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        1,
        "a second query must not start a competing restore on the same corpus"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while state.registry.get(&id).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the detached restore never registered the index"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(guard);

    assert_eq!(verdict(&state, &id).await, "ok");
    assert!(
        !state.cold_store.is_failed(&id),
        "a timeout is not a failure"
    );
    assert!(
        !state.cold_store.contains(&id),
        "the detached registration consumes the cold entry, or the sweep can never park it"
    );

    assert!(park(&state, entry).await, "the residency park must succeed");
    assert_eq!(
        verdict(&state, &id).await,
        "ok",
        "a re-parked index reloads without a daemon restart"
    );
    assert!(!state.cold_store.is_failed(&id));
}

/// A registration clears a failed mark left on the same id.
///
/// Why (#12810): pre-fix only `purge` removed a failed mark, so an index that
/// came up after being marked failed answered `index_restore_failed` again as
/// soon as the residency sweep parked it. The `is_failed` assertion fails
/// against the pre-fix commit.
/// What: parks an entry, marks it failed, restores it on demand, then asserts
/// the mark is gone and a park-then-query round trip answers `Ok`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn on_demand_registration_clears_a_stale_failed_mark() {
    let (state, embedder) = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12810-clear-");
    let name = "stale-failed-12810";
    let id = IndexId::new(name.to_string());
    let entry = colocated_entry(name, root);
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    state.cold_store.mark_failed(&id);

    crate::service::lazy_restore::restore_index_on_demand(&state, &embedder, entry.clone()).await;

    assert!(state.registry.get(&id).is_some(), "the restore registered");
    assert!(
        !state.cold_store.is_failed(&id),
        "a registered index must not carry a failed mark"
    );
    assert!(park(&state, entry).await, "the residency park must succeed");
    assert_eq!(verdict(&state, &id).await, "ok");
}
