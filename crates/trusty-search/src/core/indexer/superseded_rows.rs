//! Fail-closed removal of superseded chunk rows for migration M006 (#12402).
//!
//! Why: M006 deletes the chunk rows an earlier chunking left beside the rows
//! the current chunker produces (#12315). Every existing removal path either
//! deletes vectors best effort (`drop_chunk_ids_from_memory` drops the
//! `remove_many` error) or removes one file per call, which in view mode
//! writes one tombstone file per file. A migration that reports success after
//! a partial prune records stale rows as clean, so every step here returns its
//! failure.
//! What: [`CodeIndexer::write_path_splits`] and
//! [`CodeIndexer::current_split_window`] tell M006 which chunkings this
//! index's write paths produce. [`CodeIndexer::recorded_hash`] reads a file's
//! indexed revision and [`CodeIndexer::keep_unproven_files`] drops it, so the
//! next reindex re-chunks the file, and lists the file for the status count,
//! which [`CodeIndexer::m006_files_unproven`] reads and
//! [`CodeIndexer::settle_unproven_files`] lowers after a watcher rescan.
//! [`CodeIndexer::drop_superseded_rows`]
//! deletes one file's superseded ids from redb, then the chunk map and BM25.
//! [`CodeIndexer::drop_rows_absent_from_corpus`] drops, for one batch, the
//! vectors (and any leftover map and BM25 entries) of the ids redb no longer
//! holds.
//! Test: `core::migration::m006::tests`.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};

use super::CodeIndexer;
use crate::core::embed::Embedder;
use crate::core::migration::m006::plan::PlanFile;
use crate::core::registry::IndexId;
use crate::service::reindex::hash::hashes_for;

/// #12402: test-only fault seam. The M006 vector drop fails for each index id
/// listed here, after the redb rows are gone.
#[cfg(test)]
pub(crate) static TEST_FAIL_M006_VECTOR_DROP: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

impl CodeIndexer {
    /// Whether this index's single-file write path splits chunks at the
    /// embedder window (#12402).
    ///
    /// What: the precondition `split_for_embed` checks before it asks the
    /// embedder for a window: an embedder and a vector store are wired and the
    /// vector lane is not skipped.
    pub(crate) fn write_path_splits(&self) -> bool {
        self.embedder.is_some() && self.store.is_some() && !self.skip_vector
    }

    /// The window a split would use now, or `None` when the embedder reports
    /// none (#12402).
    ///
    /// What: the embedder's `split_window` on a blocking thread, the same call
    /// `split_for_embed` makes. No embedder is `Ok(None)`. A tokenizer load
    /// failure is an `Err`, never "no window".
    pub(crate) async fn current_split_window(&self) -> Result<Option<usize>> {
        let Some(embedder) = self.embedder.as_ref() else {
            return Ok(None);
        };
        let embedder: Arc<dyn Embedder> = Arc::clone(embedder);
        tokio::task::spawn_blocking(move || {
            embedder
                .split_window()
                .map(|found| found.map(|(window, _tokenizer)| window))
                .map_err(|e| e.to_string())
        })
        .await
        .context("split-window probe task panicked")?
        .map_err(|e| anyhow::anyhow!("load the embedder's split tokenizer: {e}"))
    }

    /// The hash of `path`'s indexed revision, `None` when it is not known
    /// (#12402).
    ///
    /// What: the durable hash, recorded only after every chunk of that content
    /// landed. `None` when there is no row, or when the in-process cache holds
    /// another hash: before 1.2.4 a rescan updated the cache alone.
    /// A failed corpus read is an `Err`.
    /// Test: `a_rescanned_file_with_a_stale_hash_loses_its_duplicate`.
    pub(crate) async fn recorded_hash(&self, path: &str) -> Result<Option<String>> {
        let Some(corpus) = self.corpus.clone() else {
            return Ok(None);
        };
        let key = path.to_string();
        let durable = tokio::task::spawn_blocking(move || corpus.file_hash(&key))
            .await
            .context("file-hash read task panicked")??;
        let cache = hashes_for(&IndexId::new(self.index_id.as_str()));
        let cached = cache.get(Path::new(path)).map(|h| h.value().clone());
        Ok(durable.filter(|d| cached.is_none_or(|c| c == *d)))
    }

