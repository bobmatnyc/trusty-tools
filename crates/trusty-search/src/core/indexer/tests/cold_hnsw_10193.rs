//! #10193: a query on an idle mmap-view index reads the snapshot ahead once.
//!
//! Why: the first query after an hour idle traversed cold graph pages, one
//! random page fault per node. The prefault reads the file sequentially
//! beside the query embed instead.
//! What: an indexer whose store is a view of a saved snapshot, its idle
//! clock backdated past `HNSW_PREFAULT_IDLE_AFTER`.
//! Test: the function below.

use super::*;
use crate::core::indexer::hnsw_prefault::HNSW_PREFAULT_IDLE_AFTER;
use std::time::{Duration, Instant};

const DIM: usize = 8;

/// An indexer with one chunk whose store serves an mmap view of its saved
/// snapshot, idle for twice the prefault threshold.
async fn idle_view_indexer(dir: &std::path::Path) -> (CodeIndexer, Arc<UsearchStore>) {
    let store = Arc::new(UsearchStore::new(DIM).expect("usearch new"));
    let dyn_store: Arc<dyn VectorStore> = store.clone();
    let mut idx = CodeIndexer::new("prefault-10193", "/tmp/prefault-10193")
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
    idx.backdate_activity_for_test(HNSW_PREFAULT_IDLE_AFTER * 2);
    (idx, store)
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

/// Two concurrent queries on an idle view index start exactly one prefault;
/// a query right after, no longer idle, starts none.
///
/// Pre-fix no query read the snapshot ahead: `started` stays 0.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_idle_view_store_prefaults_once_per_idle_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (idx, store) = idle_view_indexer(dir.path()).await;
    let q = SearchQuery {
        text: "authenticate session".to_string(),
        top_k: 5,
        ..Default::default()
    };

    let (first, second) = tokio::join!(idx.search(&q), idx.search(&q));
    first.expect("first query");
    second.expect("second query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "an idle query on a view store prefaults exactly once"
    );
    assert!(store.in_view_mode(), "a prefault never promotes the view");

    idx.search(&q).await.expect("warm query");
    settle(&idx).await;
    assert_eq!(
        idx.hnsw_prefault.started(),
        1,
        "a query that was not idle must not prefault again"
    );
}
