//! Detached, deduplicated corpus-rehydrate tests (issue #3683 slice 1,
//! #3684).
//!
//! Why: split out of `tests_idle_evict.rs` to keep that file under the
//! 500-SLOC production cap (`tests_idle_evict.rs`'s basename doesn't match
//! the line-cap script's test-file naming patterns, so it is — somewhat
//! surprisingly — classified as a production file; this file's name ends in
//! `_tests.rs`, which does match, giving it the 1500-SLOC test-file budget
//! instead). Same rationale as `search/lanes_tests.rs`'s own split.
//! What: `detached_rehydrate_survives_caller_cancellation` (the core
//! regression test — a query-timeout-style cancellation of the caller's
//! future must never discard the rehydrate's completed work),
//! `rehydrate_dedupes_concurrent_callers_onto_one_scan`, and
//! `rehydrate_is_deterministic_across_repeated_cycles_over_cap` (issue
//! #3684's determinism guarantee). Also the code-critic review findings
//! (issue #3683): `rehydrate_gate_clears_after_a_panic_before_the_chunk_publish`
//! (finding 1), `rehydrate_commit_skips_flag_clear_when_evict_races_it` +
//! `rehydrate_commit_survives_evict_racing_the_generation_critical_section`
//! (finding 2, the latter round-3's remaining HIGH), and
//! `lane_degraded_flag_sets_on_exhausted_retries_and_clears_on_rehydrate` /
//! `lane_degraded_stays_false_for_a_genuinely_empty_corpus` (findings 3+5).
//! Test: this module.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use super::test_engines::{on_both, TestEngine};
use super::{CodeIndexer, SearchQuery};
use crate::core::corpus::CorpusStore;

/// Indexer with a durable redb corpus but no embedder/store (BM25-only;
/// mirrors `tests_idle_evict::make_indexer_with_corpus` /
/// `search::lanes_tests::make_indexer_with_corpus` — duplicated per that
/// same sibling-test-file convention rather than exposed cross-file).
fn make_indexer_with_corpus(redb_path: &std::path::Path) -> CodeIndexer {
    let mut idx = CodeIndexer::new("rehydrate-test", "/tmp/rehydrate-test").with_memory_words();
    let store = CorpusStore::open(redb_path).expect("open corpus store");
    idx.set_corpus_store(Arc::new(store));
    idx
}

/// Switches every slowed-down rehydrate off when a test ends, also by a panic.
///
/// Why (#14194): the hooks and `TRUSTY_REHYDRATE_WAIT_MS` are process-wide. A
/// test that failed before its own reset slowed every later rehydrate of the
/// run by 600 ms. That fits `rehydrate_dedupes_concurrent_callers_onto_one_scan`,
/// which failed in a full run and passed 10 of 10 times alone. It is not the
/// cause for `a_search_answers_the_same_with_during_and_without_warming`, which
/// failed 10 of 10 times alone: its file was missing on disk.
/// What: made before the first hook is set; its drop zeroes all three delays
/// and restores the variable. Callers are `#[serial]`.
/// Test: `a_failing_test_leaves_no_hook_behind`.
struct HooksOff(Option<std::ffi::OsString>);

impl HooksOff {
    fn at_end() -> Self {
        Self(std::env::var_os("TRUSTY_REHYDRATE_WAIT_MS"))
    }
}

impl Drop for HooksOff {
    fn drop(&mut self) {
        for hook in [
            &super::idle_evict::TEST_REHYDRATE_DELAY_MS,
            &super::idle_evict::TEST_DELAY_BEFORE_COMMIT_MS,
            &super::idle_evict::TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS,
        ] {
            hook.store(0, Ordering::Relaxed);
        }
        // SAFETY: every caller is `#[serial_test::serial]`.
        match self.0.take() {
            Some(v) => unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", v) },
            None => unsafe { std::env::remove_var("TRUSTY_REHYDRATE_WAIT_MS") },
        }
    }
}

