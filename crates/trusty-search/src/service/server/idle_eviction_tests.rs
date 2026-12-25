//! Tests for the idle-chunk-eviction sweep's issue #3683 slice 2 retuning:
//! [`oldest_idle_first`] ordering and [`run_idle_eviction_tick`]'s per-index
//! cost-scaled threshold.
//!
//! Why: `core::indexer::helpers::tests` already covers the pure
//! `scaled_idle_evict_threshold` formula, and
//! `core::indexer::tests_idle_evict` covers `CodeIndexer::rehydrate_cost_estimate_ms`
//! / `cost_scaled_idle_threshold` directly against a real corpus-backed
//! indexer. This file covers the two things that only exist at the
//! orchestration layer: the ordering rule itself (pure, synthetic data — the
//! same "can't drive a real clock to specific values in a test" reasoning as
//! `memory_pressure_tests.rs`'s `should_reclaim_now` coverage), and an
//! end-to-end proof that a cheap index and a costly index — both idle for
//! the exact same wall-clock duration — are NOT treated identically by a
//! real tick. The #14094 tests cover the tick's query-idle window argument;
//! every other test passes `0` (window off).
//!
//! Test: `cargo test -p trusty-search -- idle_eviction`

use super::*;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::{CodeIndexer, SearchQuery};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use std::path::PathBuf;
use tokio::sync::RwLock as TokioRwLock;

/// Build a bare, corpus-backed (BM25-only, no embedder/HNSW store) handle for
/// `id`, mirroring `residency_sweep_tests::bare_handle` +
/// `core::indexer::tests_idle_evict::make_indexer_with_corpus`.
fn bare_corpus_handle(id: &str, redb_path: &std::path::Path) -> IndexHandle {
    let index_id = IndexId::new(id.to_string());
    let root = PathBuf::from(format!("/tmp/idle-eviction-tick-test-{id}"));
    let mut idx = CodeIndexer::new(id, &root);
    let store = CorpusStore::open(redb_path).expect("open corpus store");
    idx.set_corpus_store(Arc::new(store));
    let indexer = Arc::new(TokioRwLock::new(idx));
    IndexHandle::bare(index_id, indexer, root)
}

// ---------------------------------------------------------------------------
// `oldest_idle_first` — pure ordering rule
// ---------------------------------------------------------------------------

/// Core acceptance test: given several indexes' idle durations (simulated —
/// multi-index memory pressure without a real registry/clock), the
/// longest-idle index must sort first, and ties must preserve their original
/// relative order (a stable sort).
#[test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
fn oldest_idle_first_orders_most_idle_index_first_ties_stable() {
    let mut candidates = vec![
        (IndexId::new("recent"), Duration::from_millis(10)),
        (IndexId::new("oldest"), Duration::from_secs(1_000)),
        (IndexId::new("mid_a"), Duration::from_secs(100)),
        (IndexId::new("mid_b"), Duration::from_secs(100)),
    ];
    oldest_idle_first(&mut candidates);
    let ids: Vec<&str> = candidates.iter().map(|(id, _)| id.0.as_str()).collect();
    assert_eq!(
        ids,
        vec!["oldest", "mid_a", "mid_b", "recent"],
        "must sort by idle duration descending, with ties keeping their original relative order"
    );
}

/// An empty snapshot must not panic and must stay empty.
#[test]
#[serial_test::parallel]
fn oldest_idle_first_handles_empty_input() {
    let mut candidates: Vec<(IndexId, Duration)> = Vec::new();
    oldest_idle_first(&mut candidates);
    assert!(candidates.is_empty());
}

// ---------------------------------------------------------------------------
// `run_idle_eviction_tick` — orchestration
// ---------------------------------------------------------------------------

/// `base_secs == 0` (the `TRUSTY_CHUNKS_IDLE_EVICT_SECS=0` "disabled" case)
/// must do no work and evict nothing, no matter how many indexes are
/// registered or how idle they are.
#[tokio::test]
#[serial_test::parallel]
async fn run_idle_eviction_tick_is_noop_when_secs_is_zero() {
    let dir = tempfile::tempdir().unwrap();
    let state = SearchAppState::new(IndexRegistry::new());
    state
        .registry
        .register(bare_corpus_handle("a", &dir.path().join("a.redb")));

    let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), 0, 0).await;

    assert_eq!(evicted, 0, "base_secs=0 must be a strict no-op");
}

