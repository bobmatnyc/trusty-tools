//! BM25 rebuilt off the query path after idle eviction (#10193).
//!
//! Why: a rehydrate held the BM25 write guard for its whole build, so a cold
//! query blocked behind it for as long as the build ran.
//! What: a query during a slowed BM25 build answers within the query wait,
//! flagged degraded — from the vector lane on a hybrid index, from the grep
//! fallback on a lexical-only one — whatever the build time, and the flag
//! clears at commit; the rebuilt index holds the pre-eviction doc set; a
//! write landing during the build survives the swap.
//! Test: this module.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::{CodeChunk, CodeIndexer, SearchQuery};
use super::Bm25BuildDelayArmed;
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::store::{UsearchStore, VectorStore};

/// Hybrid indexer: mock embedder, HNSW store and a durable redb corpus.
fn hybrid_indexer(redb_path: &std::path::Path) -> CodeIndexer {
    let dim = 32;
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(dim));
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(dim).expect("usearch new"));
    let mut idx = CodeIndexer::new("bm25-off-lock", "/tmp/bm25-off-lock")
        .with_memory_words()
        .with_components(embedder, store);
    idx.set_corpus_store(Arc::new(CorpusStore::open(redb_path).expect("open corpus")));
    idx
}

/// BM25-only indexer with a durable redb corpus.
fn corpus_indexer(redb_path: &std::path::Path) -> CodeIndexer {
    let mut idx =
        CodeIndexer::new("bm25-off-lock-lex", "/tmp/bm25-off-lock-lex").with_memory_words();
    idx.set_corpus_store(Arc::new(CorpusStore::open(redb_path).expect("open corpus")));
    idx
}

async fn evict_all(idx: &CodeIndexer) {
    tokio::time::sleep(Duration::from_millis(5)).await;
    idx.evict_bm25_entities_if_idle(Duration::from_nanos(1))
        .await;
    idx.evict_chunks_if_idle(Duration::from_nanos(1)).await;
    assert!(idx.corpus_evicted(), "precondition: the corpus is evicted");
}

