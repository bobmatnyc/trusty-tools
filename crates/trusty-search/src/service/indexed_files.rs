//! Service-level mapping from `PathBuf` → chunk IDs currently in the index.
//!
//! Why: `CodeIndexer` exposes `add_chunk` / `purge_file_committed` keyed by chunk ID,
//! but the [`crate::service::watcher::FileWatcher`] only knows file paths. We must
//! remember which chunk IDs a given file produced so a subsequent
//! `WatchEvent::Removed` can drop them. Tracking this in core would couple
//! the indexer to filesystem semantics; keeping it at the service layer keeps
//! `trusty-search-core` filesystem-agnostic.
//!
//! What: A thread-safe `HashMap<PathBuf, Vec<String>>` behind an `RwLock`.
//! Insert is `O(chunks)`; lookup is `O(1)`; takes ownership of the chunk-id
//! list on removal so the caller can iterate without holding the lock.
//!
//! Test: covered indirectly via [`crate::service::watch_loop`] integration tests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::RwLock;

/// Maps each indexed file path to the chunk IDs it produced. Cloning is cheap
/// (just bumps the `Arc`); the same handle is shared across the watch loop
/// and any other caller that needs to surrender chunks for a given file.
#[derive(Clone, Default)]
pub struct IndexedFiles {
    inner: Arc<RwLock<HashMap<PathBuf, Vec<String>>>>,
    /// #14284: the index's one rescan retry; its watch loops share it here.
    rescan_retry: Arc<crate::service::rescan_retry::RescanRetry>,
    /// #14513: the index's files that could not be read, shared the same way.
    unreadable: Arc<crate::service::unreadable_files::UnreadableFiles>,
}

impl IndexedFiles {
    /// Construct an empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `path` currently owns `chunk_ids`. Replaces any prior list
    /// — callers should remove the old chunks first if they want them dropped.
    pub async fn record(&self, path: PathBuf, chunk_ids: Vec<String>) {
        self.inner.write().await.insert(path, chunk_ids);
    }

    /// Record the chunks a failed batch of `files` left in the index (#13896).
    ///
    /// Why: a batch redb refused stays in memory. A live delete before the retry
    /// acts on a tracked file or on redb rows, so an untracked file kept its
    /// chunks and the shutdown flush would write them to redb.
    /// What: records each file's current chunk ids, as `handle_modified` does
    /// for a failed write. A file with none, or whose ids cannot be read, keeps
    /// the entry it had.
    /// Test: `a_live_delete_after_a_failed_batch_write_leaves_no_chunk`,
    /// `a_file_deleted_after_a_failed_batch_write_leaves_no_chunk`.
    pub(crate) async fn record_landed(
        &self,
        idx: &crate::core::CodeIndexer,
        files: Vec<(PathBuf, String)>,
    ) {
        for (key, rel) in files {
            match idx.file_chunk_ids(&rel).await {
                Ok(ids) if !ids.is_empty() => self.record(key, ids).await,
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(file = %rel, "could not read the chunks a failed batch left (#13896): {err:#}");
                }
            }
        }
    }

    /// Remove the mapping for `path`, returning the chunk IDs that were
    /// associated with it (if any). The returned Vec can be used to drive
    /// per-chunk removal from the indexer. #14513: the callers replace a file
    /// they have read or remove it, so it also leaves the unreadable files.
    pub async fn take(&self, path: &Path) -> Option<Vec<String>> {
        self.unreadable.forget(path);
        self.inner.write().await.remove(path)
    }

    /// The rescan retry every watch loop of this index shares (#14284).
    pub(crate) fn rescan_retry(&self) -> &Arc<crate::service::rescan_retry::RescanRetry> {
        &self.rescan_retry
    }

    /// The files of this index that could not be read (#14513).
    pub(crate) fn unreadable(&self) -> &Arc<crate::service::unreadable_files::UnreadableFiles> {
        &self.unreadable
    }

    /// Snapshot of every file path currently tracked.
    ///
    /// Why: the dropped-event reconcile in [`crate::service::watch_rescan`] must
    /// find files that were deleted while the OS event queue was overflowing.
    /// Those deletions are unrecoverable from the event stream, so the only way
    /// to spot them is to compare what we believe is indexed against what the
    /// walker still finds on disk.
    /// What: clones the key set under a read lock so the caller can iterate
    /// without holding it (removal takes the write lock).
    /// Test: `rescan_reconcile_drops_files_deleted_during_the_gap` in
    /// `crate::service::watch_rescan_tests`.
    pub async fn paths(&self) -> Vec<PathBuf> {
        self.inner.read().await.keys().cloned().collect()
    }

    /// Number of distinct files currently tracked. Test-only accessor.
    #[cfg(test)]
    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }

    /// Whether no files are tracked. Test-only accessor.
    #[cfg(test)]
    pub async fn is_empty(&self) -> bool {
        self.inner.read().await.is_empty()
    }
}
