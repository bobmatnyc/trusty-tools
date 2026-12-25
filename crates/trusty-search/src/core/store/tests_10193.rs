//! #10193: the HNSW traversal runs off the async worker.
//!
//! Why: the vector-lane deadline can only fire while the traversal page-faults
//! if the traversal is on the blocking pool. Inline, it holds the worker, and
//! no timer on that worker runs until it returns.
//! What: searches a real [`UsearchStore`] on a runtime whose one blocking
//! thread is held. A pooled traversal cannot start, so the caller's timeout is
//! the only possible outcome. An inline traversal needs no pool thread, so it
//! answers on the first poll. Neither outcome depends on elapsed time.
//! Test: this module. Run with `cargo test -p trusty-search store::tests_10193`.

use std::sync::mpsc;
use std::time::Duration;

use super::types::{VectorHit, VectorStore};
use super::usearch_store::UsearchStore;
use crate::core::chunk_id::ChunkIdShapes;

const QUERY: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
/// The caller's deadline. Any value gives the same result; short keeps the
/// test fast.
const CALLER_DEADLINE: Duration = Duration::from_millis(20);
/// Turns a leaked lock into a failure instead of a hung test.
const HANG_GUARD: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum Lane {
    Search,
    /// Scoped to `repoB`, so the nearest vector overall is not a valid hit.
    SearchFiltered,
}

impl Lane {
    async fn top_hit(self, store: &UsearchStore) -> anyhow::Result<Vec<VectorHit>> {
        match self {
            Lane::Search => store.search(&QUERY, 1).await,
            Lane::SearchFiltered => {
                let repos = ["repoB".to_string()];
                let shapes = ChunkIdShapes::NewAndLegacy;
                store.search_filtered(&QUERY, 1, None, &repos, shapes).await
            }
        }
    }
}

/// Times out a `lane` search whose traversal cannot start, then checks the
/// store still reads and writes once the pool is free.
fn assert_deadline_fires_during_traversal(lane: Lane, expected: &str) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let store = UsearchStore::new(4).expect("store init");
        for (id, vector) in [
            ("repoA/near", vec![1.0, 0.0, 0.0, 0.0]),
            ("repoB/mid", vec![1.0, 1.0, 0.0, 0.0]),
            ("repoB/far", vec![0.0, 0.0, 1.0, 0.0]),
        ] {
            store.upsert(id, vector).await.expect("upsert");
        }

        // Holds the only blocking thread until `release` drops. A failed
        // assertion drops it too, so the runtime can always shut down.
        let (release, held) = mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = held.recv();
        });

        let outcome = tokio::time::timeout(CALLER_DEADLINE, lane.top_hit(&store)).await;
        assert!(
            outcome.is_err(),
            "the traversal ran inline on the async worker: the search answered \
             {outcome:?} while no blocking thread was free"
        );
        // The queued traversal owns the graph's read guard. This shows the
        // search timed out at the traversal, not at an earlier await.
        assert!(
            store.index.try_write().is_err(),
            "the search timed out before it handed its traversal to the pool"
        );

        drop(release);
        blocker.await.expect("blocker");
        let hits = tokio::time::timeout(HANG_GUARD, async {
            // Needs every write lock, so it fails if the abandoned search
            // kept a guard.
            store
                .upsert("repoB/after", vec![0.0, 1.0, 0.0, 0.0])
                .await
                .expect("upsert after the abandoned search");
            lane.top_hit(&store).await.expect("search after release")
        })
        .await
        .expect("the abandoned search left a lock held");
        let ids: Vec<&str> = hits.iter().map(|h| h.chunk_id.as_str()).collect();
        assert_eq!(ids, [expected]);
    });
}

/// #10193: inlining the traversal in `search` fails this.
#[test]
fn search_traversal_leaves_the_async_worker() {
    assert_deadline_fires_during_traversal(Lane::Search, "repoA/near");
}

/// #10193: inlining the traversal in `search_filtered` fails this.
#[test]
fn search_filtered_traversal_leaves_the_async_worker() {
    assert_deadline_fires_during_traversal(Lane::SearchFiltered, "repoB/mid");
}