/// Poll until the detached rehydrate has committed.
async fn wait_for_commit(idx: &CodeIndexer) {
    for _ in 0..500 {
        if !idx.corpus_evicted() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the rehydrate did not commit within 10 s");
}

/// Every chunk id BM25 returns for `term`.
async fn bm25_ids(idx: &CodeIndexer, term: &str) -> BTreeSet<String> {
    idx.bm25_search(term, 1_000, None)
        .await
        .expect("bm25_search")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

fn hybrid_query(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_string(),
        top_k: 5,
        expand_graph: false,
        compact: false,
        ..Default::default()
    }
}

/// #10193: a hybrid query that lands while the BM25 build runs answers within
/// the query wait from the vector lane, flagged degraded; the flag clears at
/// commit and the next query is lexical again.
#[tokio::test]
#[serial_test::serial]
async fn a_query_during_a_slow_bm25_build_answers_degraded_within_the_wait() {
    let dir = tempfile::tempdir().unwrap();
    let idx = Arc::new(hybrid_indexer(&dir.path().join("index.redb")));
    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");
    evict_all(&idx).await;
    let _slow = Bm25BuildDelayArmed::arm(&idx, Duration::from_millis(4_000));

    let started = Instant::now();
    let idx_q = Arc::clone(&idx);
    let answered = tokio::time::timeout(Duration::from_millis(3_500), async move {
        idx_q.search(&hybrid_query("authenticate")).await
    })
    .await;
    let elapsed = started.elapsed();
    let results = answered
        .expect("a query during the BM25 build must not wait out the build")
        .expect("search");
    assert!(
        elapsed < Duration::from_millis(2_000),
        "the query must answer within the short rehydrate wait, took {elapsed:?}"
    );
    assert!(
        !results.is_empty(),
        "the vector lane answers while BM25 rebuilds"
    );
    assert!(idx.lane_degraded(), "the answer must be flagged degraded");
    assert!(idx.corpus_evicted(), "the build is still running");

    wait_for_commit(&idx).await;
    assert!(!idx.lane_degraded(), "the commit clears the degraded flag");
    let warm = idx
        .search(&hybrid_query("authenticate"))
        .await
        .expect("search");
    assert!(!warm.is_empty());
    assert!(!idx.lane_degraded(), "a warm query is not degraded");
    assert!(
        !bm25_ids(&idx, "authenticate").await.is_empty(),
        "BM25 answers after the commit"
    );
}

/// #10193: the off-lock build publishes exactly the doc set BM25 held before
/// eviction — no document dropped or added by the swap.
#[tokio::test]
#[serial_test::serial]
async fn rehydrated_bm25_holds_the_pre_eviction_doc_set() {
    let dir = tempfile::tempdir().unwrap();
    let idx = corpus_indexer(&dir.path().join("index.redb"));
    let files: Vec<(String, String)> = (0..12)
        .map(|i| {
            (
                format!("src/m{i:02}.rs"),
                format!("fn m{i:02}() {{ /* doc_set_probe */ }}"),
            )
        })
        .collect();
    idx.index_files_batch(&files).await.expect("index batch");
    let before = bm25_ids(&idx, "doc_set_probe").await;
    let durable = idx.corpus_store().unwrap().chunk_count().unwrap();
    assert_eq!(
        before.len(),
        durable,
        "precondition: every chunk is in BM25"
    );
    let len_before = idx.bm25.read().await.len();

    evict_all(&idx).await;
    assert_eq!(idx.bm25.read().await.len(), 0);
    drop(idx.begin_corpus_rehydrate());
    wait_for_commit(&idx).await;

    assert_eq!(
        bm25_ids(&idx, "doc_set_probe").await,
        before,
        "the rebuilt BM25 must hold the pre-eviction doc set"
    );
    assert_eq!(idx.bm25.read().await.len(), len_before);
    assert!(!idx.bm25_entities_evicted.load(Ordering::Relaxed));
}

/// #10193: a write that reaches the live BM25 index while the off-lock build
/// runs is kept — the commit merges instead of swapping it away.
#[tokio::test]
#[serial_test::serial]
async fn a_write_landing_during_the_bm25_build_survives_the_swap() {
    let dir = tempfile::tempdir().unwrap();
    let idx = corpus_indexer(&dir.path().join("index.redb"));
    idx.index_files_batch(&[("src/auth.rs".into(), "fn authenticate() {}".into())])
        .await
        .expect("index batch");
    evict_all(&idx).await;
    let slow = Bm25BuildDelayArmed::arm(&idx, Duration::from_millis(600));
    drop(idx.begin_corpus_rehydrate());
    tokio::time::sleep(Duration::from_millis(150)).await;
    idx.bm25
        .write()
        .await
        .upsert_document("src/late.rs:1:1", "late_writer_term");
    wait_for_commit(&idx).await;
    drop(slow);

    assert!(
        bm25_ids(&idx, "late_writer_term")
            .await
            .contains("src/late.rs:1:1"),
        "a write landing during the build must survive the commit"
    );
    assert!(
        !bm25_ids(&idx, "authenticate").await.is_empty(),
        "the rehydrated documents are present too"
    );
}

/// A lexical-only, fully evicted indexer over two files.
async fn evicted_lexical_indexer(dir: &std::path::Path) -> Arc<CodeIndexer> {
    let idx = Arc::new(corpus_indexer(&dir.join("index.redb")));
    idx.index_files_batch(&[
        ("src/auth.rs".into(), "fn authenticate() {}".into()),
        ("src/token.rs".into(), "fn verify_token() {}".into()),
    ])
    .await
    .expect("index batch");
    evict_all(&idx).await;
    idx
}

/// One query against `idx`, bounded well past the build delays under test.
async fn timed_query(idx: &Arc<CodeIndexer>, text: &str) -> (Vec<CodeChunk>, Duration) {
    let started = Instant::now();
    let idx_q = Arc::clone(idx);
    let query = hybrid_query(text);
    let answered = tokio::time::timeout(Duration::from_millis(8_000), async move {
        idx_q.search(&query).await
    })
    .await;
    let elapsed = started.elapsed();
    let results = answered
        .expect("a query during the BM25 build must not wait out the build")
        .expect("search");
    (results, elapsed)
}

/// #10193: on a lexical-only index there is no vector lane to answer while
/// BM25 rebuilds, so the grep fallback must answer within the query wait,
/// flagged degraded — not an empty page.
#[tokio::test]
#[serial_test::serial]
async fn a_lexical_only_query_during_a_slow_bm25_build_answers_from_grep_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let idx = evicted_lexical_indexer(dir.path()).await;
    let slow = Bm25BuildDelayArmed::arm(&idx, Duration::from_millis(4_000));

    let (results, elapsed) = timed_query(&idx, "authenticate").await;
    assert!(
        elapsed < Duration::from_millis(2_000),
        "the query must answer within the short rehydrate wait, took {elapsed:?}"
    );
    assert!(idx.corpus_evicted(), "the BM25 build is still running");
    assert!(
        results.iter().any(|c| c.file.ends_with("src/auth.rs")),
        "the grep fallback must answer while BM25 rebuilds, got {:?}",
        results.iter().map(|c| &c.id).collect::<Vec<_>>()
    );
    assert!(idx.lane_degraded(), "the answer must be flagged degraded");

    wait_for_commit(&idx).await;
    drop(slow);
    assert!(!idx.lane_degraded(), "the commit clears the degraded flag");
    assert!(
        !bm25_ids(&idx, "authenticate").await.is_empty(),
        "BM25 answers after the commit"
    );
}

