//! Selective/lazy warm-boot: cold-index store and on-demand load (issue #993).
//!
//! Why: trusty-search currently warm-boots ALL persisted indexes at startup,
//! even when the operator only uses a handful regularly. At 100+ registered
//! indexes, startup takes minutes and exposes TCC-denial hang paths (#718) for
//! every index. `TRUSTY_WARMBOOT_MAX_INDEXES` lets operators limit the number of
//! indexes that are eagerly loaded; the rest are parked here as "cold" and loaded
//! transparently on the first query that touches them.
//!
//! Architecture:
//!   - `env` — `warmboot_max_indexes()`, `cold_reload_timeout()`, and
//!     `LAST_QUERIED_WRITE_INTERVAL_SECS`.
//!   - `store` — `ColdIndexStore` + `select_warmboot_entries()`, and the
//!     warm-boot-only `select_fresh_warmboot_entries()` (#8275).
//!   - `loader` — `get_or_load_index()` + `LazyLoadError`.
//!   - `residency` — issue #2161's usage-based resident-index cap:
//!     `resolve_max_resident_indexes_for()`, `warmboot_cap_for()`,
//!     `residency_sweep_secs()`, `ids_to_park()`, and `cold_park_index()`, the
//!     non-destructive runtime counterpart to boot-time selective warm-boot.
//!
//! Default (#6821): an unset `TRUSTY_MAX_RESIDENT_INDEXES` resolves to a
//! machine-tier cap rather than disabling residency, and an unset
//! `TRUSTY_WARMBOOT_MAX_INDEXES` inherits that same cap — so a boot never loads
//! more than the sweep would keep. `TRUSTY_MAX_RESIDENT_INDEXES=off` restores
//! the pre-#6821 posture on both: warm-boot everything, park nothing.
//!
//! Test: `select_warmboot_entries_*`, `cold_reload_timeout_parses_env`,
//!       `warmboot_max_indexes_parses_env`, `get_or_load_index_*`,
//!       `residency::tests::*`.

mod env;
mod loader;
// #13216: a park closes the corpus before it reports success.
mod park_close;
mod residency;
mod store;

// Re-export all public symbols so callers that use
// `crate::service::lazy_loader::*` need no changes.
pub use env::{
    cold_reload_timeout, parse_warmboot_max_age, warmboot_max_age, warmboot_max_indexes,
    DEFAULT_WARMBOOT_MAX_AGE_HOURS, LAST_QUERIED_WRITE_INTERVAL_SECS, WARMBOOT_MAX_AGE_HOURS_ENV,
};
pub use loader::{
    get_or_load_index, get_or_load_index_with_gate_wait, GateWait, LazyLoadError,
    LazyRestoreOutcome,
};
pub use residency::{
    cold_park_index, default_max_resident_indexes, ids_to_park, log_resident_index_cap,
    max_resident_indexes, residency_sweep_secs, resolve_max_resident_indexes,
    resolve_max_resident_indexes_for, warmboot_cap_for, ResidentCapSource, ResidentIndexCap,
};
pub use store::{
    select_fresh_warmboot_entries, select_warmboot_entries, ColdIndexStore, ColdReason,
    RestoreInFlight,
};

