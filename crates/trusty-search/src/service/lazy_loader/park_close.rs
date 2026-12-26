//! Close a parked index's redb corpus before the park reports success (#13216).
//!
//! Why: a residency park used to drop only the registry's `Arc<IndexHandle>`.
//! Any other holder of that handle (a reindex tail task, a deferred embed job,
//! a stale watcher) or of the `Arc<CorpusStore>` itself kept the redb
//! `Database` open, so every later reopen of the same file failed with
//! `DatabaseAlreadyOpen` and each query answered `503 index_loading` until a
//! restart.
//! What: [`close_corpus_for_park`] takes the store out of the indexer, which
//! cuts every handle-level holder off at once, then waits a bounded time for
//! the last direct `Arc<CorpusStore>` clone to drop and drops the store. When
//! the bound passes first it puts the store back and reports failure, so the
//! caller rolls the park back.
//! Test: `tests_13216::staged_swap_park_with_a_held_handle_reloads_and_serves`,
//! `tests_13216::park_rolls_back_while_a_store_clone_is_held`.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::core::corpus::CorpusStore;
use crate::core::lexical::{LaneState, LexicalLane};
use crate::core::registry::{IndexHandle, IndexId};

/// How long a park waits for the last `Arc<CorpusStore>` clone to drop.
///
/// Why (#13216): a legitimate holder is an in-flight reader or a reindex tail
/// step, which releases in milliseconds; the longest bounded one is the
/// project resolver's stamp read, which waits at most 2 s for the indexer lock
/// (`RESIDENT_LOCK_WAIT`) before reading. 3 s covers that with margin. The
/// wait runs inside the residency sweep, which parks indexes one at a time
/// every 120 s, so a longer bound would delay every later park in the tick;
/// a rollback costs nothing but one more sweep period of residency.
pub(crate) const PARK_CLOSE_WAIT: Duration = Duration::from_secs(3);

/// Poll interval while waiting for the last clone to drop.
const PARK_CLOSE_POLL: Duration = Duration::from_millis(20);

/// Take the corpus store out of `handle` and close it, within `bound`.
///
/// Why: see the module doc. A park that returns success while the file is
/// still open is the #13216 defect, so this returns `true` only after the
/// store's last strong reference was dropped by this function.
/// What: acquires the indexer write lock (bounded by `bound`), takes the store
/// out, releases the lock, then polls `Arc::try_unwrap` until it succeeds or
/// `bound` elapses. On success the `CorpusStore` is dropped on a blocking
/// worker (redb's drop does file I/O) and `true` is returned. A handle with no
/// store (BM25-only, or already detached) returns `true`. On timeout the store
/// goes back into the indexer, a warn names the index and the remaining strong
/// count, and `false` is returned. Postcondition: `true` implies this function
/// held and dropped the only strong reference, so no `Database` on that path
/// remains open through this store.
/// Test: `tests_13216::staged_swap_park_with_a_held_handle_reloads_and_serves`,
/// `tests_13216::park_rolls_back_while_a_store_clone_is_held`.
pub(crate) async fn close_corpus_for_park(
    id: &IndexId,
    handle: &Arc<IndexHandle>,
    bound: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + bound;
    // #13216: bounded lock wait — a writer holding the lock is activity, and
    // the next sweep retries.
    let Ok(mut indexer) = tokio::time::timeout(bound, handle.indexer.write()).await else {
        tracing::warn!(
            "residency-park: not parking '{}' — the indexer lock stayed busy for {bound:?}; \
             the next sweep retries (#13216)",
            id.0
        );
        return false;
    };
    let Some(mut store) = indexer.take_corpus_store() else {
        return true;
    };
    let lane = indexer.lexical_lane().cloned();
    // Release the lock so in-flight readers holding a clone can finish.
    drop(indexer);
    loop {
        match Arc::try_unwrap(store) {
            Ok(owned) => {
                // redb closes first; nothing waits with the file open.
                let closing = lane.and_then(close_lane);
                let closed = drop_store(id, owned).await;
                lane_closed(id, closing, bound).await;
                return closed;
            }
            Err(shared) => {
                if tokio::time::Instant::now() >= deadline {
                    restore_store(id, handle, shared, bound).await;
                    return false;
                }
                store = shared;
                tokio::time::sleep(PARK_CLOSE_POLL).await;
            }
        }
    }
}

/// Drop the last `CorpusStore` on a blocking worker so redb closes the file.
///
/// A panicking drop still releases the file descriptor during unwinding, so a
/// join error is logged and the file is treated as closed.
async fn drop_store(id: &IndexId, owned: CorpusStore) -> bool {
    if let Err(e) = tokio::task::spawn_blocking(move || drop(owned)).await {
        tracing::error!(
            "residency-park: closing the corpus of '{}' panicked ({e}); the file \
             descriptor was released during unwinding (#13216)",
            id.0
        );
    }
    true
}