/// Why: see [`HooksOff`]. Test: this test.
#[test]
#[serial_test::serial]
fn a_failing_test_leaves_no_hook_behind() {
    use super::idle_evict::{
        TEST_DELAY_BEFORE_COMMIT_MS, TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS,
        TEST_REHYDRATE_DELAY_MS,
    };
    let before = std::env::var_os("TRUSTY_REHYDRATE_WAIT_MS");
    let failed = std::panic::catch_unwind(|| {
        let _hooks = HooksOff::at_end();
        TEST_REHYDRATE_DELAY_MS.store(1, Ordering::Relaxed);
        TEST_DELAY_BEFORE_COMMIT_MS.store(1, Ordering::Relaxed);
        TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS.store(1, Ordering::Relaxed);
        unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "5") };
        panic!("as a failed assertion does");
    });
    assert!(failed.is_err());
    assert_eq!(TEST_REHYDRATE_DELAY_MS.load(Ordering::Relaxed), 0);
    assert_eq!(TEST_DELAY_BEFORE_COMMIT_MS.load(Ordering::Relaxed), 0);
    let held = TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS.load(Ordering::Relaxed);
    assert_eq!(held, 0);
    assert_eq!(std::env::var_os("TRUSTY_REHYDRATE_WAIT_MS"), before);
}

// ── Issue #3683 slice 1: detached, deduplicated rehydrate ─────────────────

/// The CORE regression test for issue #3683: a query-timeout-style
/// cancellation of the CALLER's future must never discard the rehydrate's
/// completed work.
///
/// Reproduces the exact production livelock shape: wrap the query in an
/// OUTER `tokio::time::timeout` — mirroring
/// `service::query_timeout::with_query_deadline`, which cancels
/// (drops) the whole query future on expiry — shorter than an artificially
/// slowed rehydrate scan (standing in for the production 27-40s NFS scan on
/// a 315K-chunk index). Asserts the query itself times out (simulating the
/// 408), then proves the detached rehydrate task survived that cancellation:
/// both `*_evicted` flags clear and the chunk map + BM25 populate strictly
/// AFTER the caller's timeout fired, and a second, immediate query hits
/// already-warm data with no re-scan.
#[tokio::test]
#[serial_test::serial]
async fn detached_rehydrate_survives_caller_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = Arc::new(make_indexer_with_corpus(&redb_path));

    idx.index_files_batch(&[
        (
            "src/auth.rs".into(),
            "pub struct MyType { x: u32 }\nfn authenticate() {}".into(),
        ),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(idx.chunks_evicted.load(Ordering::Relaxed));
    assert_eq!(idx.bm25.read().await.len(), 0);

    // Simulate the production NFS scan with a short, test-scale delay — long
    // enough to still be running past the caller's own much shorter timeout.
    let _hooks = HooksOff::at_end(); // #14194
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(300, Ordering::Relaxed);

    // Mirror `with_query_deadline`: wrap the WHOLE query in an outer timeout
    // that cancels (drops) the handler future on expiry — this is exactly
    // what discarded the rehydrate's work before this fix. Goes through the
    // fully public `search()` entry point (not the private `bm25_search`
    // lane directly) so this reproduces the real HTTP query path; BM25 has
    // non-empty hits here so `grep_fallback_search` never fires and doesn't
    // muddy the BM25-specific assertions below.
    let q = SearchQuery {
        text: "authenticate".to_string(),
        top_k: 5,
        expand_graph: false,
        compact: false,
        ..Default::default()
    };
    let idx_bg = Arc::clone(&idx);
    let q_bg = q.clone();
    let outer = tokio::time::timeout(Duration::from_millis(50), async move {
        idx_bg.search(&q_bg).await
    })
    .await;
    assert!(
        outer.is_err(),
        "the caller must time out (simulates the query-timeout middleware's 408), \
         not wait out the full artificial rehydrate delay"
    );

    // Give the detached task enough real wall-clock time to actually finish
    // (it sleeps ~300ms plus real scan overhead; the caller gave up at 50ms).
    tokio::time::sleep(Duration::from_millis(700)).await;

    assert!(
        !idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "the detached rehydrate must clear bm25_entities_evicted AFTER the timed-out \
         caller returned — proving it survived cancellation (issue #3683 core fix)"
    );
    assert!(
        !idx.chunks_evicted.load(Ordering::Relaxed),
        "the detached rehydrate must also clear chunks_evicted (consolidated scan)"
    );
    assert!(
        idx.bm25.read().await.len() >= 2,
        "BM25 must be repopulated by the detached task despite the caller's cancellation"
    );
    assert!(
        idx.in_memory_chunk_count().await >= 2,
        "the chunk map must also be repopulated by the SAME consolidated scan"
    );

    // A second, immediate query must hit already-warm data with NO re-scan.
    // Reset the artificial delay first so a genuine re-scan (a regression)
    // would be slow and provably caught, not accidentally fast.
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(0, Ordering::Relaxed);
    let start = std::time::Instant::now();
    let results = idx
        .search(&q)
        .await
        .expect("search must succeed on warm data");
    assert!(!results.is_empty(), "expected a warm-data hit");
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "a query against already-rehydrated data must not re-scan; took {:?}",
        start.elapsed()
    );
}

