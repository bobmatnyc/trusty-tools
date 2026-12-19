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
//! index's write paths produce. [`CodeIndexer::drop_superseded_rows`] deletes
//! one file's superseded ids from redb, then the chunk map and BM25.
//! [`CodeIndexer::drop_rows_absent_from_corpus`] drops, for one batch, the
//! vectors (and any leftover map and BM25 entries) of the ids redb no longer
//! holds.
//! Test: `core::migration::m006::tests`.

use std::sync::Arc;

use anyhow::{Context, Result};

use super::CodeIndexer;
use crate::core::embed::Embedder;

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

    /// Delete one file's superseded ids from redb, then from the chunk map,
    /// the embedding cache and BM25 (#12402).
    ///
    /// Why: the redb delete is the durable half; it runs first and its failure
    /// returns before memory changes, so a retry finds the same ids (#8959).
    /// What: under the rehydrate fence (#10209), as `remove_superseded_chunks`
    /// does, but leaving the vector store to
    /// [`Self::drop_rows_absent_from_corpus`], which drops a whole batch's
    /// vectors in one call. Deleting an id redb does not hold is a no-op, so a
    /// resumed pass repeats this safely.
    /// Test: `a_failed_redb_delete_keeps_schema_5_and_the_marker`,
    /// `m006_drops_the_stale_parent_and_keeps_the_windows`.
    pub(crate) async fn drop_superseded_rows(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let _fence = self.rehydrate_write_fence().await;
        self.try_delete_chunks_from_redb(ids).await?;
        self.drop_ids_from_map_and_bm25(ids).await;
        Ok(())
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
    /// holds for them go in one `remove_many`. A failed corpus read or vector
    /// delete is an `Err`. No corpus wired: every id counts as absent.
    /// Test: `m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop`,
    /// `a_failed_vector_drop_keeps_schema_5_and_the_marker`.
    pub(crate) async fn drop_rows_absent_from_corpus(&self, sweep: &[String]) -> Result<usize> {
        if sweep.is_empty() {
            return Ok(0);
        }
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