/// Close the word index of a parked index, writing its changes when it is open.
///
/// Why (#14194): a parked index holds no Tantivy writer, and changes that are
/// not on disk mean a rebuild at the next load. An index that is being opened
/// or rebuilt has nothing to write and is closed at once.
/// What: starts the write on a blocking worker. A load that comes before it is
/// done waits for it in its own word-index thread, not here.
fn close_lane(lane: Arc<LexicalLane>) -> Option<JoinHandle<bool>> {
    if lane.state() != LaneState::Ready {
        lane.discard();
        return None;
    }
    Some(tokio::task::spawn_blocking(move || {
        let flushed = lane.flush_blocking();
        lane.discard();
        flushed
    }))
}

/// Wait for [`close_lane`], at most `bound`; the write goes on after it.
async fn lane_closed(id: &IndexId, closing: Option<JoinHandle<bool>>, bound: Duration) {
    let Some(closing) = closing else { return };
    match tokio::time::timeout(bound, closing).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => tracing::info!(
            "residency-park: '{}' keeps unflushed word-index changes; the next load \
             rebuilds that index from redb",
            id.0
        ),
        Ok(Err(e)) => tracing::warn!("residency-park: '{}' word-index flush panicked: {e}", id.0),
        Err(_) => tracing::info!(
            "residency-park: the word index of '{}' is still being written after {bound:?}",
            id.0
        ),
    }
}

/// Put a still-shared store back into the indexer and log the stuck holder.
///
/// Why (#13216): the park must never leave the file open behind a cold entry,
/// so a holder that outlives the bound rolls the park back instead. A holder
/// can also install a NEWER store during the wait (a staged-swap commit through
/// a held handle); putting the old store over it would serve a stale corpus.
/// What: under the indexer write lock, reinstalls `store` via
/// `swap_corpus_store` (no attach side effects) only when no store is
/// installed. When a newer store is installed it is kept, `store` is dropped,
/// and a warn says so. Either way a warn names the index, the remaining strong
/// count and `bound`.
/// Test: `park_close::tests::rollback_keeps_a_store_installed_during_the_wait`.
async fn restore_store(
    id: &IndexId,
    handle: &Arc<IndexHandle>,
    store: Arc<CorpusStore>,
    bound: Duration,
) {
    let strong = Arc::strong_count(&store);
    tracing::warn!(
        "residency-park: not parking '{}' — its corpus store still has {} other strong \
         reference(s) after {bound:?}; parking now would leave index.redb open behind a \
         cold entry. Index stays resident; the next sweep retries (#13216)",
        id.0,
        strong.saturating_sub(1),
    );
    let mut indexer = handle.indexer.write().await;
    // #13216: never overwrite a store installed while the park waited.
    if indexer.has_corpus_store() {
        drop(indexer);
        drop(store);
        tracing::warn!(
            "residency-park: '{}' gained a newer corpus store while its park waited; \
             keeping it and dropping the parked one (#13216)",
            id.0
        );
        return;
    }
    let _ = indexer.swap_corpus_store(store);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::indexer::CodeIndexer;

    /// A store installed during the wait survives the rollback.
    ///
    /// Why (#13216): an unconditional reinstall replaced a newer corpus with
    /// the stale one the park took out.
    /// What: holds a clone of store A so the park cannot close it, waits until
    /// the park has taken A out, installs store B, then asserts the park
    /// returns `false` and B is still the installed store.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn rollback_keeps_a_store_installed_during_the_wait() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = Arc::new(CorpusStore::open(&dir.path().join("a.redb")).expect("open a"));
        let b = Arc::new(CorpusStore::open(&dir.path().join("b.redb")).expect("open b"));
        let mut indexer = CodeIndexer::new("rollback-13216", dir.path());
        let _ = indexer.swap_corpus_store(Arc::clone(&a));
        let id = IndexId::new("rollback-13216");
        let handle = Arc::new(IndexHandle::bare(
            id.clone(),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            dir.path().to_path_buf(),
        ));

        let park = {
            let (id, handle) = (id.clone(), Arc::clone(&handle));
            tokio::spawn(async move {
                close_corpus_for_park(&id, &handle, Duration::from_millis(500)).await
            })
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while handle.indexer.read().await.has_corpus_store() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the park never took A"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = handle
            .indexer
            .write()
            .await
            .swap_corpus_store(Arc::clone(&b));

        assert!(
            !park.await.expect("park task"),
            "A is held, so the park rolls back"
        );
        let installed = handle.indexer.read().await.corpus_store().expect("a store");
        assert!(
            Arc::ptr_eq(&installed, &b),
            "#13216: the rollback must keep the newer store, not reinstall the parked one"
        );
        drop(a);
    }
}