/// Issue #3683 slice 1: concurrent callers must dedupe onto ONE detached
/// scan rather than each independently re-triggering their own rehydrate.
///
/// Why a counter: the `cfg(test)` per-indexer scan count in `idle_evict`
/// records every scan the blocking task starts, so 5 callers racing a slow
/// rehydrate must leave it at exactly 1. No wall-clock bound decides the result.
#[tokio::test]
#[serial_test::serial]
async fn rehydrate_dedupes_concurrent_callers_onto_one_scan() {
    on_both(rehydrate_dedupes_concurrent_callers_onto_one_scan_on).await;
}

async fn rehydrate_dedupes_concurrent_callers_onto_one_scan_on(on: TestEngine) {
    // #14194: the word files are built here, because a query never waits for
    // that. This test is about the rehydrate alone.
    let idx = CodeIndexer::new("rehydrate-dedupe", "/tmp/rehydrate-dedupe");
    let idx = Arc::new(on.indexer(idx).await);

    idx.index_files_batch(&[("src/auth.rs".into(), "fn authenticate() {}".into())])
        .await
        .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;

    let _hooks = HooksOff::at_end(); // #14194
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(200, Ordering::Relaxed);

    let q = SearchQuery {
        text: "authenticate".to_string(),
        top_k: 5,
        expand_graph: false,
        compact: false,
        ..Default::default()
    };
    let scans = super::idle_evict::RehydrateScanCounter::arm(&idx);
    assert_eq!(
        scans.count(),
        0,
        "no rehydrate scan may have run before the concurrent callers start"
    );
    let mut tasks = Vec::new();
    for _ in 0..5 {
        let idx_bg = Arc::clone(&idx);
        let q_bg = q.clone();
        tasks.push(tokio::spawn(async move { idx_bg.search(&q_bg).await }));
    }
    for t in tasks {
        let r = t.await.expect("task panicked").expect("search errored");
        assert!(!r.is_empty(), "every caller must see the rehydrated hit");
    }
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(0, Ordering::Relaxed);

    // #10015: count the scans instead of timing them; elapsed time flaked on a loaded runner.
    assert_eq!(
        scans.count(),
        1,
        "5 concurrent callers must dedupe onto exactly one scan, not each re-trigger their own"
    );
}

/// #14194: what the test above got when it failed with Tantivy: the word files
/// were still being built and the shortened rehydrate wait ended before the
/// slowed scan, so no lane could answer.
///
/// Why: such an empty page must not pass for "nothing matches".
/// What: the same state on purpose. The page is empty and the outcome says the
/// word lane is missing; once both are done the hit is back, without the flag.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_empty_page_while_the_word_files_are_built_is_reported() {
    use crate::core::lexical::{hold_rebuilds, LaneState, LexicalLane};
    let dir = tempfile::tempdir().unwrap();
    let words = LexicalLane::new("rehydrate-words-14194", dir.path().join("lexical"));
    let idx = make_indexer_with_corpus(&dir.path().join("index.redb")).with_lexical_lane(words);
    idx.index_files_batch(&[("src/auth.rs".into(), "fn authenticate() {}".into())])
        .await
        .expect("index batch");
    let lane = Arc::clone(idx.lexical_lane().expect("a word index"));
    lane.settled().await.expect("built");
    assert!(idx.reclaim_memory_now().await > 0, "setup: evicted");

    let queue = tokio::task::spawn_blocking(hold_rebuilds).await.unwrap();
    lane.rebuild_now();
    while lane.state() != LaneState::Rebuilding {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let hooks = HooksOff::at_end();
    // SAFETY: this test is `#[serial]`.
    unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "5") };
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(200, Ordering::Relaxed);
    let q = SearchQuery {
        text: "authenticate".to_string(),
        top_k: 5,
        expand_graph: false,
        ..Default::default()
    };
    let without = idx.search_with_outcome(&q).await.expect("search");
    drop(hooks);
    drop(queue);
    assert!(without.results.is_empty(), "{:?}", without.results);
    assert!(without.word_lane_degraded, "an empty page must say why");

    lane.settled().await.expect("rebuilt");
    let whole = idx.search_with_outcome(&q).await.expect("search");
    assert!(!whole.results.is_empty(), "the hit is back");
    assert!(!whole.word_lane_degraded);
}

