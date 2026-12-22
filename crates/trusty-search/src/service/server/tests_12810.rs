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

    /// Arms only the detached-restore delay, leaving the default deadline.
    fn arm_delay_only(id: &str, delay: Duration) -> Self {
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

/// A timeout must never read as success, nor as a permanent failure.
///
/// Why (#12810, Fail-Open Check): mapping `StillRunning` to `Ok` would hand a
/// caller a handle that does not exist; mapping it to `Failed` is the latch.
/// What: a `restore_fn` reporting `StillRunning` with nothing registered;
/// asserts `Loading`, the cold entry kept, and no failed mark.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn still_running_restore_is_loading_never_ok_nor_failed() {
    use crate::service::lazy_loader::{
        get_or_load_index, ColdIndexStore, LazyLoadError, LazyRestoreOutcome,
    };
    let registry = IndexRegistry::new();
    let cold = ColdIndexStore::new();
    let id = IndexId::new("still-running-12810".to_string());
    cold.register_cold_entries(vec![PersistedIndex::new(
        id.0.clone(),
        std::path::PathBuf::from("/tmp/ts-12810-still-running"),
    )]);

    let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| async {
        LazyRestoreOutcome::StillRunning
    })
    .await;

    assert!(
        matches!(result, Err(LazyLoadError::Loading { .. })),
        "a restore still running is Loading: {:?}",
        result.as_ref().err()
    );
    assert!(cold.contains(&id), "the cold entry survives for the retry");
    assert!(!cold.is_failed(&id), "a timeout must not latch failed");
}

/// The in-flight mark is exclusive and ends with its guard.
///
/// Why (#12810): the guard is what stops a second restore on the same corpus;
/// a mark that outlived its restore would answer `index_loading` forever.
/// What: claims the mark twice (second refused), drops the guard, claims again.
/// Test: this test.
#[test]
#[serial_test::parallel]
fn cold_store_restore_in_flight_guard_clears_on_drop() {
    let cold = crate::service::lazy_loader::ColdIndexStore::new();
    let id = IndexId::new("guard-12810".to_string());
    let guard = cold.begin_restore(&id).expect("first claim succeeds");
    assert!(cold.is_restore_in_flight(&id));
    assert!(cold.begin_restore(&id).is_none(), "second claim is refused");
    drop(guard);
    assert!(!cold.is_restore_in_flight(&id), "drop clears the mark");
    assert!(
        cold.begin_restore(&id).is_some(),
        "the id can be claimed again"
    );
}

/// A restore in flight for an id in neither store answers `index_loading`.
///
/// Why (#12810 item 4): during warm boot the restoring id is in neither the
/// registry nor the cold store, which answered `unknown index` (404).
/// What: holds the in-flight mark for an unregistered id; asserts
/// `index_loading`; drops it; asserts the 404 verdict returns.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn warm_boot_restore_in_flight_answers_loading_not_unknown() {
    let (state, _embedder) = mock_state().await;
    let id = IndexId::new("warm-boot-12810".to_string());
    let guard = state.cold_store.begin_restore(&id).expect("claim");
    assert_eq!(verdict(&state, &id).await, "index_loading");
    drop(guard);
    let err = resolve_or_load_index(&state, &id)
        .await
        .err()
        .expect("an unknown id must not resolve");
    assert_eq!(err.0, axum::http::StatusCode::NOT_FOUND);
}

