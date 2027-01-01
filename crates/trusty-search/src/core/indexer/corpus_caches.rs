//! Replacing the in-memory corpus caches when another corpus is attached (#13894).
//!
//! Why: a staged reindex writes its changes to the staging corpus and to the
//! in-memory caches. A rollback re-attached the live corpus but kept those
//! caches, so `file_chunk_ids` no longer knew the live ids of a file the run
//! had changed or deleted, and the next reindex left its old rows in place.
//! What: [`CodeIndexer::reattach_after_rollback`], and
//! [`CodeIndexer::replace_corpus_caches`], which `reattach_corpus` also uses.
//! Test: `service::reindex::stale_chunks_13894_tests`.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use lru::LruCache;
use tokio::sync::RwLock;

use super::helpers::embedding_cache_cap;
use super::CodeIndexer;
use crate::core::bm25::CodeBm25Index;
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::entity::RawEntity;

/// The caches [`CodeIndexer::replace_corpus_caches`] took out.
///
/// Why: freeing a large corpus's maps takes time, and the caller holds the
/// indexer write guard. Drop this after that guard.
#[must_use = "drop it after the indexer write guard"]
pub(crate) struct RetiredCorpusCaches {
    _chunks: Arc<RwLock<HashMap<String, RawChunk>>>,
    _entities: Arc<RwLock<HashMap<String, Vec<RawEntity>>>>,
    _bm25: Arc<RwLock<CodeBm25Index>>,
    _embeddings: Arc<RwLock<LruCache<String, Vec<f32>>>>,
}

impl CodeIndexer {
    /// Attach the live `corpus` after a staged run was discarded, with no
    /// cache left from that run (#13894).
    ///
    /// Why: attach and cache change are one step under the caller's write
    /// guard, so no put sees the live corpus beside the staged run's chunk map.
    /// What: attaches through [`Self::set_corpus_store`], replaces the caches
    /// with empty ones marked evicted. The next reader starts the reload; until
    /// it commits, `file_chunk_ids` reads redb and a query answers as after an
    /// idle eviction. Nothing reloads here: a reload holds the corpus file
    /// open, and a batch removal answers busy while one runs.
    /// Test: `a_retry_after_a_rollback_drops_old_chunks_of_changed_and_deleted_files`,
    /// `a_put_at_the_end_of_a_rollback_is_kept_and_replaces_the_old_chunks`.
    pub(crate) fn reattach_after_rollback(
        &mut self,
        corpus: Arc<CorpusStore>,
    ) -> RetiredCorpusCaches {
        self.set_corpus_store(corpus);
        self.replace_corpus_caches(true)
    }

    /// Replace every cache built from the corpus, and the reload state, with
    /// empty ones; `evicted` says whether the next reader reloads them.
    ///
    /// Why: clearing the maps in place is not enough. A detached reload of the
    /// previous corpus holds the maps, not the indexer lock, and would publish
    /// its rows into them afterwards.
    /// What: swaps in new `Arc`s under `&mut self`, taking no map lock. Such a
    /// reload keeps the old ones, which go when it ends.
    /// Test: `a_reload_of_the_staged_corpus_does_not_outlive_the_rollback`.
    pub(super) fn replace_corpus_caches(&mut self, evicted: bool) -> RetiredCorpusCaches {
        self.chunks_evicted = Arc::new(AtomicBool::new(evicted));
        self.bm25_entities_evicted = Arc::new(AtomicBool::new(evicted));
        self.rehydrate_inflight = Arc::default();
        self.rehydrate_generation = Arc::new(Mutex::new(0));
        self.corpus_scan_gate = Arc::default();
        self.corpus_read_fault = Arc::default();
        let cap = NonZeroUsize::new(embedding_cache_cap()).unwrap_or(NonZeroUsize::MIN);
        let embeddings = Arc::new(RwLock::new(LruCache::new(cap)));
        RetiredCorpusCaches {
            _chunks: std::mem::take(&mut self.chunks),
            _entities: std::mem::take(&mut self.entities),
            _bm25: std::mem::replace(&mut self.bm25, Arc::new(RwLock::new(CodeBm25Index::new()))),
            _embeddings: std::mem::replace(&mut self.chunk_embeddings, embeddings),
        }
    }
}