/// Issue #3684: rehydrating the same over-cap BM25 corpus twice — via two
/// separate evict/rehydrate cycles — must yield the IDENTICAL searchable doc
/// set both times, and that set must be the sorted-by-id prefix, not
/// whatever redb's B-tree iteration order happens to produce.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn rehydrate_is_deterministic_across_repeated_cycles_over_cap() {
    // #6369: the cap arrives from the child's spawn environment. Setting it
    // in-process pinned a BM25 corpus cap of 5 across the whole test binary,
    // and `#[serial]` did not fence the tests that suffered for it — a
    // concurrent `path_filter_search::test_path_prefix_filter_recovers_bm25_\
    // match_beyond_want` lost 11 of its 16 documents and searched an empty
    // result set.
    if !crate::service::test_isolation::run_isolated(
        "core::indexer::rehydrate_tests::rehydrate_is_deterministic_across_repeated_cycles_over_cap",
        &[("TRUSTY_BM25_CORPUS_CAP", "5")],
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = make_indexer_with_corpus(&redb_path);

    // 10 tiny one-function files sharing a common lexical probe term so a
    // single BM25 query can enumerate every SURVIVING doc id directly,
    // rather than needing a doc-id-enumeration API on `Bm25Index`.
    let files: Vec<(String, String)> = (0..10)
        .map(|i| {
            (
                format!("src/f{i:02}.rs"),
                format!("fn f{i:02}() {{ /* shared_probe_term */ }}"),
            )
        })
        .collect();
    idx.index_files_batch(&files).await.expect("index batch");
    let total_chunks = idx.corpus_store().unwrap().chunk_count().unwrap();
    assert!(
        total_chunks >= 8,
        "expected close to one chunk per file, got {total_chunks}"
    );

    async fn wait_for_rehydrate(idx: &CodeIndexer) {
        idx.ensure_bm25_entities_loaded().await;
        for _ in 0..100 {
            if !idx.bm25_entities_evicted.load(Ordering::Relaxed) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("rehydrate did not complete in time");
    }

    // Calls the BM25 lane directly (`bm25_search`, `pub(crate)`) rather than
    // the full `search()` pipeline — `search()` also runs
    // `grep_fallback_search` as an unconditional third RRF lane for
    // `Definition`-classified queries (issue #75), which scans the
    // (uncapped) in-memory chunk map and would leak every chunk id into the
    // fused result regardless of the BM25 cap, defeating this test's whole
    // premise.
    async fn surviving_bm25_ids(idx: &CodeIndexer) -> std::collections::BTreeSet<String> {
        idx.bm25_search("shared_probe_term", 50, None)
            .await
            .expect("bm25_search")
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    // Cycle 1: evict, rehydrate, record the surviving set.
    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    wait_for_rehydrate(&idx).await;
    let ids_first = surviving_bm25_ids(&idx).await;
    assert_eq!(
        ids_first.len(),
        5,
        "the cap must still apply to a rehydrated corpus; got {ids_first:?}"
    );

    // Cycle 2: evict + rehydrate again.
    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    wait_for_rehydrate(&idx).await;
    let ids_second = surviving_bm25_ids(&idx).await;

    assert_eq!(
        ids_first, ids_second,
        "the surviving BM25 subset must be IDENTICAL across repeated evict/rehydrate \
         cycles over the cap (issue #3684)"
    );

    // And it must be the sorted-by-id PREFIX of the full corpus, not an
    // arbitrary redb-iteration-order subset.
    let mut all_ids: Vec<String> = idx
        .corpus_store()
        .unwrap()
        .load_all_chunks()
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    all_ids.sort();
    let expected_prefix: std::collections::BTreeSet<String> = all_ids.into_iter().take(5).collect();
    assert_eq!(
        ids_first, expected_prefix,
        "the surviving subset must be the sorted-by-id prefix, not an arbitrary \
         redb-iteration-order subset (issue #3684)"
    );
}

// ── Code-critic review round 2 (issue #3683): panic safety + evict race ───

/// Finding 1 (HIGH): a panic in the detached rehydrate task must NOT
/// permanently wedge `rehydrate_inflight` — the `RehydrateGateClearOnDrop`
/// guard must clear it regardless, and a SUBSEQUENT caller must get a fresh,
/// successful rehydrate attempt, not be denied forever. The injection point
/// is right after the scan, before the #10193 chunk publish; the build-phase
/// panic after the publish is
/// `a_panic_in_the_bm25_build_leaves_the_chunks_live_and_the_next_query_rehydrates`.
#[tokio::test]
#[serial_test::serial]
async fn rehydrate_gate_clears_after_a_panic_before_the_chunk_publish() {
    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = make_indexer_with_corpus(&redb_path);

    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(idx.chunks_evicted.load(Ordering::Relaxed));

    // Inject a panic right after the scan completes — before the chunk
    // publish, after `RehydrateGateClearOnDrop` is already live.
    let armed = super::idle_evict::CommitPhasePanicArmed::arm(&idx);

    // `ensure_bm25_entities_loaded` becomes the leader, spawns the detached
    // task (which will panic), and waits up to its own bounded budget. The
    // panic doesn't propagate to this caller — tokio catches it at the
    // spawned task's boundary — so this call returns normally.
    idx.ensure_bm25_entities_loaded().await;

    // Give the panicking task's unwind (and the guard's Drop) a moment to
    // actually finish running on the runtime.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The rehydrate never reached its commit, so the flags must still be
    // set — this is not itself the bug under test, just a sanity check that
    // the panic really did fire before any flag-clear.
    assert!(
        idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a panicked rehydrate must not have cleared bm25_entities_evicted"
    );
    assert!(
        idx.chunks_evicted.load(Ordering::Relaxed),
        "a panicked rehydrate must not have cleared chunks_evicted"
    );

    // The load-bearing assertion: the gate itself must be clear (`None`),
    // not wedged at `Some(dead_notify)` — proving `RehydrateGateClearOnDrop`
    // fired despite the panic (issue #3683 finding 1).
    assert!(
        idx.rehydrate_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "the rehydrate gate must clear even when the commit phase panics — a wedged \
         gate here would deny this index rehydration for the rest of the process's \
         lifetime (issue #3683 finding 1, the #3659/#3666 round-2 bug recurring)"
    );

    // A NEXT caller must get a fresh, successful attempt — not be denied
    // forever by a stale wedge.
    drop(armed);
    idx.ensure_bm25_entities_loaded().await;
    assert!(
        !idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a fresh caller after the panic must successfully rehydrate, not be denied \
         forever by a wedged gate"
    );
    assert!(
        idx.bm25.read().await.len() >= 2,
        "the fresh rehydrate must actually repopulate BM25"
    );
}

/// Evict both lanes of a freshly indexed two-file indexer.
async fn indexed_and_evicted(redb_path: &std::path::Path) -> CodeIndexer {
    let idx = make_indexer_with_corpus(redb_path);
    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");
    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    idx
}

/// #9513: the commit-phase panic injection must reach only the indexer that
/// armed it. While indexer A is armed, an unarmed indexer B rehydrating in the
/// same process (the shape of `warm::tests::warm_corpus_rehydrates_an_evicted_index`
/// running beside the panic test) must complete normally.
#[tokio::test]
#[serial_test::serial]
async fn commit_phase_panic_injection_reaches_only_the_armed_indexer() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let armed = indexed_and_evicted(&dir_a.path().join("index.redb")).await;
    let unarmed = indexed_and_evicted(&dir_b.path().join("index.redb")).await;

    let guard = super::idle_evict::CommitPhasePanicArmed::arm(&armed);

    unarmed.ensure_bm25_entities_loaded().await;
    let unarmed_rehydrated = !unarmed.bm25_entities_evicted.load(Ordering::Relaxed);

    armed.ensure_bm25_entities_loaded().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let armed_still_evicted = armed.bm25_entities_evicted.load(Ordering::Relaxed);

    drop(guard);

    assert!(
        unarmed_rehydrated,
        "an indexer that never armed the commit-phase panic must rehydrate \
         normally while another indexer has it armed (#9513)"
    );
    assert!(
        armed_still_evicted,
        "the armed indexer's rehydrate must still hit the injected panic"
    );
}

/// Finding 2 (HIGH): a concurrent evict/reclaim landing mid-rehydrate must
/// invalidate the rehydrate's pending commit instead of being silently
/// overwritten. Uses `TEST_DELAY_BEFORE_COMMIT_MS` to force a deterministic
/// window between the rehydrate's Phase 1-3 writes (which make `bm25`
/// non-empty again, and therefore genuinely evictable) and its
/// generation-gated commit check.
#[tokio::test]
#[serial_test::serial]
async fn rehydrate_commit_skips_flag_clear_when_evict_races_it() {
    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = Arc::new(make_indexer_with_corpus(&redb_path));

    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(idx.chunks_evicted.load(Ordering::Relaxed));

    // Pause the detached task right after it publishes fresh data (Phase
    // 1-3) but before it reads `rehydrate_generation` for its commit check.
    let _hooks = HooksOff::at_end(); // #14194
    super::idle_evict::TEST_DELAY_BEFORE_COMMIT_MS.store(300, Ordering::Relaxed);

    let idx_bg = Arc::clone(&idx);
    let rehydrate_task = tokio::spawn(async move { idx_bg.ensure_bm25_entities_loaded().await });

    // Let the detached task run its (fast, tiny-corpus) scan and Phase 1-3
    // writes, landing it inside the injected delay with `bm25` freshly
    // non-empty again.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !idx.bm25.read().await.is_empty(),
        "precondition: Phase 1 must have already repopulated BM25 by now"
    );

    // The race: evict again WHILE the rehydrate is paused before its commit
    // check. `bm25`/`chunks` are non-empty (just written), so this is a
    // genuine clear — it bumps `rehydrate_generation` and re-sets both
    // `*_evicted` flags to `true`.
    let evicted_bm25 = idx
        .evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    let evicted_chunks = idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(
        evicted_bm25 > 0,
        "the racing evict must have found live BM25 docs to clear"
    );
    assert!(
        evicted_chunks > 0,
        "the racing evict must have found live chunks to clear"
    );

    // Let the paused rehydrate task finish its delay and run its commit
    // check.
    rehydrate_task.await.expect("rehydrate task panicked");
    super::idle_evict::TEST_DELAY_BEFORE_COMMIT_MS.store(0, Ordering::Relaxed);

    // The load-bearing assertion: the STALE rehydrate must NOT have
    // overwritten the racing evict's `*_evicted = true` back to `false`.
    assert!(
        idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a rehydrate whose commit races a concurrent evict must NOT clear \
         bm25_entities_evicted — doing so would silently undo the newer eviction \
         (issue #3683 finding 2)"
    );
    assert!(
        idx.chunks_evicted.load(Ordering::Relaxed),
        "a rehydrate whose commit races a concurrent evict must NOT clear \
         chunks_evicted (issue #3683 finding 2)"
    );

    // Self-heals: a subsequent, un-raced rehydrate still succeeds normally.
    idx.ensure_bm25_entities_loaded().await;
    assert!(
        !idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a later, un-raced rehydrate must still succeed and clear the flag"
    );
    assert!(idx.bm25.read().await.len() >= 2);
}

/// Round-3 code-critic review (issue #3683, the remaining HIGH after finding
/// 2's fix): a race landing STRICTLY BETWEEN the commit's generation load
/// and its flag-stores must not be possible.
///
/// Unlike `rehydrate_commit_skips_flag_clear_when_evict_races_it` above
/// (which pins a race landing BEFORE the generation read, via
/// `TEST_DELAY_BEFORE_COMMIT_MS`), this uses
/// `TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS` to hold
/// `rehydrate_generation`'s lock itself across an injected delay, placed
/// strictly between the read and the conditional stores — the exact window
/// the round-3 finding identified as uncovered. Requires a real multi-thread
/// runtime so the concurrently-spawned evict call can genuinely contend for
/// the same lock on a different OS thread instead of merely running later
/// by cooperative single-thread scheduling (which would prove nothing about
/// the lock actually excluding it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn rehydrate_commit_survives_evict_racing_the_generation_critical_section() {
    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = Arc::new(make_indexer_with_corpus(&redb_path));

    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(idx.chunks_evicted.load(Ordering::Relaxed));

    // Hold `rehydrate_generation`'s mutex across a synchronous sleep,
    // strictly between the commit's generation load and its flag-stores.
    let _hooks = HooksOff::at_end(); // #14194
    super::idle_evict::TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS.store(300, Ordering::Relaxed);

    let idx_bg = Arc::clone(&idx);
    let rehydrate_task = tokio::spawn(async move { idx_bg.ensure_bm25_entities_loaded().await });

    // Give the detached task time to finish its (fast, tiny-corpus) scan and
    // Phase 1-3 writes, and land inside the injected critical-section delay
    // — i.e. it now holds `rehydrate_generation`'s lock, mid-sleep.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !idx.bm25.read().await.is_empty(),
        "precondition: Phase 1 must have already repopulated BM25 by now"
    );

    // The race: attempt a concurrent evict WHILE the commit holds the
    // generation lock mid-sleep, on its OWN spawned task so it can actually
    // contend on a second OS thread rather than running after this test
    // task's own await point. On the pre-round-3 code (a bare atomic load
    // then separate stores, no shared lock) this evict's bump-and-set could
    // land in the gap and get silently clobbered by the commit's
    // `store(false)`. On the fixed code this call must BLOCK on
    // `rehydrate_generation.lock()` until the commit's critical section
    // finishes and releases it.
    let idx_evict = Arc::clone(&idx);
    let evict_task = tokio::spawn(async move {
        let evicted_bm25 = idx_evict
            .evict_bm25_entities_if_idle(Duration::from_nanos(1))
            .await;
        let evicted_chunks = idx_evict
            .evict_chunks_if_idle(Duration::from_nanos(1))
            .await;
        (evicted_bm25, evicted_chunks)
    });

    rehydrate_task.await.expect("rehydrate task panicked");
    let (evicted_bm25, evicted_chunks) = evict_task.await.expect("evict task panicked");
    super::idle_evict::TEST_DELAY_IN_GENERATION_CRITICAL_SECTION_MS.store(0, Ordering::Relaxed);

    assert!(
        evicted_bm25 > 0,
        "the racing evict must have found live BM25 docs to clear — it runs \
         to completion strictly after the commit's critical section, not \
         starved or erroring out"
    );
    assert!(
        evicted_chunks > 0,
        "the racing evict must have found live chunks to clear"
    );

    // The load-bearing assertion: the evict — which can only have actually
    // cleared non-empty structures (asserted above) strictly AFTER the
    // commit released the generation lock — must be the state that
    // survives. If the pre-round-3 load-then-store gap still existed, this
    // evict's bump-and-set could interleave with the commit's
    // read-then-store and get silently clobbered back to `false`.
    assert!(
        idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a concurrent evict racing the commit's generation critical section \
         must never be silently clobbered back to false (issue #3683 \
         round-3 review, the remaining HIGH)"
    );
    assert!(
        idx.chunks_evicted.load(Ordering::Relaxed),
        "same invariant for chunks_evicted"
    );

    // Self-heals: a subsequent, un-raced rehydrate still succeeds normally.
    idx.ensure_bm25_entities_loaded().await;
    assert!(
        !idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "a later, un-raced rehydrate must still succeed and clear the flag"
    );
    assert!(idx.bm25.read().await.len() >= 2);
}

