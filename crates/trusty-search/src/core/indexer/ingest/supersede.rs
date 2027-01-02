//! Replacing a file's prior chunks on a single-file write (#8959).
//!
//! Why: `index_file` upserts by chunk id, and an id embeds the chunk's line
//! span or symbol name, so an edit that shifted lines or renamed a symbol left
//! the old-id chunks searchable beside the new ones. Removing them must hold
//! up under three failure shapes: a failed redb delete (the old ids came back
//! at the next boot), a retry after that failure (the ids were already gone
//! from memory, so the retry never looked for them), and two writes to the
//! same path racing (each removed only the ids it saw, so both versions
//! stayed).
//! What: the superseded-id computation; a removal that deletes from redb
//! first and fails the write on a redb error with memory untouched; and a
//! striped per-path lock that `index_file` holds from the superseded-id
//! snapshot through the commit.
//! Test: `index_file_replaces_a_files_prior_chunks`,
//! `a_failed_superseded_delete_fails_the_write_and_stays_retryable`,
//! `a_rewrite_after_a_failed_delete_leaves_no_old_ids_after_reopen`,
//! `a_failed_tombstone_delete_fails_the_write_and_leaves_no_old_ids_after_reopen`,
//! `a_failed_sops_purge_fails_the_write_and_leaves_no_plaintext_after_reopen` and
//! `concurrent_writes_to_one_path_keep_only_the_last_version` in
//! `indexer::tests::file_lifecycle_8959`.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering::SeqCst;

use anyhow::Result;

use crate::core::chunker::RawChunk;

use super::super::CodeIndexer;

/// #8959: test-only fault seam. A redb chunk delete fails for each index id
/// listed here. Keyed by index id so concurrent tests never see each other's
/// faults.
#[cfg(test)]
pub(crate) static TEST_FAIL_CHUNK_DELETE: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// How a file removal treats a failed redb chunk delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedbChunkDelete {
    /// Drop from memory, then delete from redb and only log a failure.
    /// #9212: test-only; every production delete fails closed.
    #[cfg(test)]
    WarnOnly,
    /// #8959: delete from redb first; a failure is returned with memory
    /// untouched, so a retry finds the same ids.
    FailClosed,
}

/// The refused chunk ids of each file (#13905).
type UnsavedChunks = std::collections::BTreeMap<String, BTreeSet<String>>;

/// Number of lock stripes; two paths sharing a stripe only serialize.
const PATH_LOCK_STRIPES: usize = 64;

/// Striped per-path write locks for `index_file` (#8959).
///
/// Why: a write snapshots the path's ids before its embed await, so two
/// concurrent writes to one path each removed only the ids they saw and both
/// versions stayed indexed.
/// What: a fixed array of async mutexes indexed by a hash of the path. A
/// stripe is held for the whole write, so same-path writes run one at a time
/// and the later one sees the earlier one's ids.
#[derive(Debug)]
pub(crate) struct PathWriteLocks {
    stripes: Vec<tokio::sync::Mutex<()>>,
    /// #10738: path writes finished, counted as each guard drops.
    released: std::sync::atomic::AtomicU64,
    /// #14411: replacements begun and ended; none runs while they are equal.
    replace_started: std::sync::atomic::AtomicU64,
    replace_finished: std::sync::atomic::AtomicU64,
    /// #13905: files whose last chunk write a store refused, and the chunk ids
    /// of every refused write since the file was last saved or removed.
    unsaved: std::sync::Mutex<UnsavedChunks>,
}

impl Default for PathWriteLocks {
    fn default() -> Self {
        Self {
            stripes: (0..PATH_LOCK_STRIPES)
                .map(|_| tokio::sync::Mutex::new(()))
                .collect(),
            released: std::sync::atomic::AtomicU64::new(0),
            replace_started: Default::default(),
            replace_finished: Default::default(),
            unsaved: Default::default(),
        }
    }
}