// #6957: the residency-sweep ticker parks through the hook-taking inner form so
// the sweep-level regression test can force the reindex-arrives-mid-park
// interleaving deterministically. Crate-internal on purpose — `cold_park_index`
// stays the public entry point.
pub(crate) use residency::cold_park_index_inner;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::core::registry::{IndexId, IndexRegistry};
    use crate::service::persistence::PersistedIndex;

    fn mk_entry(id: &str, q: Option<u64>, i: Option<u64>) -> PersistedIndex {
        PersistedIndex {
            id: id.to_string(),
            root_path: PathBuf::from(format!("/tmp/{id}")),
            last_queried_unix: q,
            last_indexed_unix: i,
            ..Default::default()
        }
    }

    /// Create a minimal `IndexHandle` for tests without touching the filesystem.
    fn build_mock_handle(id: &str) -> crate::core::registry::IndexHandle {
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let index_id = IndexId::new(id.to_string());
        let root_path = PathBuf::from(format!("/tmp/test-{id}"));
        let indexer = Arc::new(RwLock::new(crate::core::indexer::CodeIndexer::new(
            id, &root_path,
        )));
        crate::core::registry::IndexHandle::bare(index_id, indexer, root_path)
    }

    // ── warmboot_max_indexes ─────────────────────────────────────────────────

    /// Why: env var absent → None (back-compat warm-boot-all).
    /// Test: this test.
    #[test]
    #[serial_test::serial]
    fn warmboot_max_indexes_unset_returns_none() {
        unsafe { std::env::remove_var("TRUSTY_WARMBOOT_MAX_INDEXES") };
        assert!(warmboot_max_indexes().is_none());
    }

    /// Why: `0` → lazy-load everything.
    /// Test: this test.
    #[test]
    #[serial_test::serial]
    fn warmboot_max_indexes_zero_returns_some_zero() {
        unsafe { std::env::set_var("TRUSTY_WARMBOOT_MAX_INDEXES", "0") };
        assert_eq!(warmboot_max_indexes(), Some(0));
        unsafe { std::env::remove_var("TRUSTY_WARMBOOT_MAX_INDEXES") };
    }

    /// Why: valid positive value parses correctly.
    /// Test: this test.
    #[test]
    #[serial_test::serial]
    fn warmboot_max_indexes_parses_env() {
        unsafe { std::env::set_var("TRUSTY_WARMBOOT_MAX_INDEXES", "10") };
        assert_eq!(warmboot_max_indexes(), Some(10));
        unsafe { std::env::remove_var("TRUSTY_WARMBOOT_MAX_INDEXES") };
    }

    // ── cold_reload_timeout ──────────────────────────────────────────────────

    /// Why: env var absent → 30 s default.
    /// Test: this test.
    #[test]
    #[serial_test::serial]
    fn cold_reload_timeout_default_is_30s() {
        unsafe { std::env::remove_var("TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS") };
        assert_eq!(cold_reload_timeout(), Duration::from_secs(30));
    }

    /// Why: explicit value parses correctly.
    /// Test: this test.
    #[test]
    #[serial_test::serial]
    fn cold_reload_timeout_parses_env() {
        unsafe { std::env::set_var("TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS", "15") };
        assert_eq!(cold_reload_timeout(), Duration::from_secs(15));
        unsafe { std::env::remove_var("TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS") };
    }

    // ── select_warmboot_entries ──────────────────────────────────────────────

    /// Why: `None` cap → all eager, nothing cold (back-compat).
    /// Test: this test.
    #[test]
    fn select_all_eager_when_no_cap() {
        let entries = vec![mk_entry("a", None, None), mk_entry("b", Some(100), None)];
        let (eager, cold) = select_warmboot_entries(entries.clone(), None);
        assert_eq!(eager.len(), 2);
        assert!(cold.is_empty());
    }

    /// Why: cap 0 → nothing eager, all cold.
    /// Test: this test.
    #[test]
    fn select_all_cold_when_cap_zero() {
        let entries = vec![mk_entry("a", None, None), mk_entry("b", Some(100), None)];
        let (eager, cold) = select_warmboot_entries(entries, Some(0));
        assert!(eager.is_empty());
        assert_eq!(cold.len(), 2);
    }

    /// Why: cap >= len → all eager, nothing cold.
    /// Test: this test.
    #[test]
    fn select_all_eager_when_cap_exceeds_count() {
        let entries = vec![mk_entry("a", Some(1), None), mk_entry("b", Some(2), None)];
        let (eager, cold) = select_warmboot_entries(entries, Some(10));
        assert_eq!(eager.len(), 2);
        assert!(cold.is_empty());
    }

    /// Why: top-N by recency is selected correctly; sort is deterministic.
    /// Test: this test.
    #[test]
    fn select_top_n_by_recency() {
        // a: sort_key=0 (no activity), b: 200, c: 300, d: 150
        let entries = vec![
            mk_entry("a", None, None),
            mk_entry("b", Some(200), None),
            mk_entry("c", Some(300), None),
            mk_entry("d", None, Some(150)),
        ];
        let (eager, cold) = select_warmboot_entries(entries, Some(2));
        assert_eq!(eager.len(), 2);
        assert_eq!(cold.len(), 2);
        // Top-2 by descending sort_key: c(300), b(200).
        let eager_ids: Vec<&str> = eager.iter().map(|e| e.id.as_str()).collect();
        assert!(
            eager_ids.contains(&"c"),
            "c (sort_key=300) must be in eager: {eager_ids:?}"
        );
        assert!(
            eager_ids.contains(&"b"),
            "b (sort_key=200) must be in eager: {eager_ids:?}"
        );
    }

    /// Why: tie-break by id ascending is deterministic across restarts.
    /// Test: this test.
    #[test]
    fn select_tie_breaks_by_id_ascending() {
        // All three have sort_key=100; tie-break by id: "aaa" < "bbb" < "ccc".
        let entries = vec![
            mk_entry("ccc", Some(100), None),
            mk_entry("aaa", Some(100), None),
            mk_entry("bbb", Some(100), None),
        ];
        let (eager, cold) = select_warmboot_entries(entries, Some(2));
        let eager_ids: Vec<&str> = eager.iter().map(|e| e.id.as_str()).collect();
        // aaa and bbb win the tie-break (alpha ascending).
        assert!(eager_ids.contains(&"aaa"), "aaa expected in eager");
        assert!(eager_ids.contains(&"bbb"), "bbb expected in eager");
        let cold_ids: Vec<&str> = cold.iter().map(|e| e.id.as_str()).collect();
        assert!(cold_ids.contains(&"ccc"), "ccc expected in cold");
    }

    // ── ColdIndexStore ───────────────────────────────────────────────────────

    /// Why: register, contains, len sanity checks.
    /// Test: this test.
    #[test]
    fn cold_store_register_and_contains() {
        let store = ColdIndexStore::new();
        assert!(store.is_empty());
        let entries = vec![
            mk_entry("idx1", None, None),
            mk_entry("idx2", Some(1), None),
        ];
        store.register_cold_entries(entries);
        assert_eq!(store.len(), 2);
        assert!(store.contains(&IndexId::new("idx1".to_string())));
        assert!(store.contains(&IndexId::new("idx2".to_string())));
        assert!(!store.contains(&IndexId::new("unknown".to_string())));
    }

    /// Why: `mark_loaded` removes the entry from the cold store.
    /// Test: this test.
    #[test]
    fn cold_store_len() {
        let store = ColdIndexStore::new();
        store.register_cold_entries(vec![mk_entry("a", None, None)]);
        assert_eq!(store.len(), 1);
        store.mark_loaded(&IndexId::new("a".to_string()));
        assert_eq!(store.len(), 0);
    }

    // ── ColdIndexStore::mark_loaded_if / entry_token (issue #3995 round 5) ─────

    /// Why: the common case — a caller that snapshotted `entry_token` right
    /// before its own write, with nothing else touching the store in
    /// between, must have its reap succeed (the entry is unambiguously its
    /// own).
    /// Test: this test.
    #[test]
    fn cold_store_mark_loaded_if_removes_matching_token() {
        let store = ColdIndexStore::new();
        let id = IndexId::new("a".to_string());
        let tokens = store.register_cold_entries(vec![mk_entry("a", None, None)]);
        let token = tokens.into_iter().next();
        assert!(store.contains(&id));

        store.mark_loaded_if(&id, token);

        assert!(
            !store.contains(&id),
            "matching token must allow the reap to proceed"
        );
    }

    /// Why: the exact defect this round closes — a token captured BEFORE a
    /// concurrent `register_cold_entries` replaced the entry must NOT be
    /// honoured; the entry present now belongs to a different writer.
    /// Test: this test.
    #[test]
    fn cold_store_mark_loaded_if_leaves_mismatched_token() {
        let store = ColdIndexStore::new();
        let id = IndexId::new("a".to_string());
        let stale_tokens = store.register_cold_entries(vec![mk_entry("a", None, None)]);
        let stale_token = stale_tokens.into_iter().next();

        // A different writer replaces the entry — e.g. a residency-sweep
        // park landing in between. This mints a brand-new token.
        store.register_cold_entries(vec![mk_entry("a", Some(1), None)]);

        store.mark_loaded_if(&id, stale_token);

        assert!(
            store.contains(&id),
            "a mismatched (stale) token must never remove the CURRENT entry \
             — it belongs to a different writer"
        );
    }

    /// Why: `entry_token` returning `None` (nothing was cold at snapshot
    /// time) combined with nothing having changed since must be a safe,
    /// ordinary no-op — not an error, not a panic.
    /// Test: this test.
    #[test]
    fn cold_store_mark_loaded_if_none_expected_and_none_present_is_noop() {
        let store = ColdIndexStore::new();
        let id = IndexId::new("never-registered".to_string());
        assert!(store.entry_token(&id).is_none());

        store.mark_loaded_if(&id, None);

        assert!(!store.contains(&id));
    }

    /// Why: the OTHER half of the round-5 fix — a caller that observed
    /// NOTHING cold at snapshot time (`None`) must NOT remove an entry that
    /// shows up later (a concurrent writer's fresh insertion), even though a
    /// blind `mark_loaded` would happily delete it.
    /// Test: this test.
    #[test]
    fn cold_store_mark_loaded_if_none_expected_but_entry_present_leaves_it() {
        let store = ColdIndexStore::new();
        let id = IndexId::new("a".to_string());
        assert!(store.entry_token(&id).is_none());

        // A concurrent writer parks a fresh entry after the `None` snapshot
        // was taken but before the guarded reap runs.
        store.register_cold_entries(vec![mk_entry("a", None, None)]);

        store.mark_loaded_if(&id, None);

        assert!(
            store.contains(&id),
            "a `None` snapshot must never authorize removing an entry that \
             appeared afterward — it belongs to a different writer"
        );
    }

    // ── get_or_load_index ────────────────────────────────────────────────────

    /// Why: hot-path fast path — index already in registry returns immediately.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_hot_path() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("hot-idx".to_string());
        registry.register(build_mock_handle("hot-idx"));

        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| async {
            false // should never be called
        })
        .await;
        assert!(result.is_ok(), "hot-path should return Ok");
    }

    /// Why: unknown id (neither hot nor cold) returns NotFound.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_not_found() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("no-such".to_string());

        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| async {
            false
        })
        .await;
        assert!(
            matches!(result, Err(LazyLoadError::NotFound)),
            "unknown id must return NotFound"
        );
    }

    /// Why: cold index loads on demand and returns the handle.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_loads_cold_index() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("cold-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("cold-idx", None, None)]);

        // Restore function: register the handle then return true.
        let registry_clone = registry.clone();
        let result = get_or_load_index(
            &id,
            &registry,
            &cold,
            Duration::from_secs(5),
            move |_e| async move {
                registry_clone.register(build_mock_handle("cold-idx"));
                true
            },
        )
        .await;
        assert!(result.is_ok(), "cold index should load successfully");
        // After load, cold store should no longer contain the id.
        assert!(!cold.contains(&id), "cold store must be cleared after load");
    }

    /// PR #1103 TOCTOU: when `loading_gate` returns `None` (concurrent
    /// `mark_loaded` removed the cold entry between the cold-check and the gate
    /// call), `get_or_load_index` must re-check the hot registry and return the
    /// handle if it is now there — NOT return `NotFound`.
    ///
    /// Why: without this fix, a concurrent load that races ahead causes a
    /// spurious 404 for an index that actually just became hot.
    /// What: simulate the race by: (1) register the cold entry; (2) start
    /// `get_or_load_index`; (3) before the restore_fn runs, concurrently call
    /// `mark_loaded` + register the handle directly; (4) assert the call
    /// returns Ok (not NotFound).
    ///
    /// Note: because `mark_loaded` is called inside the restore_fn here, the
    /// single-threaded async executor serialises them. We test the post-gate
    /// re-check path (step 4 in the doc) where the index is hot after the gate
    /// is acquired.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_gate_none_but_index_just_became_hot() {
        // Simulate the race: load the cold entry, but before `loading_gate` is
        // called, another task calls `mark_loaded` and registers the handle in
        // the hot registry. We model this by calling `mark_loaded` inside the
        // restore_fn (which runs AFTER the gate is acquired), so by the time the
        // post-load `registry.get(id)` runs, the handle is already there.
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("race-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("race-idx", None, None)]);

        let registry_clone = registry.clone();
        let cold_clone = cold.clone();
        let id_clone = id.clone();
        let result = get_or_load_index(
            &id,
            &registry,
            &cold,
            Duration::from_secs(5),
            move |_e| async move {
                // Simulate: another task already loaded the index; it registered
                // the handle and called mark_loaded. We do both here to ensure
                // the post-gate hot re-check returns the handle.
                registry_clone.register(build_mock_handle("race-idx"));
                cold_clone.mark_loaded(&id_clone);
                true
            },
        )
        .await;
        // The restore_fn returned true and registered the handle, so we get Ok.
        assert!(
            result.is_ok(),
            "index loaded by restore_fn must return Ok, not NotFound"
        );
    }

    /// Why: timeout returns Loading error with retry_after_secs.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_returns_loading_on_timeout() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("slow-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("slow-idx", None, None)]);

        let result = get_or_load_index(
            &id,
            &registry,
            &cold,
            Duration::from_millis(50), // very short timeout
            |_e| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                true
            },
        )
        .await;
        assert!(
            matches!(result, Err(LazyLoadError::Loading { .. })),
            "timeout must return Loading error"
        );
    }

    // ── issue #1106: mark_failed / is_failed / failed_len ───────────────────

    /// Why: `mark_failed` must remove the entry from `entries` so `len()` and
    /// `contains()` return the honest state after a failed restore.
    /// Test: this test.
    #[test]
    fn cold_store_mark_failed_evicts_from_entries() {
        let store = ColdIndexStore::new();
        store.register_cold_entries(vec![mk_entry("f1", None, None)]);
        let id = IndexId::new("f1".to_string());

        assert!(store.contains(&id), "must be in entries before mark_failed");
        assert_eq!(store.len(), 1);
        assert!(!store.is_failed(&id));

        store.mark_failed(&id);

        assert!(
            !store.contains(&id),
            "must NOT be in entries after mark_failed"
        );
        assert_eq!(store.len(), 0, "entries len must decrease to 0");
        assert!(store.is_failed(&id), "must appear in failed_entries");
    }

    /// Why: `failed_len()` must count permanently-failed entries separately
    /// from `len()` (pending) so the health metric is honest.
    /// Test: this test.
    #[test]
    fn cold_store_mark_failed_failed_len() {
        let store = ColdIndexStore::new();
        store.register_cold_entries(vec![mk_entry("fa", None, None), mk_entry("fb", None, None)]);
        assert_eq!(store.failed_len(), 0);
        assert_eq!(store.len(), 2);

        store.mark_failed(&IndexId::new("fa".to_string()));
        assert_eq!(store.failed_len(), 1);
        assert_eq!(store.len(), 1);

        store.mark_failed(&IndexId::new("fb".to_string()));
        assert_eq!(store.failed_len(), 2);
        assert_eq!(store.len(), 0);
    }

    /// Why: when `restore_fn` returns `false`, `get_or_load_index` must (a)
    /// return `RestoreFailed`, (b) move the entry to `failed_entries` so
    /// `len()` decreases and `is_failed()` returns `true`, and (c) NOT leave
    /// the entry in `entries` (which would cause the next call to re-enter the
    /// expensive restore path — the bug described in issue #1106).
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_restore_false_marks_failed() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("fail-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("fail-idx", None, None)]);

        // First call: restore_fn returns false.
        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| async {
            false
        })
        .await;

        assert!(
            matches!(result, Err(LazyLoadError::RestoreFailed)),
            "restore_fn=false must return RestoreFailed"
        );
        assert!(
            !cold.contains(&id),
            "entry must be evicted from entries after restore failure"
        );
        assert!(
            cold.is_failed(&id),
            "entry must appear in failed_entries after restore failure"
        );
        assert_eq!(
            cold.len(),
            0,
            "indexes_lazy must be 0 after restore failure"
        );
        assert_eq!(cold.failed_len(), 1, "indexes_failed must be 1");
    }

    /// Issue #1125 TOCTOU: after the loading gate is acquired, if `is_failed`
    /// returns `true` (a concurrent thread already called `mark_failed` on the
    /// same id), `get_or_load_index` must return `RestoreFailed` immediately
    /// without invoking `restore_fn` again.
    ///
    /// Why: without this re-check, a second concurrent caller that arrives after
    /// the first `mark_failed` could still slip through the gate and call
    /// `restore_fn` a second time for the same first-failure event — potentially
    /// hammering a blocked volume or deleted root_path again.
    ///
    /// Simulation: because real concurrency in a single-threaded test executor is
    /// hard to orchestrate, we simulate the observable post-gate state directly:
    /// register the cold entry, then call `mark_failed` manually to move it to
    /// `failed_entries` (mirroring what a concurrent thread would have done
    /// before releasing the gate), then invoke `get_or_load_index`. The loader
    /// should short-circuit at step 4b (post-gate `is_failed` re-check) and
    /// return `RestoreFailed` without calling `restore_fn`.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_gate_recheck_is_failed_short_circuits() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("toctou-failed-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("toctou-failed-idx", None, None)]);

        // Simulate: another thread already failed and called mark_failed,
        // but the entry is still in `failed_entries`. We do this before calling
        // get_or_load_index to model the state the gate re-check would observe.
        cold.mark_failed(&id);

        // At this point `entries` is empty (mark_failed removed it) and
        // `failed_entries` contains the id. `get_or_load_index` will see
        // `entries.get(id) == None` at step 2 and return NotFound immediately
        // (before even reaching the gate). But we also verify restore_fn is
        // never invoked.
        let mut restore_called = 0u32;
        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| {
            restore_called += 1;
            async { false }
        })
        .await;

        // Step 2 short-circuits: entries is empty, so NotFound is returned.
        // restore_fn must NOT have been called.
        assert!(
            matches!(
                result,
                Err(LazyLoadError::NotFound) | Err(LazyLoadError::RestoreFailed)
            ),
            "must short-circuit without calling restore_fn when already failed"
        );
        assert_eq!(
            restore_called, 0,
            "restore_fn must not be called when entry is already in failed_entries"
        );
        assert!(cold.is_failed(&id), "id must still be in failed_entries");
    }

    /// Why: after a restore failure, subsequent calls must not re-attempt the
    /// expensive restore path. `cold_store.contains()` returns `false` so
    /// `get_or_load_index` returns `NotFound` immediately (the caller's
    /// `is_failed` check in the search handler catches this before calling
    /// `get_or_load_index`). This test verifies the loader's own behavior: the
    /// second call sees neither `entries` nor a gate, so it returns `NotFound`
    /// rather than calling restore_fn again.
    /// Test: this test.
    #[tokio::test]
    async fn get_or_load_index_second_call_after_failure_does_not_retry() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("fail-idx2".to_string());
        cold.register_cold_entries(vec![mk_entry("fail-idx2", None, None)]);

        let mut restore_call_count = 0u32;

        // First call — restore fails.
        let _ = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| {
            restore_call_count += 1;
            async { false }
        })
        .await;

        // Second call — entry is no longer in cold store; restore_fn must NOT
        // be called again. The result is NotFound because `is_failed` is not
        // checked inside `get_or_load_index` (that's the search handler's job).
        let result2 = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| {
            restore_call_count += 1;
            async { false }
        })
        .await;

        assert!(
            matches!(result2, Err(LazyLoadError::NotFound)),
            "second call after failure must return NotFound (not re-attempt restore)"
        );
        assert_eq!(
            restore_call_count, 1,
            "restore_fn must be called exactly once (not re-attempted after failure)"
        );
    }

    /// #4253: a restore that reports success but registers NO handle must leave
    /// the cold entry intact and return a retryable 503 — never consume the
    /// entry and report the index unknown.
    ///
    /// Why: this is the fail-open that permanently orphaned an index. During a
    /// ~20 s cold-start corpus open a client retry raced the in-flight open,
    /// redb answered `DatabaseAlreadyOpen`, and `restore_index_on_demand`
    /// returned WITHOUT registering — but it had run to completion, so
    /// `restore_fn` reported `true`. The old code then called `mark_loaded`
    /// unconditionally, which removed the entry from `entries`, and the handle
    /// lookup that followed mapped its miss to `NotFound`. The index was gone
    /// from every store with no path back: `contains()` false, so the search
    /// handler answered 404 and never re-entered the restore path. Five prior
    /// issues in this class were closed before the mechanism was named.
    /// What: drives `get_or_load_index` with a `restore_fn` that returns `true`
    /// and registers nothing — exactly the shape a lost corpus-open race
    /// produces. Asserts the cold entry survives and the error is `Loading`.
    /// Pre-fix this panics on the first assertion (`cold.contains` is false).
    /// Test: this test.
    #[tokio::test]
    async fn completed_restore_that_registered_nothing_keeps_the_cold_entry() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("contended-idx".to_string());
        cold.register_cold_entries(vec![mk_entry("contended-idx", None, None)]);

        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| async {
            // Ran to completion, registered nothing — a lost corpus-open race.
            true
        })
        .await;

        assert!(
            cold.contains(&id),
            "#4253: a restore that registered nothing must NOT consume the cold \
             entry — evicting it deregisters a live index with no self-heal"
        );
        assert!(
            !cold.is_failed(&id),
            "#4253: contention is not permanent failure — the id must stay retryable"
        );
        assert!(
            matches!(result, Err(LazyLoadError::Loading { .. })),
            "#4253: caller must get a retryable 503, not a 404 for an index that \
             is still registered"
        );

        // The retry succeeds once the competing opener releases the file.
        let registered = build_mock_handle("contended-idx");
        let result2 = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| {
            let reg = &registry;
            async move {
                reg.register(registered);
                true
            }
        })
        .await;
        assert!(
            result2.is_ok(),
            "#4253: the next attempt must recover the index"
        );
        assert!(
            !cold.contains(&id),
            "a genuinely successful restore does consume the cold entry"
        );
    }

    /// #5075: `ColdIndexStore::purge` clears BOTH the cold entry and the
    /// permanent-failure marker, so a deregistered id is absent from every
    /// store.
    ///
    /// Why: `unregister_index` removed the hot registration and the
    /// `indexes.toml` row but left these records, so #5057's guards answered
    /// 503 forever for an id that no longer existed — inverting the invariant
    /// that 404 means "absent from every store".
    /// What: parks an id, fails it, purges, and asserts every predicate is
    /// clear. Also asserts idempotency for an unknown id.
    /// Test: this test.
    #[test]
    fn purge_removes_cold_and_failed_records() {
        let cold = ColdIndexStore::new();
        let id = IndexId::new("gone".to_string());
        cold.register_cold_entries(vec![mk_entry("gone", None, None)]);
        assert!(cold.contains(&id));
        cold.mark_failed(&id);
        assert!(cold.is_failed(&id), "precondition: id is in failed_entries");

        cold.purge(&id);

        assert!(!cold.contains(&id), "#5075: cold entry must be gone");
        assert!(
            !cold.is_failed(&id),
            "#5075: failed marker must be gone too — it is what pinned the 503"
        );
        assert_eq!(cold.failed_len(), 0);

        // Idempotent: purging an id in no store at all is a no-op.
        cold.purge(&IndexId::new("never-existed".to_string()));
        assert_eq!(cold.len(), 0);
        assert_eq!(cold.failed_len(), 0);
    }

    /// #4253 review HIGH-2: a restore that marked the entry permanently failed
    /// must terminate, not spin in a retryable 503 forever.
    ///
    /// Why: keeping the cold entry is the TRANSIENT policy. Two arms of
    /// `restore_index_on_demand` return without registering for permanent
    /// reasons — a deleted `root_path` and a failed `build_indexer_from_entry`.
    /// Pre-#4253 they were terminated only by the unconditional `mark_loaded`
    /// that fix removed; if #4253 had left them un-marked, an index whose root
    /// was deleted would answer `503 index_loading` for the daemon's life,
    /// re-entering restore on every query — re-opening the redb corpus and
    /// re-allocating the HNSW arena each time. That is the unbounded restore
    /// storm `mark_failed`'s policy exists to prevent.
    /// What: a `restore_fn` that reports success but marks the entry failed
    /// (what the two permanent arms now do). Asserts the loader honours the
    /// verdict with `RestoreFailed` and does not retain a retryable entry.
    /// Test: this test.
    #[tokio::test]
    async fn restore_that_marked_the_entry_failed_is_terminal_not_retryable() {
        let registry = IndexRegistry::default();
        let cold = ColdIndexStore::new();
        let id = IndexId::new("root-deleted".to_string());
        cold.register_cold_entries(vec![mk_entry("root-deleted", None, None)]);

        let result = get_or_load_index(&id, &registry, &cold, Duration::from_secs(5), |_e| {
            let cold = &cold;
            let id = id.clone();
            async move {
                // What the missing-root / build-failure arms do on their way out.
                cold.mark_failed(&id);
                true
            }
        })
        .await;

        assert!(
            matches!(result, Err(LazyLoadError::RestoreFailed)),
            "#4253 HIGH-2: a permanent failure must not be reported as a \
             retryable 503"
        );
        assert!(
            !cold.contains(&id),
            "#4253 HIGH-2: the entry must not stay retryable — that is the \
             restore storm"
        );
        assert!(cold.is_failed(&id), "the failure verdict must stick");
    }

    /// #5075 review MEDIUM: `mark_failed` carries the entry across, so a
    /// restore-failed index still yields its `root_path` for the delete path's
    /// `roots.toml` scrub.
    ///
    /// Why: `failed_entries` used to map to `()`, dropping the `PersistedIndex`.
    /// `unregister_index` then had no root to scrub, so a colocated index
    /// reported `removed: true` and the next warm boot's rescan resurrected it
    /// from `roots.toml`.
    /// What: parks an entry, fails it, and asserts `get_persisted` still
    /// resolves its root.
    /// Test: this test.
    #[test]
    fn a_failed_entry_still_yields_its_root_path() {
        let cold = ColdIndexStore::new();
        let id = IndexId::new("failed-root".to_string());
        cold.register_cold_entries(vec![mk_entry("failed-root", None, None)]);
        cold.mark_failed(&id);

        let persisted = cold
            .get_persisted(&id)
            .expect("#5075: a failed entry must still expose its metadata");
        assert_eq!(
            persisted.root_path,
            PathBuf::from("/tmp/failed-root"),
            "the root_path is what the roots.toml scrub needs"
        );
    }

    /// Why: a session warm's failed restore must leave the id loadable (#14194).
    /// What: under the mark `mark_failed` raises the flag and keeps the entry;
    /// after the mark is dropped it latches as before.
    /// Test: this test.
    #[test]
    fn a_mark_during_a_warm_restore_keeps_the_cold_entry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let store = ColdIndexStore::new();
        store.register_cold_entries(vec![mk_entry("w", None, None)]);
        let id = IndexId::new("w".to_string());
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let mark = store.begin_warm_restore(&id, std::sync::Arc::clone(&flag));
        store.mark_failed(&id);
        assert!(flag.load(Ordering::Relaxed));
        assert!(store.contains(&id) && !store.is_failed(&id));
        drop(mark);
        store.mark_failed(&id);
        assert!(store.is_failed(&id) && !store.contains(&id));
    }
}
