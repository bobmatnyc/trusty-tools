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

use crate::core::corpus::CorpusStore;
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
    // Release the lock so in-flight readers holding a clone can finish.
    drop(indexer);
    loop {
        match Arc::try_unwrap(store) {
            Ok(owned) => return drop_store(id, owned).await,
            Err(shared) => {
                if tokio::time::Instant::now() >= deadline {
                    restore_store(id, handle, shared).await;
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

/// Put a still-shared store back into the indexer and log the stuck holder.
///
/// Why (#13216): the park must never leave the file open behind a cold entry,
/// so a holder that outlives the bound rolls the park back instead.
/// What: reinstalls via `swap_corpus_store`, which has no attach side effects
/// (identity reconcile, quarantine clear), and warns with the strong count.
async fn restore_store(id: &IndexId, handle: &Arc<IndexHandle>, store: Arc<CorpusStore>) {
    let strong = Arc::strong_count(&store);
    let displaced = handle.indexer.write().await.swap_corpus_store(store);
    tracing::warn!(
        "residency-park: not parking '{}' — its corpus store still has {} other strong \
         reference(s) after {:?}; parking now would leave index.redb open behind a cold \
         entry. Store restored, index stays resident; the next sweep retries (#13216)",
        id.0,
        strong.saturating_sub(1),
        PARK_CLOSE_WAIT,
    );
    if displaced.is_some() {
        tracing::error!(
            "residency-park: '{}' gained a new corpus store while its park waited; \
             the newer store was displaced by the restore (#13216)",
            id.0
        );
    }
}