impl PathWriteLocks {
    /// Lock the stripe that `path` hashes to.
    pub(crate) async fn lock(&self, path: &str) -> PathWriteGuard<'_> {
        self.lock_stripe(Self::stripe_of(path)).await
    }

    /// The stripe index `path` hashes to.
    fn stripe_of(path: &str) -> usize {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut hasher);
        usize::try_from(hasher.finish() % PATH_LOCK_STRIPES as u64).unwrap_or(0)
    }

    async fn lock_stripe(&self, stripe: usize) -> PathWriteGuard<'_> {
        PathWriteGuard {
            _stripe: self.stripes[stripe].lock().await,
            released: Some(&self.released),
        }
    }
}

/// The guard [`CodeIndexer::lock_path_for_write`] returns (#10738).
///
/// Why: an incremental reindex copies the live corpus, then swaps staging in;
/// a path write that lands between the two is missing from staging (#839).
/// What: holds the path's stripe; on drop, counts one finished path write, so
/// the swap can tell whether one finished after its copy began.
/// Test: `a_write_and_a_delete_in_the_carryover_window_stop_the_run`.
pub(crate) struct PathWriteGuard<'a> {
    _stripe: tokio::sync::MutexGuard<'a, ()>,
    /// `None` once the holder said it wrote nothing (#14284).
    released: Option<&'a std::sync::atomic::AtomicU64>,
}

impl PathWriteGuard<'_> {
    /// Release the stripe without counting a write (#14284).
    ///
    /// Why: a delete of a file the index does not hold takes the lock to look,
    /// changes nothing, and must not stop a running incremental reindex.
    /// Test: `a_live_delete_of_an_unknown_file_does_not_stop_a_reindex`.
    pub(crate) fn release_unwritten(mut self) {
        self.released = None;
    }
}

