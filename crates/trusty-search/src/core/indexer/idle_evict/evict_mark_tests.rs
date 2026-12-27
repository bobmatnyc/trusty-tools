//! An eviction never shows a query an emptied BM25 index without its mark
//! (#14498).
//!
//! Why: `clear_bm25_entities` released the emptied BM25 index before it set
//! `bm25_entities_evicted`. A query in that gap took the index for a truly
//! empty one and lost its word matches with no degraded flag.
//! What: stops a real eviction between the two steps by holding the entity map
//! it clears in between, and runs a query there.
//! Test: this module.

use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::Poll;

use super::super::CodeIndexer;
use crate::core::corpus::CorpusStore;

/// #14498: the query either waits for the eviction and then reloads, or says
/// it is degraded; it never answers empty as if nothing matched.
#[tokio::test]
#[serial_test::serial]
async fn a_query_during_an_eviction_never_reads_an_unmarked_empty_bm25() {
    let dir = tempfile::tempdir().unwrap();
    let mut idx = CodeIndexer::new("evict-mark-14498", "/tmp/evict-mark-14498");
    let corpus = CorpusStore::open(&dir.path().join("index.redb")).expect("open corpus");
    idx.set_corpus_store(Arc::new(corpus));
    idx.index_files_batch(&[("src/auth.rs".into(), "fn authenticate() {}".into())])
        .await
        .expect("index batch");
    let idx = Arc::new(idx);

    // Stop the eviction at the entity map, after it has emptied BM25.
    let entities = idx.entities.read().await;
    let evicting = Arc::clone(&idx);
    let evict = tokio::spawn(async move { evicting.clear_bm25_entities().await });
    // A queued writer makes `try_read` fail, so this ends when the eviction
    // waits for the map: no clock involved on this one-thread runtime.
    let mut turns = 0;
    while idx.entities.try_read().is_ok() {
        turns += 1;
        assert!(turns < 10_000, "the eviction never reached the entity map");
        tokio::task::yield_now().await;
    }

    let mut query = pin!(idx.bm25_search("authenticate", 5, None));
    let in_the_gap = poll_fn(|cx| Poll::Ready(query.as_mut().poll(cx))).await;
    let unmarked_empty = idx.bm25.try_read().is_ok_and(|b| b.is_empty())
        && !idx.bm25_entities_evicted.load(Ordering::Relaxed);
    drop(entities);
    assert!(evict.await.expect("evict task") > 0, "BM25 held documents");
    let hits = match in_the_gap {
        Poll::Ready(answer) => answer,
        Poll::Pending => query.await,
    }
    .expect("bm25_search");

    assert!(
        !hits.is_empty() || idx.lane_degraded(),
        "the query answered from the emptied index with no degraded flag"
    );
    assert!(
        !unmarked_empty,
        "a reader saw the emptied BM25 index without the eviction mark"
    );
}
