//! The indexer half of closing a deleted index's files (#8167, #8232).
//!
//! Why: `DELETE /indexes/{id}` drops the registry's `Arc<IndexHandle>`, but
//! other clones survive it — a queued deferred-embed job, an in-flight
//! request. Each one keeps the indexer, and through it the redb corpus and the
//! HNSW mapping, alive. The delete therefore takes the corpus out of the
//! indexer and closes the vector store in place, and every surviving clone
//! must then get an error rather than an answer built from what is left.
//! What: [`IndexDeleted`], the refusal, and the three `CodeIndexer` methods the
//! delete path in `service::server::delete_close` drives.
//! Test: `delete_releases_the_corpus_and_vector_files_while_a_clone_survives`,
//! `a_surviving_clone_gets_an_error_not_an_empty_result` in
//! `service::server::tests_8167`.

use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::Notify;

use super::CodeIndexer;
use crate::core::corpus::CorpusStore;
use crate::core::store::VectorStore;

/// A read or write reached an index after `DELETE` closed its files.
///
/// Why: the files are closed, so the only answers left are an empty result or
/// one built from stale in-memory state. Both would read as a real answer
/// (#8232's Fail-Open Check).
/// What: carries the index id; the `Display` body is what the caller reads.
/// Test: `a_surviving_clone_gets_an_error_not_an_empty_result`.
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}' was deleted: its corpus and vector files are closed, so \
     this handle can no longer serve it (#8167, #8232)"
)]
pub struct IndexDeleted {
    /// The deleted index.
    pub index_id: String,
}

/// What [`CodeIndexer::detach_for_delete`] took out, for the caller to close.
pub(crate) struct DetachedFiles {
    /// The durable corpus, now out of the indexer. Dropping the last `Arc`
    /// closes `index.redb`.
    pub(crate) corpus: Option<Arc<CorpusStore>>,
    /// The vector store. It stays wired, so a surviving clone reaches it and
    /// gets its closed-store error; the caller closes it in place.
    pub(crate) store: Option<Arc<dyn VectorStore>>,
}

/// Polls whether a detached corpus rehydrate is in flight, without a lock on
/// the indexer. See [`CodeIndexer::rehydrate_gate`].
pub(crate) struct RehydrateGate(Arc<StdMutex<Option<Arc<Notify>>>>);

impl RehydrateGate {
    /// `true` until the rehydrate task clears its gate, which it does only
    /// after its corpus reference has dropped.
    pub(crate) fn in_flight(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
}

impl CodeIndexer {
    /// Mark this indexer deleted and take its corpus out.
    ///
    /// Why: no surviving clone of the handle may obtain the corpus again once
    /// the delete has started closing it.
    /// What: sets `deleted`, takes `corpus`, and clones the vector store for
    /// the caller to close. Reversible until the store is closed — see
    /// [`Self::reattach_after_abandoned_delete`].
    /// Test: `delete_releases_the_corpus_and_vector_files_while_a_clone_survives`.
    pub(crate) fn detach_for_delete(&mut self) -> DetachedFiles {
        self.deleted = true;
        if let Some(lane) = &self.lexical {
            lane.discard(); // #14194
        }
        DetachedFiles {
            corpus: self.corpus.take(),
            store: self.store.clone(),
        }
    }

    /// Undo [`Self::detach_for_delete`] for a delete that is being abandoned.
    ///
    /// Why: a delete that cannot close the corpus abandons itself with nothing
    /// changed (the #3049 shape), so the index keeps serving.
    /// What: restores `corpus` exactly as it was taken and clears `deleted`.
    /// Assigns the field directly rather than through `set_corpus_store`, which
    /// would also clear a #4122 quarantine the detach never touched.
    /// Test: `a_corpus_still_referenced_elsewhere_abandons_the_delete`.
    pub(crate) fn reattach_after_abandoned_delete(&mut self, corpus: Option<Arc<CorpusStore>>) {
        self.corpus = corpus;
        self.deleted = false;
        self.attach_lexical(); // #14194
    }

    /// Whether a delete has started closing this indexer's files. #8664: read
    /// by a queued deferred-embed job before it runs.
    pub(crate) fn is_deleted(&self) -> bool {
        self.deleted
    }

    /// A lock-free view of this indexer's corpus-rehydrate gate.
    ///
    /// Why: the detached rehydrate (#3683) holds an `Arc<CorpusStore>` for its
    /// whole redb scan — 27-40 s on a large corpus — without any indexer lock.
    /// A delete must wait that out BEFORE it takes the indexer write lock, or
    /// every search on the index stalls behind a delete that then fails.
    /// What: clones the `rehydrate_inflight` gate so the caller can poll it
    /// after releasing its read guard.
    /// Test: `a_delete_during_a_slow_rehydrate_waits_without_the_write_lock`.
    pub(crate) fn rehydrate_gate(&self) -> RehydrateGate {
        RehydrateGate(Arc::clone(&self.rehydrate_inflight))
    }

    /// `Err(IndexDeleted)` once a delete has closed this indexer's files.
    pub(crate) fn refuse_if_deleted(&self) -> anyhow::Result<()> {
        if self.deleted {
            return Err(anyhow::Error::new(IndexDeleted {
                index_id: self.index_id.clone(),
            }));
        }
        Ok(())
    }
}