    /// Keep `paths` as unproven: forget their hashes, so the next reindex
    /// re-chunks each file whatever its content is and replaces all its rows,
    /// and list them for the status count (#12402).
    ///
    /// What: `CorpusStore::keep_m006_files` after the cached hashes went;
    /// `replace` starts the list anew. A failed write is an `Err`.
    /// Test: `a_file_kept_for_doubt_loses_its_duplicate_at_the_next_reindex`,
    /// `a_failed_hash_forget_keeps_schema_5`.
    pub(crate) async fn keep_unproven_files(&self, paths: &[String], replace: bool) -> Result<()> {
        let _live_write = self.count_live_write(); // #12064
        let cache = hashes_for(&IndexId::new(self.index_id.as_str()));
        for path in paths {
            cache.remove(Path::new(path));
        }
        #[cfg(test)]
        if crate::service::reindex::hash::TEST_FAIL_FORGET_HASH
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected file-hash delete failure (#12402 test)");
        }
        let Some(corpus) = self.corpus.clone() else {
            return Ok(());
        };
        let paths = paths.to_vec();
        tokio::task::spawn_blocking(move || corpus.keep_m006_files(&paths, replace))
            .await
            .context("kept-file write task panicked")?
    }

    /// Take `paths` off the kept list after a rescan replaced their rows, whose
    /// hash can wait for a vector snapshot or be withheld (#12402, #14269).
    ///
    /// What: a failed write is logged only: the count then stays too high
    /// until the next reindex, and no row is wrong.
    /// Test: `a_rescan_of_a_kept_file_lowers_the_count`.
    pub(crate) async fn settle_unproven_files(&self, paths: Vec<String>) {
        let Some(corpus) = self.corpus.clone() else {
            return;
        };
        let done = tokio::task::spawn_blocking(move || corpus.settle_m006_files(&paths)).await;
        let failure = match done {
            Ok(Ok(())) => return,
            Ok(Err(e)) => format!("{e:#}"),
            Err(e) => e.to_string(),
        };
        tracing::warn!(index_id = %self.index_id, "M006: could not lower the kept-file count ({failure})");
    }

    /// How many files M006 kept unproven, for the index status (#12402).
    ///
    /// What: `CorpusStore::count_m006_kept` on a blocking thread. `None` with
    /// no corpus attached or when the read fails, which is logged.
    /// Test: `the_kept_file_count_survives_a_restart_and_falls_at_a_reindex`.
    pub(crate) async fn m006_files_unproven(&self) -> Option<usize> {
        let corpus = self.corpus.clone()?;
        let failure = match tokio::task::spawn_blocking(move || corpus.count_m006_kept()).await {
            Ok(Ok(count)) => return Some(count),
            Ok(Err(e)) => format!("{e:#}"),
            Err(e) => e.to_string(),
        };
        tracing::warn!(index_id = %self.index_id, "M006: could not read the kept-file count ({failure})");
        None
    }

    /// Delete one file's superseded ids from redb, then from the chunk map,
    /// the embedding cache and BM25; `false` when they are not proven
    /// superseded any more and nothing was deleted (#12402).
    ///
    /// Why: the redb delete is the durable half; it runs first and its failure
    /// returns before memory changes, so a retry finds the same ids (#8959).
    /// What: `CorpusStore::delete_proven_stale_rows` under the rehydrate fence
    /// (#10209), as `remove_superseded_chunks` does, but leaving the vector
    /// store to [`Self::drop_rows_absent_from_corpus`], which drops a whole
    /// batch's vectors in one call. The caller holds the file's write lock.
    /// Test: `a_failed_redb_delete_keeps_schema_5_and_the_marker`,
    /// `m006_drops_the_stale_parent_and_keeps_the_windows`.
    pub(crate) async fn drop_superseded_rows(&self, file: &PlanFile) -> Result<bool> {
        #[cfg(test)]
        if super::TEST_FAIL_CHUNK_DELETE
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected redb chunk delete failure (#8959 test seam)");
        }
        let Some(corpus) = self.corpus.clone() else {
            return Ok(false);
        };
        let _fence = self.rehydrate_write_fence().await;
        let row = file.clone();
        let deleted = tokio::task::spawn_blocking(move || corpus.delete_proven_stale_rows(&row))
            .await
            .context("stale row delete task panicked")??;
        if deleted {
            self.drop_ids_from_map_and_bm25(&file.stale).await;
            if file.recheck || file.rows_digest.is_some() {
                hashes_for(&IndexId::new(self.index_id.as_str())).remove(Path::new(&file.path));
            }
        }
        Ok(deleted)
    }