/// #10193 criterion 4: the query's latency is set by the query wait, not by
/// the BM25 build — a 0.5 s and a 4 s build both answer within the bound.
#[tokio::test]
#[serial_test::serial]
async fn query_latency_during_a_bm25_build_does_not_grow_with_the_build_time() {
    let bound = Duration::from_millis(super::query_wait::QUERY_REHYDRATE_WAIT_MS)
        + Duration::from_millis(1_500);
    let mut latencies = Vec::new();
    for delay_ms in [500_u64, 4_000] {
        let dir = tempfile::tempdir().unwrap();
        let idx = evicted_lexical_indexer(dir.path()).await;
        let slow = Bm25BuildDelayArmed::arm(&idx, Duration::from_millis(delay_ms));
        let (_results, elapsed) = timed_query(&idx, "authenticate").await;
        assert!(
            elapsed < bound,
            "a {delay_ms} ms BM25 build must not set the query latency: took {elapsed:?}, \
             bound {bound:?}"
        );
        latencies.push((delay_ms, elapsed));
        wait_for_commit(&idx).await;
        drop(slow);
    }
    let (_, fast) = latencies[0];
    let (_, slow) = latencies[1];
    assert!(
        slow < fast + Duration::from_millis(1_000),
        "an eightfold longer build must not lengthen the query: {latencies:?}"
    );
}

/// #10193 fail-open check: a panic in the BM25 build, after the chunk map is
/// published, leaves the chunks live and BM25 evicted with a read fault
/// recorded and the gate clear; the next query rehydrates and commits.
#[tokio::test]
#[serial_test::serial]
async fn a_panic_in_the_bm25_build_leaves_the_chunks_live_and_the_next_query_rehydrates() {
    let dir = tempfile::tempdir().unwrap();
    let idx = evicted_lexical_indexer(dir.path()).await;
    let armed = Bm25BuildDelayArmed::arm_panic(&idx);
    drop(idx.begin_corpus_rehydrate());
    let gate_clear = || {
        idx.rehydrate_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    };
    for _ in 0..250 {
        if gate_clear() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(
        gate_clear(),
        "the gate must clear after a build-phase panic"
    );
    let durable = idx.corpus_store().unwrap().chunk_count().unwrap();
    assert_eq!(
        idx.chunks.read().await.len(),
        durable,
        "the chunk map published before the build stays full"
    );
    assert!(!idx.chunks_evicted.load(Ordering::Relaxed));
    assert!(idx.corpus_evicted(), "BM25 never committed");
    assert!(idx.bm25_entities_evicted.load(Ordering::Relaxed));
    assert!(idx.bm25.read().await.is_empty());
    assert!(
        idx.corpus_read_fault.detail().is_some(),
        "the panicked build must record a read fault"
    );

    drop(armed);
    let results = idx
        .search(&hybrid_query("authenticate"))
        .await
        .expect("the next query rehydrates and answers");
    wait_for_commit(&idx).await;
    assert!(!results.is_empty());
    assert!(
        idx.corpus_read_fault.detail().is_none(),
        "the commit clears the fault"
    );
    assert!(!bm25_ids(&idx, "authenticate").await.is_empty());
}