/// Finding 3 (HIGH) + finding 5 (MEDIUM): when `bm25_search` exhausts its
/// bounded retries because the detached rehydrate hasn't converged yet,
/// `CodeIndexer::lane_degraded()` must flip `true` — the machine-readable
/// signal (also driving the `trusty_bm25_lane_degraded` gauge and the search
/// HTTP response's `meta.bm25_lane_degraded` field) that distinguishes this
/// from a genuinely empty result. Once the detached task actually commits,
/// the flag must self-clear (finding 5) WITHOUT needing a subsequent query to
/// notice — a stale `true` after real recovery would be exactly the kind of
/// silent-wrongness this issue is about.
///
/// Shrinks `TRUSTY_REHYDRATE_WAIT_MS` to a few milliseconds (restored after)
/// so the retry loop's bounded waits reliably expire well before the
/// artificially slowed scan (`TEST_REHYDRATE_DELAY_MS`) finishes, without the
/// test itself needing to run anywhere near the real ~27s default budget.
#[tokio::test]
#[serial_test::serial]
async fn lane_degraded_flag_sets_on_exhausted_retries_and_clears_on_rehydrate() {
    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = Arc::new(make_indexer_with_corpus(&redb_path));

    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(!idx.lane_degraded(), "must not start degraded");

    let _hooks = HooksOff::at_end(); // #14194
    let prev_wait_ms = std::env::var("TRUSTY_REHYDRATE_WAIT_MS").ok();
    // 5ms per bounded wait * 3 retries = 15ms total, far less than the
    // artificially slowed 150ms scan below — guarantees the retry loop
    // exhausts before the detached task's scan phase completes.
    unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "5") };
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(150, Ordering::Relaxed);

    let hits = idx
        .bm25_search("authenticate", 5, None)
        .await
        .expect("bm25_search");
    assert!(
        hits.is_empty(),
        "the lane must degrade to empty while the rehydrate is still mid-scan"
    );
    assert!(
        idx.lane_degraded(),
        "bm25_search exhausting its retries must set lane_degraded (issue #3683 finding 3)"
    );

    // Poll for the detached task's commit to land (mirrors `wait_for_rehydrate`
    // above, but on `lane_degraded` — the flag under test — instead of the
    // eviction flags).
    let mut cleared = false;
    for _ in 0..100 {
        if !idx.lane_degraded() {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        cleared,
        "lane_degraded must self-clear once the detached rehydrate actually commits \
         (issue #3683 finding 5) — it must not require a later query to notice"
    );
    assert!(
        !idx.bm25_entities_evicted.load(Ordering::Relaxed),
        "sanity: the rehydrate that cleared lane_degraded must have actually committed"
    );

    // A fresh query against the now-warm corpus must succeed and leave the
    // flag clear.
    let warm_hits = idx
        .bm25_search("authenticate", 5, None)
        .await
        .expect("bm25_search");
    assert!(!warm_hits.is_empty(), "expected a warm-data hit");
    assert!(
        !idx.lane_degraded(),
        "a warm query must not report degraded"
    );

    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(0, Ordering::Relaxed);
    match prev_wait_ms {
        Some(v) => unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", v) },
        None => unsafe { std::env::remove_var("TRUSTY_REHYDRATE_WAIT_MS") },
    }
}