    /// Drop every id of `sweep` that redb does not hold from the chunk map,
    /// BM25 and the vector store; returns how many vectors went (#12402).
    ///
    /// Why: a pass that stops after its redb deletes leaves the vectors of
    /// those ids in the HNSW snapshot, and the next boot loads them back. Only
    /// the corpus can say which ids are gone, so the sweep reads it rather than
    /// trusting the pass's own bookkeeping, and an id redb still holds (a
    /// write that landed since the plan) keeps its vector.
    /// What: `existing_chunk_ids` on a blocking thread; the absent ids leave
    /// the map and BM25 under the rehydrate fence, then the vectors the store
    /// holds for them go in one `remove_many`. Holds the write lock of every
    /// swept file throughout, so an `index_file` cannot put an id back between
    /// the check and the drop. A failed corpus read or vector delete is an
    /// `Err`. No corpus wired: every id counts as absent.
    /// Test: `m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop`,
    /// `a_failed_vector_drop_keeps_schema_5_and_the_marker`,
    /// `the_vector_sweep_waits_for_a_write_to_a_swept_file`.
    pub(crate) async fn drop_rows_absent_from_corpus(&self, sweep: &[String]) -> Result<usize> {
        if sweep.is_empty() {
            return Ok(0);
        }
        let files: std::collections::BTreeSet<String> = sweep
            .iter()
            .filter_map(|id| crate::core::chunk_id::parse(id).map(|p| p.file))
            .collect();
        let _path_locks = self
            .lock_paths_for_write(files.iter().map(String::as_str))
            .await;
        let absent: Vec<String> = match self.corpus.clone() {
            Some(corpus) => {
                let ids = sweep.to_vec();
                let present = tokio::task::spawn_blocking(move || corpus.existing_chunk_ids(&ids))
                    .await
                    .context("corpus id check task panicked")?
                    .context("read which superseded ids the corpus still holds")?;
                sweep
                    .iter()
                    .filter(|id| !present.contains(id.as_str()))
                    .cloned()
                    .collect()
            }
            None => sweep.to_vec(),
        };
        if absent.is_empty() {
            return Ok(0);
        }
        {
            let _fence = self.rehydrate_write_fence().await;
            self.drop_ids_from_map_and_bm25(&absent).await;
        }
        let Some(store) = &self.store else {
            return Ok(0);
        };
        let held: Vec<String> = absent
            .iter()
            .zip(store.contains_many(&absent).await)
            .filter(|(_, has)| *has)
            .map(|(id, _)| id.clone())
            .collect();
        if held.is_empty() {
            return Ok(0);
        }
        #[cfg(test)]
        if TEST_FAIL_M006_VECTOR_DROP
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected M006 vector drop failure (#12402 test seam)");
        }
        store
            .remove_many(&held)
            .await
            .context("drop the vectors of superseded chunk rows")?;
        Ok(held.len())
    }

    /// Remove `ids` from the chunk map, the embedding cache and BM25.
    async fn drop_ids_from_map_and_bm25(&self, ids: &[String]) {
        {
            let mut chunks = self.chunks.write().await;
            for id in ids {
                chunks.remove(id);
            }
        }
        {
            let mut emb = self.chunk_embeddings.write().await;
            for id in ids {
                emb.pop(id);
            }
        }
        let mut bm25 = self.bm25.write().await;
        for id in ids {
            bm25.remove_document(id);
        }
    }
}