impl Drop for PathWriteGuard<'_> {
    fn drop(&mut self) {
        // #10738: counted while the stripe is still held, before the caller's
        // indexer guard can drop, so a swap under the write lock sees it.
        if let Some(released) = self.released {
            released.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Counts one finished live-corpus write on drop (#12064).
pub(crate) struct LiveWriteGuard<'a>(&'a std::sync::atomic::AtomicU64);

impl Drop for LiveWriteGuard<'_> {
    fn drop(&mut self) {
        // #12064: dropped inside the writer's call, while its indexer read
        // guard is still held, as `PathWriteGuard` is.
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl CodeIndexer {
    /// Take `path`'s write lock: the one every incremental write to it holds.
    ///
    /// Why (#10738): the put core keeps the path's content hash in step with
    /// its chunks, so it holds this lock across forget, write and record.
    /// What: locks the stripe `path` hashes to; not reentrant, so the holder
    /// writes through [`Self::index_file_outcome_path_locked`].
    /// Test: `concurrent_puts_to_one_path_store_the_hash_of_the_committed_chunks`.
    pub(crate) async fn lock_path_for_write(&self, path: &str) -> PathWriteGuard<'_> {
        self.path_write_locks.lock(path).await
    }

    /// Take the write lock of every path in `paths` (#14269).
    ///
    /// Why: a batch write must exclude `index_file` on each of its files from
    /// the hash forget to the hash save, as `index_file` excludes itself.
    /// What: locks each distinct stripe once, in index order, so two batches
    /// cannot deadlock. A caller must hold no path lock already.
    /// Test: `a_rescan_batch_waits_for_another_writer_of_the_same_file`;
    /// M006's vector sweep (#12402) by
    /// `the_vector_sweep_waits_for_a_write_to_a_swept_file`.
    pub(crate) async fn lock_paths_for_write<'p>(
        &self,
        paths: impl Iterator<Item = &'p str>,
    ) -> Vec<PathWriteGuard<'_>> {
        let stripes: std::collections::BTreeSet<usize> =
            paths.map(PathWriteLocks::stripe_of).collect();
        let mut guards = Vec::with_capacity(stripes.len());
        for stripe in stripes {
            guards.push(self.path_write_locks.lock_stripe(stripe).await);
        }
        guards
    }

    /// Live-corpus writes finished on this indexer since it was built (#10738).
    ///
    /// Why: every live write holds the indexer's read guard for its whole call,
    /// so a reader of this under the write guard sees every finished write.
    /// #12064: puts, deletes and hash rows all count, not only path puts.
    /// Test: `a_write_and_a_delete_in_the_carryover_window_stop_the_run`.
    pub(crate) fn live_writes_finished(&self) -> u64 {
        self.path_write_locks
            .released
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Count one live-corpus write when the returned guard drops (#12064).
    ///
    /// Why: a delete or a hash-row change that commits during a staged run's
    /// carryover copy is missing from staging just as a put is; the swap must
    /// see it to stop the run.
    /// What: a guard that adds one to [`Self::live_writes_finished`] on drop,
    /// whatever the write's outcome. Bind it before the write's first mutation.
    /// Test: `a_write_and_a_delete_in_the_carryover_window_stop_the_run`.
    pub(crate) fn count_live_write(&self) -> LiveWriteGuard<'_> {
        LiveWriteGuard(&self.path_write_locks.released)
    }

    /// [`Self::refuse_if_corpus_detached`], then [`Self::count_live_write`].
    ///
    /// Why (#12064): every live-corpus writer already passes the #10738
    /// detach check first, so this is the one place each of them is counted.
    pub(crate) fn admit_live_write(&self) -> Result<LiveWriteGuard<'_>> {
        self.refuse_if_corpus_detached()?;
        Ok(self.count_live_write())
    }

    /// Mark a replacement as running, from the delete to the commit, until the
    /// guard drops (#14411). `None` when `removed` is empty: nothing can be missed.
    /// Test: `a_search_during_a_save_still_finds_the_file`.
    pub(crate) fn mark_replacing(&self, removed: &[String]) -> Option<LiveWriteGuard<'_>> {
        let locks = &self.path_write_locks;
        (!removed.is_empty()).then(|| {
            locks.replace_started.fetch_add(1, SeqCst);
            LiveWriteGuard(&locks.replace_finished)
        })
    }

    /// How many replacements have begun, or `None` while one runs (#14411).
    pub(crate) fn replacements_settled(&self) -> Option<u64> {
        // `finished` first: it never passes `started`, so equal means idle.
        let finished = self.path_write_locks.replace_finished.load(SeqCst);
        Some(self.path_write_locks.replace_started.load(SeqCst)).filter(|s| *s == finished)
    }

    /// The record of refused writes (#13905).
    fn unsaved(&self) -> std::sync::MutexGuard<'_, UnsavedChunks> {
        let unsaved = self.path_write_locks.unsaved.lock();
        unsaved.unwrap_or_else(|e| e.into_inner())
    }

    /// Record `chunks` as refused by redb or by the vector store.
    ///
    /// Why (#13905): a refused write comes after the delete of the file's old
    /// rows, and a search reads chunk text from redb, so it missed the file
    /// without a word until a later write landed. redb has no row that names
    /// such a chunk, yet memory and the vector store can hold it, so every
    /// removal route also reads this record.
    /// What: in memory only. The file keeps no hash, so a rescan sends it again.
    /// Test: `a_refused_write_after_the_delete_marks_searches_until_a_rescan_lands_it`,
    /// `a_failed_vector_write_after_the_delete_marks_searches_until_a_write_lands`.
    pub(crate) fn mark_unsaved(&self, chunks: &[RawChunk]) {
        let mut unsaved = self.unsaved();
        for chunk in chunks {
            let ids = unsaved.entry(chunk.file.clone()).or_default();
            ids.insert(chunk.id.clone());
        }
    }

    /// Forget `files`: each one was saved, or is gone from every store (#13905).
    /// Test: `a_refused_file_that_is_deleted_or_emptied_leaves_no_mark`.
    pub(crate) fn clear_unsaved<'a>(&self, files: impl IntoIterator<Item = &'a str>) {
        let mut unsaved = self.unsaved();
        for file in files {
            unsaved.remove(file);
        }
    }

    /// Whether some file's last write was refused, so a search can miss it (#13905).
    pub(crate) fn has_unsaved_files(&self) -> bool {
        !self.unsaved().is_empty()
    }

    /// The files whose last write was refused (#13905).
    ///
    /// Why: a removal route that lists its files from redb never sees them.
    pub(crate) fn unsaved_files(&self) -> Vec<String> {
        self.unsaved().keys().cloned().collect()
    }

    /// `(chunk id, file)` of each refused chunk whose file `selects` names (#13905).
    pub(crate) fn unsaved_chunks(&self, selects: impl Fn(&str) -> bool) -> Vec<(String, String)> {
        let unsaved = self.unsaved();
        let files = unsaved.iter().filter(|(file, _)| selects(file));
        files
            .flat_map(|(file, ids)| ids.iter().map(move |id| (id.clone(), file.clone())))
            .collect()
    }

    /// `ids` plus the refused chunk ids of `file_path` (#13905).
    ///
    /// Why: with the chunk map evicted, or after a vector upsert that failed
    /// part-way, neither the map nor redb names a chunk the vector store holds.
    pub(crate) fn with_unsaved_ids(&self, file_path: &str, ids: &[String]) -> Vec<String> {
        let mut all: BTreeSet<String> = ids.iter().cloned().collect();
        all.extend(self.unsaved().get(file_path).into_iter().flatten().cloned());
        all.into_iter().collect()
    }

    /// Chunk ids the corpus holds for `file_path` that `fresh` does not reuse.
    ///
    /// What: the file's current ids minus `fresh`'s ids. `file_chunk_ids`
    /// reads redb when the map is still evicted (#10209), and
    /// [`Self::remove_superseded_chunks`] leaves memory untouched when the
    /// redb delete fails, so a retry finds the same ids. A failed redb read
    /// is an `Err`.
    pub(super) async fn superseded_chunk_ids(
        &self,
        file_path: &str,
        fresh: &[RawChunk],
    ) -> Result<Vec<String>> {
        let keep: std::collections::HashSet<&str> = fresh.iter().map(|c| c.id.as_str()).collect();
        let held = self.file_chunk_ids(file_path).await?;
        Ok(self
            .with_unsaved_ids(file_path, &held) // #13905
            .into_iter()
            .filter(|id| !keep.contains(id.as_str()))
            .collect())
    }

    /// Remove every chunk id from the HNSW store, corpus, embedding cache,
    /// and BM25 index.
    ///
    /// Why: shared by every chunk-delete path. Each lock is acquired once
    /// for the whole batch to bound write-lock contention.
    /// What: `FailClosed` deletes from redb first and returns its failure with
    /// memory untouched (#8959). The test-only `WarnOnly` drops the ids from
    /// memory, then deletes them from redb and only logs a failure.
    /// Test: `test_remove_chunk_ids_removes_from_results`;
    /// `FailClosed` by `a_failed_tombstone_delete_fails_the_write_and_leaves_no_old_ids_after_reopen`.
    pub(crate) async fn remove_chunks_from_stores(
        &self,
        ids: &[String],
        mode: RedbChunkDelete,
    ) -> Result<()> {
        match mode {
            #[cfg(test)]
            RedbChunkDelete::WarnOnly => {
                let _fence = self.rehydrate_write_fence().await; // #10209
                self.drop_chunk_ids_from_memory(ids).await;
                // Issue #28: mirror the deletion into the durable redb corpus.
                self.delete_chunks_from_redb(ids).await;
                Ok(())
            }
            // #8959: redb first, so a failure leaves the ids for a retry.
            RedbChunkDelete::FailClosed => self.remove_superseded_chunks(ids).await,
        }
    }

    /// Drop superseded ids from redb, then the corpus map, BM25 and HNSW.
    ///
    /// Why: a delete that only warned let `index_file` commit and answer `Ok`
    /// while redb kept the old rows, which the next boot loaded back.
    /// What: the redb delete runs first and its failure is returned before
    /// any in-memory structure changes.
    pub(super) async fn remove_superseded_chunks(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        // #10209: a rehydrate that read these rows must not publish them
        // back after they leave, so the delete waits for it to finish.
        let _fence = self.rehydrate_write_fence().await;
        let _replacing = self.mark_replacing(ids); // #14411
        self.try_delete_chunks_from_redb(ids).await?;
        self.drop_chunk_ids_from_memory(ids).await;
        Ok(())
    }

    /// Remove one file's chunks, entity list and content hash, redb first, in
    /// ONE redb write transaction (#11087).
    ///
    /// Why: the chunks and the hash left redb in separate transactions, so a
    /// process exit between them committed a hash with no chunks, and the
    /// next reindex hash-skipped the file forever.
    /// What: under the rehydrate fence, deletes `ids`, the entity row and the
    /// hash row of `file_path` in one transaction. A failure is an `Err` with
    /// every store unchanged. On success it drops the ids, the entity list and
    /// the in-process hash from memory. No corpus wired: memory only.
    /// #13905: the file's refused chunk ids go too, and then its record.
    /// Test: `a_term_between_a_batch_delete_and_insert_leaves_the_file_served_after_resume`;
    /// the refused arm by `a_refused_prune_delete_keeps_the_file_and_withholds_the_stamps`;
    /// a fault inside the transaction by
    /// `a_prune_fault_inside_the_delete_txn_keeps_rows_and_hash_11087`.
    pub(crate) async fn remove_file_rows_and_hash(
        &self,
        index_id: &crate::core::registry::IndexId,
        file_path: &str,
        ids: &[String],
    ) -> Result<()> {
        let _fence = self.rehydrate_write_fence().await; // #10209
        let ids = &self.with_unsaved_ids(file_path, ids); // #13905
        let _replacing = self.mark_replacing(ids); // #14411
        #[cfg(test)]
        if TEST_FAIL_CHUNK_DELETE
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected redb chunk delete failure (#8959 test seam)");
        }
        if let Some(corpus) = self.corpus.clone() {
            // #11087: the forget seam fails the one transaction after its
            // removes and before its commit (#9236).
            #[cfg(test)]
            let fail_in_txn = crate::service::reindex::hash::TEST_FAIL_FORGET_HASH
                .lock()
                .is_ok_and(|f| f.contains(&self.index_id));
            let (ids, file) = (ids.clone(), vec![file_path.to_string()]);
            tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                if fail_in_txn {
                    return corpus.delete_chunk_entity_and_hash_rows_failing_before_commit(
                        &ids, &file, &file,
                    );
                }
                corpus.delete_chunk_entity_and_hash_rows(&ids, &file, &file)
            })
            .await
            .map_err(|e| anyhow::anyhow!("redb file-row delete task failed: {e}"))?
            .map_err(|e| e.context("redb file-row delete"))?;
        }
        self.drop_chunk_ids_from_memory(ids).await;
        self.entities.write().await.remove(file_path);
        self.clear_unsaved([file_path]); // #13905
        crate::service::reindex::hash::hashes_for(index_id).remove(std::path::Path::new(file_path));
        Ok(())
    }

    /// Delete chunk ids from the durable redb corpus, reporting failure.
    ///
    /// What: `CorpusStore::delete_chunks` on a blocking worker. No corpus
    /// wired, or no ids, is `Ok`.
    pub(crate) async fn try_delete_chunks_from_redb(&self, ids: &[String]) -> Result<()> {
        #[cfg(test)]
        if TEST_FAIL_CHUNK_DELETE
            .lock()
            .is_ok_and(|f| f.contains(&self.index_id))
        {
            anyhow::bail!("injected redb chunk delete failure (#8959 test seam)");
        }
        let Some(corpus) = self.corpus.clone() else {
            return Ok(());
        };
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.to_vec();
        tokio::task::spawn_blocking(move || corpus.delete_chunks(&ids))
            .await
            .map_err(|e| anyhow::anyhow!("redb chunk delete task failed: {e}"))?
            .map_err(|e| e.context("redb chunk delete"))
    }
}
