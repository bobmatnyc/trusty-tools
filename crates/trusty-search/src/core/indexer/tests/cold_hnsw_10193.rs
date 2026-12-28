//! #10193: a query on an idle or just loaded mmap-view index reads the
//! snapshot ahead once.
//!
//! Why: the first query after an hour idle traversed cold graph pages, one
//! random page fault per node. The prefault reads the file sequentially
//! beside the query embed instead.
//! What: an indexer whose store is a view of a saved snapshot, its idle
//! clock backdated past `HNSW_PREFAULT_IDLE_AFTER` or freshly stamped.
//! Test: the functions below.

use super::*;
use crate::core::indexer::hnsw_prefault::HNSW_PREFAULT_IDLE_AFTER;
use std::time::{Duration, Instant};

const DIM: usize = 8;

/// An indexer with one chunk whose store serves an mmap view of its saved
/// snapshot, never searched, its idle clock stamped now as a restore does.
async fn fresh_view_indexer(dir: &std::path::Path) -> (CodeIndexer, Arc<UsearchStore>) {
    let store = Arc::new(UsearchStore::new(DIM).expect("usearch new"));
    let dyn_store: Arc<dyn VectorStore> = store.clone();
    let idx = CodeIndexer::new("prefault-10193", "/tmp/prefault-10193")
        .with_components(Arc::new(MockEmbedder::new(DIM)), dyn_store);
    let parsed = ParsedBatch {
        chunks: vec![raw(
            "src/auth.rs:1:1",
            "src/auth.rs",
            "fn authenticate_session() {}",
        )],
        embeddings: vec![Some(vec![0.5; DIM])],
        entities_by_file: vec![],
        parse_ms: 0,
        embed_ms: 0,
        vector_count: 1,
    };
    idx.commit_parsed_batch(parsed, false)
        .await
        .expect("commit");
    store
        .save(&dir.join("hnsw.usearch"))
        .await
        .expect("save the snapshot");
    assert!(
        store.demote_to_view().await.expect("demote"),
        "fixture: the store serves an mmap view"
    );
    idx.touch_activity();
    (idx, store)
}

/// A query with no pinned stage, so it runs the vector lane.
fn vector_query() -> SearchQuery {
    SearchQuery {
        text: "authenticate session".to_string(),
        top_k: 5,
        ..Default::default()
    }
}

/// Wait until no prefault holds the gate, bounded.
async fn settle(idx: &CodeIndexer) {
    let until = Instant::now() + Duration::from_secs(5);
    while (idx.hnsw_prefault.is_running() || idx.hnsw_prefault.started() == 0)
        && Instant::now() < until
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Why: the first search of an indexer reads ahead at any idle time, so only a
/// later one shows that idle time alone makes a query read ahead again.
/// What: one search uses up the first read. A search inside the idle limit
/// starts none. With the clock backdated past the limit, two concurrent
/// searches start exactly one more.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_idle_view_store_prefaults_once_per_idle_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut idx, store) = fresh_view_indexer(dir.path()).await;
    let q = vector_query();

    idx.search(&q).await.expect("first query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "setup: the first search uses up the read a load owes"
    );

    idx.search(&q).await.expect("warm query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "a query inside the idle limit must not prefault again"
    );

    idx.backdate_activity_for_test(HNSW_PREFAULT_IDLE_AFTER * 2);
    let (left, right) = tokio::join!(idx.search(&q), idx.search(&q));
    left.expect("first idle query");
    right.expect("second idle query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        2,
        "two concurrent queries past the idle limit must start exactly one more prefault"
    );
    assert!(store.in_view_mode(), "a prefault never promotes the view");
}

/// Why: a restore stamps the idle clock, so the first search after a load read
/// as "not idle" and traversed cold pages without a read-ahead.
/// What: one search on a freshly stamped, never searched view index starts
/// exactly one prefault; a second search starts none. Pre-fix `started` is 0
/// after the first search.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn the_first_search_after_a_load_prefaults_exactly_once_10193() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (idx, store) = fresh_view_indexer(dir.path()).await;
    let q = vector_query();

    idx.search(&q).await.expect("first query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "the first search after a load must read the snapshot ahead once"
    );
    assert!(store.in_view_mode(), "a prefault never promotes the view");

    idx.search(&q).await.expect("second query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "a second search right after must not prefault again"
    );
}

/// Why: a lexical query never touches the vector graph, so it must not use up
/// the one read-ahead a load owes.
/// What: a lexical-pinned search on a just loaded view index starts no
/// prefault; the vector search after it starts exactly one. Pre-fix `started`
/// stays 0 after the vector search.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_lexical_query_leaves_the_first_prefault_to_the_vector_query_10193() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (idx, _store) = fresh_view_indexer(dir.path()).await;
    let lexical = SearchQuery {
        stage: Some(SearchStage::Lexical),
        ..vector_query()
    };

    idx.search(&lexical).await.expect("lexical query");
    // The gate is claimed inside the search call, so no wait is needed here.
    assert!(
        !idx.hnsw_prefault.is_running() && idx.hnsw_prefault.started() == 0,
        "a lexical query must not prefault"
    );

    idx.search(&vector_query()).await.expect("vector query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "the first vector search after a lexical query must still read ahead"
    );
}