/// Core acceptance test (issue #3683 slice 2): two indexes go idle for the
/// SAME wall-clock duration. One has an injected large measured rehydrate
/// cost (mimicking the i-0076 production corpus); the other has none (a
/// tiny/no-cost corpus). At a tiny base window, the cheap index must be
/// evicted while the costly index — whose cost-scaled threshold sits far
/// above the actual idle time — must survive. This is the direct fix for the
/// production incident: an expensive-to-rehydrate index must NOT be
/// thrash-evicted on the same cadence as a cheap one.
#[tokio::test]
#[serial_test::parallel]
async fn run_idle_eviction_tick_evicts_cheap_index_but_spares_costly_one() {
    let dir_cheap = tempfile::tempdir().unwrap();
    let dir_costly = tempfile::tempdir().unwrap();
    let state = SearchAppState::new(IndexRegistry::new());

    let cheap = bare_corpus_handle("cheap", &dir_cheap.path().join("index.redb"));
    let costly = bare_corpus_handle("costly", &dir_costly.path().join("index.redb"));

    {
        let idx = cheap.indexer.read().await;
        idx.index_files_batch(&[("src/a.rs".to_string(), "fn a() {}".to_string())])
            .await
            .expect("index cheap");
    }
    {
        let idx = costly.indexer.read().await;
        idx.index_files_batch(&[("src/b.rs".to_string(), "fn b() {}".to_string())])
            .await
            .expect("index costly");
        // Inject a large measured rehydrate cost (issue #3683 slice 2 test
        // hook) so its cost-scaled threshold sits minutes above the tiny
        // 1s base window used below, without needing a 300K-chunk fixture.
        idx.set_rehydrate_cost_ms_for_test(120_000); // mimics a ~2min scan
    }

    state.registry.register(cheap);
    state.registry.register(costly);

    // Both indexes are now idle by the same (small) real wall-clock amount —
    // comfortably past a 1s base window, comfortably under `costly`'s
    // cost-scaled window (minutes, per `scaled_idle_evict_threshold`).
    tokio::time::sleep(Duration::from_millis(1_100)).await;

    let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), 1, 0).await;
    assert!(evicted > 0, "expected the cheap index to be evicted");

    let cheap_handle = state
        .registry
        .get(&IndexId::new("cheap".to_string()))
        .expect("cheap handle still registered");
    let costly_handle = state
        .registry
        .get(&IndexId::new("costly".to_string()))
        .expect("costly handle still registered");

    assert_eq!(
        cheap_handle
            .indexer
            .read()
            .await
            .in_memory_chunk_count()
            .await,
        0,
        "cheap index (no measured/estimated rehydrate cost) must evict at the base window"
    );
    assert!(
        costly_handle
            .indexer
            .read()
            .await
            .in_memory_chunk_count()
            .await
            > 0,
        "costly index's cost-scaled window must keep it resident despite equal idle time"
    );
}

/// #9027: the idle tick skips an index a warm-all pinned.
///
/// Why: warm-all promises a resident window longer than the idle threshold.
/// What: one cheap index, idle past a 1 s base window but pinned — nothing is
/// evicted and its chunks stay in memory.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn run_idle_eviction_tick_spares_a_warm_pinned_index() {
    let dir = tempfile::tempdir().unwrap();
    let state = SearchAppState::new(IndexRegistry::new());
    let handle = bare_corpus_handle("pinned", &dir.path().join("index.redb"));
    {
        let idx = handle.indexer.read().await;
        idx.index_files_batch(&[("src/a.rs".to_string(), "fn a() {}".to_string())])
            .await
            .expect("index");
    }
    state.registry.register(handle);
    state.warm.pin_for_test("pinned", Duration::from_secs(60));

    tokio::time::sleep(Duration::from_millis(1_100)).await;

    let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), 1, 0).await;
    assert_eq!(evicted, 0, "a pinned index is not evicted");
    let h = state
        .registry
        .get(&IndexId::new("pinned".to_string()))
        .expect("registered");
    assert!(h.indexer.read().await.in_memory_chunk_count().await > 0);
}