// ── Finding 3 (issue #3683): observable degrade signal, genuine-empty side ─

/// A genuinely empty corpus (no eviction involved at all) must NEVER set
/// `lane_degraded` — only the retry-exhausted path may. Otherwise the flag
/// would be worthless as a "this isn't a real empty result" signal.
#[tokio::test]
#[serial_test::serial]
async fn lane_degraded_stays_false_for_a_genuinely_empty_corpus() {
    let idx = CodeIndexer::new("empty-test", "/tmp/empty-test");
    let q = SearchQuery {
        text: "nonexistent_term_xyz".to_string(),
        top_k: 5,
        expand_graph: false,
        compact: false,
        ..Default::default()
    };
    let results = idx.search(&q).await.expect("search must not error");
    assert!(results.is_empty());
    assert!(
        !idx.lane_degraded(),
        "a genuinely empty corpus must never set lane_degraded — only the \
         retry-exhausted cold-start/race path may (issue #3683 finding 3)"
    );
}

/// #7675: the exact-match lane's rehydrate-exhaustion arm owes the same
/// degraded signal its siblings already emit.
///
/// Why: `exact_match_lane` returned an empty `Vec` on exhaustion with no gauge,
/// no flag and no log — bit-for-bit what "the literal is absent from the corpus"
/// looks like. A caller could not tell a warming index from a genuine miss,
/// which is the fail-open shape `bm25_search` and `grep_fallback_search` already
/// close for their lanes (#3683 finding 3).
/// What: evicts the chunk map, slows the detached rehydrate past the lane's
/// bounded waits, and asserts the lane reports `degraded` AND flips the sticky
/// per-index flag the shared `trusty_bm25_lane_degraded` gauge tracks.
#[tokio::test]
#[serial_test::serial]
async fn exact_match_lane_degrades_observably_on_exhausted_retries() {
    use crate::core::indexer::search::exact::{extract_exact_literal, literal_regex};
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let redb_path = dir.path().join("index.redb");
    let idx = Arc::new(make_indexer_with_corpus(&redb_path));
    idx.index_files_batch(&[(
        "src/trust.rs".into(),
        "fn is_trusted(path: &str) -> bool { true }".into(),
    )])
    .await
    .expect("index batch");

    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.chunks_evicted.load(Ordering::Relaxed));
    assert!(!idx.lane_degraded(), "must not start degraded");

    let _hooks = HooksOff::at_end(); // #14194
    let prev_wait_ms = std::env::var("TRUSTY_REHYDRATE_WAIT_MS").ok();
    // Same budget arithmetic as the bm25 sibling above: a 5ms bounded wait
    // reliably expires before the artificially slowed 150ms scan finishes.
    unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", "5") };
    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(150, Ordering::Relaxed);

    let lit = extract_exact_literal("is_trusted").expect("identifier");
    let re = literal_regex(&lit).expect("regex");
    let lane = idx
        .exact_match_lane(
            &lit,
            &re,
            10,
            crate::core::indexer::SearchMode::All,
            None,
            None,
        )
        .await;

    assert!(
        lane.hits.is_empty(),
        "the lane cannot read a mid-rehydrate corpus"
    );
    assert!(
        lane.degraded,
        "an exhausted rehydrate must report degraded, not a literal that is absent (#7675)"
    );
    assert!(
        idx.lane_degraded(),
        "the exact lane must set the same sticky flag `bm25_search` sets (#3683 finding 3)"
    );

    super::idle_evict::TEST_REHYDRATE_DELAY_MS.store(0, Ordering::Relaxed);
    match prev_wait_ms {
        Some(v) => unsafe { std::env::set_var("TRUSTY_REHYDRATE_WAIT_MS", v) },
        None => unsafe { std::env::remove_var("TRUSTY_REHYDRATE_WAIT_MS") },
    }
}