/// A second caller arriving while the first holds the in-flight mark waits on
/// the loading gate and gets the first caller's handle.
///
/// Why (#12827): the #12810 in-flight check ran before the loading gate, so a
/// concurrent caller on a cold-parked, not-failed index answered
/// `index_loading` instead of waiting, breaking the #5349 contract. Fails on
/// the pre-fix commit: the second call returns `Err(index_loading)`.
/// What: arms a 1 s detached delay under the default deadline, starts the
/// first resolve, waits until its restore holds the in-flight mark, then
/// resolves again; asserts both `Ok`, one handle, one restore started.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn concurrent_caller_waits_on_gate_while_restore_in_flight_12827() {
    let (state, _embedder) = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12827-gate-");
    let name = "inflight-gate-12827";
    let id = IndexId::new(name.to_string());
    state
        .cold_store
        .register_cold_entries(vec![colocated_entry(name, root)]);

    let _guard = HookGuard::arm_delay_only(name, Duration::from_secs(1));
    let first = tokio::spawn({
        let state = Arc::clone(&state);
        let id = id.clone();
        async move { resolve_or_load_index(&state, &id).await }
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the first caller's restore never started"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        state.cold_store.is_restore_in_flight(&id),
        "the first caller must hold the in-flight mark when the second arrives"
    );

    let second = resolve_or_load_index(&state, &id).await;
    let first = first.await.expect("first task");
    let (first, second) = match (first, second) {
        (Ok(a), Ok(b)) => (a, b),
        (a, b) => panic!(
            "both callers must resolve: first={:?} second={:?}",
            a.err().map(|e| e.1 .0),
            b.err().map(|e| e.1 .0)
        ),
    };
    assert!(Arc::ptr_eq(&first, &second), "one loaded index, not two");
    assert_eq!(state.registry.list().len(), 1);
    assert_eq!(
        TEST_DETACHED_RESTORE_STARTS.load(Ordering::SeqCst),
        1,
        "the second caller must reuse the first restore, not start its own"
    );
    assert!(!state.cold_store.is_failed(&id));
}

/// #14094 N1: a restore that outlasts its caller's wait, and would land over
/// the resident byte budget, is never registered; the retry answers the
/// retryable `index_capacity` refusal (`too_large`).
///
/// Why: the caller answers `index_loading` and leaves; before the fix the
/// detached restore then registered the 64 MiB index against a 32 MiB budget
/// with no check, so the first `registry.get(..).is_none()` assertion fails
/// against that commit.
/// What: a 1 MiB known estimate (a low guess) admits the load; a 3 s
/// detached delay under a 1 s deadline orphans it; the test waits for the
/// restore to end (its reservation released), then asserts nothing is
/// registered, the charges stay within the budget, and a retry is refused.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_restore_that_outlasts_its_wait_is_never_resident_over_the_budget() {
    const MIB: u64 = 1024 * 1024;
    let mut state = SearchAppState::new(IndexRegistry::new());
    state.resident_budget = Arc::new(super::resident_budget::ResidentBudget::new(Some(32 * MIB)));
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(Arc::clone(&embedder)).await;
    let state = Arc::new(state);
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-14094-over-");
    let name = "over-budget-14094";
    let id = IndexId::new(name.to_string());
    state
        .cold_store
        .register_cold_entries(vec![colocated_entry(name, root)]);
    state.resident_budget.note_known(name, MIB);

    let guard = HookGuard::arm(name, Duration::from_secs(3));
    assert_eq!(verdict(&state, &id).await, "index_loading");
    let full = super::resident_budget::estimate_resident_bytes(0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let totals = state.resident_budget.totals();
        if state.resident_budget.known_bytes(name) == Some(full) && totals.reserved_bytes == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the detached restore never finished"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(guard);

    assert!(
        state.registry.get(&id).is_none(),
        "an over-budget restore is never registered"
    );
    assert!(state.resident_budget.totals().charged_bytes <= 32 * MIB);
    match resolve_or_load_index(&state, &id).await {
        Ok(_) => panic!("the retry must be refused, not served over the budget"),
        Err((status, body)) => {
            assert_eq!(status.as_u16(), 503);
            assert_eq!(body["error"], "index_capacity", "{}", body.0);
            assert_eq!(body["reason"], "too_large");
            assert_eq!(body["retryable"], true);
        }
    }
    assert!(state.registry.get(&id).is_none());
    assert!(
        !state.cold_store.is_failed(&id),
        "capacity is not a failure"
    );
}