/// Set or remove env vars for one test, restoring the prior values on drop.
struct EnvOverride(Vec<(&'static str, Option<String>)>);

impl EnvOverride {
    fn apply(vars: &[(&'static str, Option<&str>)]) -> Self {
        let mut prior = Vec::new();
        for (key, value) in vars {
            prior.push((*key, std::env::var(key).ok()));
            // SAFETY: callers are #[serial_test::serial], so no other test
            // reads or writes the environment concurrently.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self(prior)
    }
}

impl Drop for EnvOverride {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            // SAFETY: see `apply`.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// The #12108 bench corpora: `(index id, on-disk chunk count)`.
const BENCH_CORPORA: [(&str, u64); 2] = [("bench-31k", 31_242), ("bench-204k", 204_168)];

/// Register one corpus-backed index per bench corpus, each carrying that
/// corpus's chunk-count rehydrate-cost estimate and idle for `idle`.
async fn register_bench_indexes(state: &SearchAppState, dir: &std::path::Path, idle: Duration) {
    for (id, chunk_count) in BENCH_CORPORA {
        let handle = bare_corpus_handle(id, &dir.join(format!("{id}.redb")));
        {
            let mut idx = handle.indexer.write().await;
            idx.index_files_batch(&[("src/a.rs".to_string(), "fn a() {}".to_string())])
                .await
                .expect("index");
            idx.set_rehydrate_cost_ms_for_test(
                crate::core::indexer::helpers::estimate_rehydrate_cost_ms(chunk_count),
            );
            idx.backdate_activity_for_test(idle);
        }
        state.registry.register(handle);
    }
}

/// Resident chunk count of the registered index `id`.
async fn resident_chunks(state: &SearchAppState, id: &str) -> usize {
    let h = state
        .registry
        .get(&IndexId::new(id.to_string()))
        .expect("registered");
    let idx = h.indexer.read().await;
    idx.in_memory_chunk_count().await
}

/// #12731: a set idle window evicts at the set time once cost scaling is off,
/// and is scaled by rehydrate cost while the scale unit is unset.
///
/// Why: the #12108 bench set `TRUSTY_CHUNKS_IDLE_EVICT_SECS=60` and waited
/// 305 s; the 204,168-chunk index never evicted, because its chunk-count cost
/// estimate (20,416 ms) scaled the window to 60 × 21 = 1,260 s. That scaling
/// is the documented design; `TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS=0` is the
/// flat-window setting.
/// What: (1) scale unit `0`, both bench corpora idle 60 s: one tick evicts
/// both. (2) scale unit unset: the 204k index's window is 1,260 s and it stays
/// resident after 305 s idle.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn run_idle_eviction_tick_set_window_is_exact_only_with_scaling_off() {
    // (1) Flat window: eviction fires at the set 60 s.
    {
        let _env = EnvOverride::apply(&[
            ("TRUSTY_CHUNKS_IDLE_EVICT_SECS", Some("60")),
            ("TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS", Some("0")),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let state = SearchAppState::new(IndexRegistry::new());
        register_bench_indexes(&state, dir.path(), Duration::from_secs(60)).await;

        let base_secs = crate::core::indexer::idle_evict_secs();
        assert_eq!(base_secs, 60, "precondition: the env window resolves");
        let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), base_secs, 0).await;
        assert!(evicted > 0, "the tick evicts");
        for (id, chunk_count) in BENCH_CORPORA {
            assert_eq!(
                resident_chunks(&state, id).await,
                0,
                "{id} ({chunk_count} chunks) must evict after 60 s idle with scaling off"
            );
        }
    }

    // (2) Default scale unit: the 204k window is 1,260 s, so 305 s keeps it.
    {
        let _env = EnvOverride::apply(&[
            ("TRUSTY_CHUNKS_IDLE_EVICT_SECS", Some("60")),
            ("TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS", None),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let state = SearchAppState::new(IndexRegistry::new());
        register_bench_indexes(&state, dir.path(), Duration::from_secs(305)).await;

        let large = state
            .registry
            .get(&IndexId::new("bench-204k".to_string()))
            .expect("registered");
        assert_eq!(
            large.indexer.read().await.cost_scaled_idle_threshold(60),
            Duration::from_secs(60 * (1 + 204_168 / 10 / 1_000)),
            "the 204k window is base × (1 + chunks/10/1000) = 1,260 s"
        );

        run_idle_eviction_tick(&Arc::new(state.clone()), 60, 0).await;
        assert_eq!(
            resident_chunks(&state, "bench-31k").await,
            0,
            "the 31k window (240 s) has passed at 305 s"
        );
        assert!(
            resident_chunks(&state, "bench-204k").await > 0,
            "the 204k window (1,260 s) has not passed at 305 s"
        );
    }
}

/// The `TRUSTY_CHUNKS_IDLE_EVICT_SECS` default, as the #14094 tests' base.
const BASE_SECS_14094: u64 = 300;

/// Register one two-file index idle for 2 h: past its cost-scaled window,
/// under the 12 h query-idle window. Returns its resident chunk count.
async fn register_index_idle_2h(state: &SearchAppState, dir: &std::path::Path, id: &str) -> usize {
    let idle = Duration::from_secs(2 * 60 * 60);
    let handle = bare_corpus_handle(id, &dir.join(format!("{id}.redb")));
    {
        let mut idx = handle.indexer.write().await;
        idx.index_files_batch(&[
            (
                "src/auth.rs".to_string(),
                "fn authenticate() {}".to_string(),
            ),
            (
                "src/token.rs".to_string(),
                "fn verify_token() {}".to_string(),
            ),
        ])
        .await
        .expect("index");
        idx.backdate_activity_for_test(idle);
        assert!(
            idx.cost_scaled_idle_threshold(BASE_SECS_14094) < idle,
            "precondition: idle past the scaled window"
        );
    }
    state.registry.register(handle);
    let chunks = resident_chunks(state, id).await;
    assert!(chunks > 0, "precondition: the text is resident");
    chunks
}

/// #14094: with the query-idle window on, the tick keeps text and BM25 data.
///
/// Why: a query after an in-place drop waits a short budget and can answer
/// without its keyword lane.
/// What: an index idle 2 h survives one tick at the 12 h window, and the next
/// search finds its hit with no degraded lane.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn query_idle_window_on_keeps_text_and_bm25_past_the_scaled_window() {
    let dir = tempfile::tempdir().unwrap();
    let state = SearchAppState::new(IndexRegistry::new());
    let before = register_index_idle_2h(&state, dir.path(), "window-on").await;

    let window = super::super::query_activity::DEFAULT_QUERY_IDLE_EVICT_SECS;
    let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), BASE_SECS_14094, window).await;

    assert_eq!(evicted, 0, "no chunk or BM25 document may be dropped");
    assert_eq!(resident_chunks(&state, "window-on").await, before);
    let h = state
        .registry
        .get(&IndexId::new("window-on".to_string()))
        .expect("registered");
    let idx = h.indexer.read().await;
    assert!(!idx.corpus_evicted(), "text and BM25 data stay resident");

    let query = SearchQuery {
        text: "authenticate".to_string(),
        top_k: 5,
        expand_graph: false,
        compact: false,
        ..Default::default()
    };
    let hits = idx.search(&query).await.expect("search");
    assert!(
        hits.iter().any(|c| c.file.ends_with("src/auth.rs")),
        "the first query after the tick finds its hit"
    );
    assert!(!idx.lane_degraded(), "the keyword lane is complete");
}

/// #14094: with the query-idle window off, the tick drops text and BM25 data.
///
/// Why: with no 12 h rule, this tick is the only idle reclaim.
/// What: the same index as the window-on test, one tick at window `0`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn query_idle_window_off_drops_text_and_bm25_past_the_scaled_window() {
    let dir = tempfile::tempdir().unwrap();
    let state = SearchAppState::new(IndexRegistry::new());
    let before = register_index_idle_2h(&state, dir.path(), "window-off").await;

    let evicted = run_idle_eviction_tick(&Arc::new(state.clone()), BASE_SECS_14094, 0).await;

    assert!(evicted > before, "BM25 documents count beside the chunks");
    assert_eq!(resident_chunks(&state, "window-off").await, 0);
    let h = state
        .registry
        .get(&IndexId::new("window-off".to_string()))
        .expect("registered");
    let idx = h.indexer.read().await;
    assert!(idx.corpus_evicted());
    assert_eq!(
        idx.reclaim_memory_now().await,
        0,
        "neither chunks nor BM25 documents are left to reclaim"
    );
}
