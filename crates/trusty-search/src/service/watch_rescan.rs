//! Full-tree reconciliation for a dropped-event (`Flag::Rescan`) notification.
//!
//! Why: when the OS event queue overflows, `notify` reports the loss as a
//! `Flag::Rescan` event and the specific changed paths are gone for good —
//! nothing redelivers them. Without reconciliation the live index silently
//! misses every change in the dropped batch, and a search over those files
//! returns as though the edits never happened, which is indistinguishable from
//! a correct answer.
//!
//! What: [`reconcile_after_rescan`] re-walks the watched root with the same
//! walker the reindex pipeline uses, re-indexes every walked file in bounded
//! batches, drops every stored file proven deleted, and
//! rebuilds the symbol graph once at the end. Every failure is returned to the
//! caller rather than logged and swallowed, so the watch loop can re-arm
//! instead of advancing as though the tree were back in sync.
//!
//! Reconciliation scope is the FULL tree, deliberately. `Flag::Rescan`'s own
//! contract is "assume any file or folder might have been modified", so any
//! narrowing has to be justified against that. An mtime watermark is the
//! obvious candidate and is rejected: `rsync --times`, `cp -p`, and `tar -x`
//! all restore a file's old mtime, so an mtime filter can miss exactly the
//! writes this module exists to catch.
//!
//! What the pass DOES narrow is the work it does per file, not which files it
//! looks at (#6570). Every walked file is still read from disk and fingerprinted
//! with the same SHA-256 the reindex pipeline uses, so nothing is trusted from
//! file metadata. A file whose content bytes are byte-identical to what the
//! index already holds skips the tree-sitter parse, the embed, and the redb
//! commit — the pass keeps full-tree coverage and drops the cost that made an
//! overflow expensive. Measured before this: 22 passes in 48h, each reporting
//! `files_reindexed=17284 chunks_indexed=183348` on an unchanged tree.
//!
//! The deletion sweep judges every file the index stores, not only those this
//! process tracked, so the first pass after a restart applies the deletions
//! made while the daemon was down (#14284). It removes a file only when
//! [`deletion_proof`] proves it deleted.
//!
//! One limit is worth stating plainly rather than leaving to be discovered.
//! The walk uses [`WalkOptions::default`], so an index registered with
//! `follow_links: true` does not get its symlinked subtrees reconciled here —
//! the watch loop is constructed from a `CodeIndexer`, not an `IndexHandle`,
//! and cannot see that setting.
//!
//! Test: `crate::service::watch_rescan_tests`.
//!
//! [`reconcile_after_rescan`]: crate::service::watch_rescan::reconcile_after_rescan
//! [`WalkOptions::default`]: crate::service::walker::WalkOptions::default
//! [`deletion_proof`]: crate::service::deletion_proof

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::RwLock;

use crate::core::extract::read_content_with_cap;
use crate::core::indexer::PendingHashes;
use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::deletion_proof::{for_key, Presence};
use crate::service::indexed_files::IndexedFiles;
// #13888: parks a test inside the rescan windows below.
#[cfg(test)]
use crate::service::reindex::detach_hook;
pub(crate) use crate::service::rescan_retry::RescanGate;
use crate::service::walker::{skip_minified_content, walk_source_files};
// #7434: the reconcile keys and resolves through the index's root table.
use crate::service::watch_roots::WatchedRoot;
use crate::service::watcher::WatchEvent;

/// Files read and committed per batch.
///
/// Why: the reconcile reads file contents into memory before handing them to
/// the indexer. Reading a whole 14k-file tree at once would spike RSS on the
/// exact code path that runs when the machine is already under heavy load.
const RECONCILE_BATCH: usize = 256;

/// First retry delay after a failed reconcile; doubles per consecutive failure.
const RETRY_BASE: Duration = Duration::from_secs(5);

/// Ceiling on the retry backoff. The reconcile is retried forever rather than
/// abandoned — giving up would leave the daemon believing an index is in sync
/// when it is not, which is the failure this whole module exists to prevent.
const RETRY_MAX: Duration = Duration::from_secs(300);

/// What a reconcile pass changed. Reported by the watch loop.
///
/// #9212: `#[non_exhaustive]`, so a later counter is not a breaking change
/// for an out-of-crate reader; outside the crate, start from `Default`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RescanStats {
    /// Files re-read from disk and committed to the index.
    pub files_reindexed: usize,
    /// Chunks added across every batch.
    pub chunks_indexed: usize,
    /// Stored files removed because they are proven deleted (#14284).
    pub files_removed: usize,
    /// Files the walk found but could not read, so their current contents are
    /// NOT reflected in the index.
    ///
    /// Why: a per-file read failure must not abort the whole pass — one
    /// permanently unreadable file in a 14k-file tree would otherwise block
    /// every other file from ever being reconciled, and the retry would spin on
    /// it forever. But the pass returning `Ok` while some files were skipped is
    /// exactly the shape this fix exists to eliminate, so the count is carried
    /// out and the watch loop reports a non-zero value at `warn` rather than
    /// letting it disappear into a `debug` line.
    ///
    /// #14284: also a stored file whose deletion could not be proven — an
    /// absent or empty root, an unreadable folder, a failed stat. It is kept.
    pub files_unreadable: usize,
    /// Files the walk read and fingerprinted, whose content was byte-identical
    /// to what the index already holds, so nothing was re-parsed or committed
    /// for them (#6570).
    ///
    /// Why: this is the number that separates "the overflow found real work" —
    /// what a rescan is for — from "the overflow found nothing", which is what
    /// every one of the 22 observed passes actually found. Reported beside
    /// `files_reindexed` so the log line says which of the two happened.
    pub files_unchanged: usize,
    /// Files still on disk whose chunks were dropped because the index now
    /// excludes them: the walker's policy no longer admits a tracked file, or
    /// a walked file's content is sops-encrypted (#8922). A file with no
    /// chunks to drop is not counted.
    pub files_excluded: usize,
    /// #9230: files whose removal redb refused. Their chunks and
    /// `IndexedFiles` entry stay, so the retry this forces removes them.
    /// #14284: plus one when the index's stored files could not be listed.
    pub files_failed: usize,
}

impl RescanStats {
    /// Whether this pass left any file's state unknown or unremoved.
    pub fn is_complete(&self) -> bool {
        self.files_unreadable == 0 && self.files_failed == 0
    }
}

/// A reconcile pass that could not complete.
///
/// Why: the caller must be able to tell "the tree is reconciled" from "the tree
/// is still unreconciled", and a `Result<(), ()>` or a bare `warn!` cannot. The
/// variants name which half failed so the log line is actionable.
#[derive(Debug, thiserror::Error)]
pub enum RescanError {
    /// A batch of walked files could not be committed to the index.
    #[error("index '{index_id}': could not re-index a batch of {files} file(s) after a dropped-event rescan: {source}")]
    Index {
        /// Index whose reconcile failed.
        index_id: String,
        /// Number of files in the failed batch.
        files: usize,
        /// Underlying indexer error.
        #[source]
        source: anyhow::Error,
    },
    /// The registry no longer holds a handle for this index, so the pass could
    /// not learn which paths the index admits (#7396).
    ///
    /// Why: this used to be a bare `continue` in the watch loop, which
    /// discarded the dropped-event batch outright — no log, no failure count,
    /// no retry. The dropped paths are already unrecoverable at that point, so
    /// an absent handle must re-arm exactly like any other incomplete pass.
    #[error(
        "index '{index_id}': the registry holds no handle for this index, so the admission policy \
         for a dropped-event rescan is unknown"
    )]
    UnregisteredIndex {
        /// Index whose handle could not be resolved.
        index_id: String,
    },
    /// #14284: a reindex or an embed pass holds the index's permit. The pass
    /// did nothing and stays owed; the watch loop re-arms it.
    #[error("index '{index_id}': another task holds the index, so the rescan waits for a retry")]
    Busy {
        /// Index whose permit is taken.
        index_id: String,
    },
    /// #9059: an exclude glob does not parse, so the pass walks nothing. The
    /// watch loop re-arms it like any failed pass, so the first retry after a
    /// PATCH fixes the globs reconciles what changed during the hold.
    #[error("{message}")]
    Held {
        /// The held index.
        index_id: String,
        /// The hold reason, naming every invalid glob and the fix.
        message: String,
    },
    /// Chunks for a file that no longer exists could not be dropped. Since
    /// #9230 it is logged per file and counted in
    /// [`RescanStats::files_failed`], not returned.
    #[error("index '{index_id}': could not drop chunks for deleted file '{path}' after a dropped-event rescan: {source}")]
    Remove {
        /// Index whose reconcile failed.
        index_id: String,
        /// Corpus-relative path whose removal failed.
        path: String,
        /// Underlying indexer error.
        #[source]
        source: anyhow::Error,
    },
}

/// Reconcile the watched tree after the OS dropped an unknown batch of events.
///
/// Why: see the module docs — the dropped paths are unrecoverable, so the only
/// sound response is to re-derive the tree's state from disk.
///
/// What: walks `canonical_root`; for each batch of [`RECONCILE_BATCH`] files
/// reads the content through the office-document-aware extractor, commits the
/// batch and its content hashes with `index_files_batch_with_hashes`,
/// and records the ids in `indexed_files` so a later `Removed` event can still
/// find them. Then removes every stored file proven deleted (#14284), and
/// rebuilds the symbol graph once. Unreadable individual files are skipped at
/// `debug`, matching `watch_loop::handle_modified`; a batch commit failure
/// aborts the pass with [`RescanError`], and a refused per-file removal is
/// counted in [`RescanStats::files_failed`] (#9230).
///
/// #13721: this function is not gated on `refuse_incremental_write`. A
/// write-quarantined index holds no `CorpusStore`, so a bulk commit writes
/// nothing durable, but it still fills the in-memory chunk map, which search,
/// status and `chunk_count` then report. The watcher's rescan arm therefore
/// calls `reconcile_registered`, which refuses a quarantined index before
/// the walk.
///
/// Test: `rescan_reconcile_indexes_files_written_during_the_gap`,
/// `rescan_reconcile_drops_files_deleted_during_the_gap`,
/// `rescan_reconcile_skips_files_whose_content_did_not_change`,
/// `rescan_reconcile_keys_files_under_a_symlinked_root_alias`;
/// #12315 by `a_rescan_records_the_committed_window_ids` and
/// `a_failed_batch_commit_forgets_the_hash_so_the_next_rescan_readmits`;
/// #13896 by
/// `a_failed_redb_batch_write_fails_the_rescan_and_the_next_one_indexes_the_file`;
/// #14269 by `a_restart_after_a_rescan_reindexes_no_unchanged_file`;
/// #14284 by `an_offline_delete_leaves_nothing_after_one_restart_or_two`.
pub async fn reconcile_after_rescan(
    index_id: &IndexId,
    canonical_root: &Path,
    raw_root: &Path,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
) -> Result<RescanStats, RescanError> {
    // #11456: the unfiltered walk emits canonicalized paths, so a root passed
    // through a symlink alias (macOS `/var` -> `/private/var`) keyed nothing
    // and the pass returned Ok with zero stats. Resolve it as the walker does.
    let canonical_root =
        std::fs::canonicalize(canonical_root).unwrap_or_else(|_| canonical_root.to_path_buf());
    // #7434: a single-root index is the one-entry case of the root table.
    let roots = [WatchedRoot::from_pair(&canonical_root, raw_root)];
    reconcile_with_policy(index_id, &roots, indexer, indexed_files, None).await
}

/// Reconcile against the policy the registry currently holds for this index.
///
/// Why (#7396): the registry lookup belongs INSIDE the pass, not in front of
/// it. When it lived in the watch loop's match arm, a momentarily-absent handle
/// took a bare `continue` and the dropped-event batch was lost with nothing
/// scheduled to recover it — the exact silent data loss the `Flag::Rescan`
/// handling exists to prevent. Returning [`RescanError::UnregisteredIndex`]
/// instead routes the case through the recovery every other incomplete pass
/// already uses: [`rescan_follow_up`] counts it and [`schedule_rescan_retry`]
/// re-arms, so a handle that comes back reconciles the tree.
/// What: `registry` absent means this loop was started without one, which is
/// the pre-#7379 unfiltered behaviour and still reconciles the full root.
/// `registry` present but holding no handle is the failure above.
/// #13721: a write-quarantined index is refused first, before the registry
/// lookup and the walk. The refusal is counted by `refuse_incremental_write`
/// as op `rescan-reconcile`, nothing is read, written or swept, and the pass
/// returns `Ok` with zero stats, so [`rescan_follow_up`] answers `InSync` and
/// no retry is armed. A retry would only be refused again.
/// #14284: lists the files first, then holds the index's mutual-exclusion permit
/// for the reads, the writes and the sweep. Returns [`RescanError::Busy`] with
/// nothing changed when another task has the permit, or when a reindex ran or
/// the handle was replaced since the listing began.
/// Test: `a_stalled_listing_holds_no_permit_and_changes_no_row`,
/// `a_rescan_yields_to_a_running_reindex_and_stays_owed`,
/// `a_reindex_waits_for_a_running_rescan`,
/// `rescan_without_a_registered_handle_schedules_a_retry`,
/// `a_rescan_from_a_watch_with_a_stale_root_table_keeps_the_new_roots_keys`,
/// `a_rescan_of_a_quarantined_index_writes_nothing_and_arms_no_retry`.
pub(crate) async fn reconcile_registered(
    index_id: &IndexId,
    // #7434: every root of the index, primary first.
    roots: &[WatchedRoot],
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    registry: Option<&crate::core::registry::IndexRegistry>,
) -> Result<RescanStats, RescanError> {
    // #13721: the batch path below fills the in-memory chunk map even with no
    // corpus wired, so a quarantined index must not reach it.
    let target = roots
        .first()
        .map_or_else(String::new, |r| r.canonical().display().to_string());
    let refused = indexer
        .read()
        .await
        .refuse_incremental_write("rescan-reconcile", &target);
    if refused {
        return Ok(RescanStats::default());
    }
    let policy = match registry {
        Some(registry) => match registry.get(index_id) {
            Some(handle) => Some(handle),
            None => {
                return Err(RescanError::UnregisteredIndex {
                    index_id: index_id.to_string(),
                });
            }
        },
        None => None,
    };
    // #7434: a watch captured its root table at spawn; an add-root or a
    // relocate since then makes it stale. The live handle's table is the one
    // the policy walk covers, so it is the one keys are computed against.
    let live_table = policy
        .as_deref()
        .map(|h| WatchedRoot::table(&h.root_path, &h.additional_roots));
    let roots = live_table.as_deref().unwrap_or(roots);
    let handle = policy.as_deref();
    let busy = || RescanError::Busy {
        index_id: index_id.to_string(),
    };
    // #14284: a pass beside a reindex writes during its carryover copy, which
    // stops the reindex. Tried, never awaited, so the watch loop keeps applying
    // live edits. Before the teardown guard, the order a reindex takes them in.
    let claim = || {
        let permits = crate::service::reindex::index_semaphore(index_id);
        let permit = permits.try_acquire_owned().ok()?;
        let diag = handle.map(|h| h.walk_diagnostics.try_read());
        let diag = diag.transpose().ok()?;
        let walked_at = diag.and_then(|d| d.last_walk_started_at.clone());
        let holder = crate::service::reindex::mark_index_permit_holder(index_id, "rescan");
        Some((walked_at, holder, permit))
    };
    // #14284: taken and dropped, so a pass beside a reindex lists nothing. The
    // listing holds no permit: a stalled folder must not stop other indexes.
    let before = claim().ok_or_else(busy)?.0;
    // A reindex or a new handle since then makes the listing stale: list again.
    let reclaim = || {
        let held = claim().ok_or_else(busy)?;
        let live = registry.and_then(|r| r.get(index_id));
        let same = live.as_ref().map(Arc::as_ptr) == policy.as_ref().map(Arc::as_ptr);
        let fresh = same && held.0 == before;
        fresh.then_some(held).ok_or_else(busy)
    };
    reconcile_listed(index_id, roots, indexer, indexed_files, handle, reclaim).await
}

/// Reconcile with the current registered admission policy (#7379).
///
/// #8922: a walked file whose content is sops-encrypted has its chunks dropped
/// instead of indexed, and a tracked file the policy now excludes is dropped by
/// the sweep; both are counted in [`RescanStats::files_excluded`].
/// #9059: a held policy refuses with [`RescanError::Held`] before the walk.
/// #7434: walks and keys every root of `roots`, and the sweep resolves a
/// tracked `@root<n>/…` key against its own root.
/// Test: `rescan_drops_sops_files_and_files_the_policy_now_excludes`,
/// `every_ingest_path_refuses_a_held_index`, `rescan_covers_every_root`,
/// `rescan_does_not_sweep_another_root_s_files`,
/// `a_rescan_keeps_the_chunks_of_an_absent_additional_root`.
pub(crate) async fn reconcile_with_policy(
    index_id: &IndexId,
    roots: &[WatchedRoot],
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    policy: Option<&crate::core::registry::IndexHandle>,
) -> Result<RescanStats, RescanError> {
    reconcile_listed(index_id, roots, indexer, indexed_files, policy, || Ok(())).await
}

/// [`reconcile_with_policy`], calling `claim` between the listing and the rest.
///
/// Why (#14284): a listing can stall, so it must not hold what `claim` takes.
/// What: `claim`'s value is held for the reads, the writes and the sweep; its
/// error ends the pass with nothing changed.
/// Test: `a_stalled_listing_holds_no_permit_and_changes_no_row`.
async fn reconcile_listed<P>(
    index_id: &IndexId,
    roots: &[WatchedRoot],
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    policy: Option<&crate::core::registry::IndexHandle>,
    claim: impl FnOnce() -> Result<P, RescanError>,
) -> Result<RescanStats, RescanError> {
    if let Some(hold) = policy.and_then(crate::service::exclude_hold::hold) {
        return Err(RescanError::Held {
            message: hold.reason(),
            index_id: hold.index_id,
        });
    }
    // #7434: the policy walk covers every root; the unfiltered walk does too.
    let walked: Vec<PathBuf> = match policy {
        Some(handle) => crate::service::index_admission::walk(handle).files,
        None => roots
            .iter()
            .flat_map(|r| walk_source_files(r.canonical()).files)
            .collect(),
    };
    let _claimed = claim()?;
    // #11655: the index's own office/PDF cap; defaults with no policy handle.
    let office_cap = policy.map_or_else(
        || crate::service::size_caps::FileSizeCaps::default().office,
        |h| h.size_caps.office,
    );
    let mut stats = RescanStats::default();
    let mut live: HashSet<PathBuf> = HashSet::with_capacity(walked.len());
    // #9230: a delete whose rows left redb stamps the corpus once, below.
    let mut delete_committed = false;
    // #14269: files the hash skip keeps, tracked below when they are not yet.
    let mut unchanged: Vec<PathBuf> = Vec::new();

    // #6570: unchanged files are skipped by their stored content hash.
    let hashes = stored_hashes(index_id, indexer).await;
    // #14269: hashes that wait for the snapshot holding their files' vectors.
    let mut pending = PendingHashes::new();
    // #3049: the reconcile is a writer, so it takes this index's teardown-lock
    // read side for the whole pass, exactly as `handle_modified` does.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(index_id).await;

    for batch in walked.chunks(RECONCILE_BATCH) {
        let mut payload: Vec<(String, String)> = Vec::with_capacity(batch.len());
        let mut recorded: Vec<(PathBuf, String)> = Vec::with_capacity(batch.len());
        let mut fingerprints: Vec<(String, String)> = Vec::with_capacity(batch.len());

        // #14284: read together, as the reindex does, so stalled files share
        // one read limit. `bounded_io::READ_SLOTS` caps the reads at once.
        let reads = batch
            .iter()
            .map(|abs| read_content_with_cap(abs, office_cap));
        let contents = futures::future::join_all(reads).await;
        for (abs, content) in batch.iter().zip(contents) {
            let content = match content {
                Ok(content) => content,
                Err(err) => {
                    // Counted into `files_unreadable`, not just logged — this
                    // file's contents are now unknown to the index.
                    stats.files_unreadable += 1;
                    tracing::debug!(%err, ?abs, "rescan reconcile: skip unreadable file");
                    continue;
                }
            };
            // Same relative key `handle_modified` records, so the two paths
            // never disagree about what a file is called in the corpus.
            // #7434: through the root that owns `abs`, as the watcher keys it.
            // A walked file no root owns is skipped, never keyed absolute: an
            // absolute key next to the tracked `@root<n>/…` one would let the
            // sweep drop that root's chunks.
            let Some(rel) = crate::service::watch_roots::key_for(roots, abs) else {
                tracing::warn!(index_id = %index_id, path = %abs.display(), "rescan reconcile: no index root owns this walked file; skipped (#7434)");
                continue;
            };
            let key = PathBuf::from(&rel);
            // #8922: checked before the hash skip — a hash recorded before
            // the content check existed may sit over plaintext chunks. The
            // file stays `live`, so the sweep below never counts it as gone.
            if crate::core::sops::is_sops_encrypted(&content) {
                live.insert(key.clone());
                // #9230: a refused purge keeps the file's chunks and entry.
                let Some((removed, committed)) = drop_file(index_id, indexer, &rel).await else {
                    stats.files_failed += 1;
                    continue;
                };
                delete_committed |= committed;
                if removed > 0 {
                    stats.files_excluded += 1;
                }
                indexed_files.take(&key).await;
                continue;
            }
            // #6570: the file was still read and hashed, so this is a decision
            // about its CONTENT, not about its mtime. `live` is populated either
            // way — a skipped file is present on disk and must never look like a
            // deletion to `sweep_deleted`.
            let fingerprint = crate::service::reindex::hash::hash_content(&content);
            if hashes.get(&key).is_some_and(|h| *h == fingerprint) {
                stats.files_unchanged += 1;
                live.insert(key.clone());
                unchanged.push(key);
                continue;
            }
            // #12159: a dropped-event rescan is the watcher too; a file new
            // to the index passes the same budget gate a live save does.
            // #14864: minified content is skipped, as the full reindex skips it.
            if skip_minified_content("rescan reconcile", abs, &content)
                || !crate::service::watch_budget::admit(index_id, roots, indexer, abs, &rel).await
            {
                live.insert(key);
                continue;
            }
            live.insert(key.clone());
            recorded.push((key, rel.clone()));
            fingerprints.push((rel.clone(), fingerprint));
            payload.push((rel, content));
        }

        if payload.is_empty() {
            continue;
        }

        let index_err = |source| RescanError::Index {
            index_id: index_id.to_string(),
            files: payload.len(),
            source,
        };
        // #14269: forgets each file's hash before a row changes. Hashes that
        // need no vector snapshot are stored here; the rest come back.
        let batch = indexer
            .read()
            .await
            .index_files_batch_with_hashes(&payload, &fingerprints)
            .await;
        let (added, claims) = match batch {
            Ok(done) => done,
            Err(source) => {
                // The batches before this one landed; the retry skips them.
                pending.settle(indexer, true).await;
                // #13896: redb-refused chunks stay in memory; a delete must find them.
                let idx = indexer.read().await;
                indexed_files.record_landed(&idx, recorded).await;
                return Err(index_err(source));
            }
        };
        #[cfg(test)]
        detach_hook::at(&index_id.0, detach_hook::Window::RescanCommit).await;
        // #12315: the ids the batch committed (windows), not the parse.
        let mut committed = Vec::with_capacity(recorded.len());
        for (key, rel) in recorded {
            let ids = indexer.read().await.file_chunk_ids(&rel).await;
            committed.push((key, ids.map_err(index_err)?));
        }
        pending.add(indexer, claims, added).await;
        stats.files_reindexed += payload.len();
        stats.chunks_indexed += added;
        for (key, ids) in committed {
            indexed_files.record(key, ids).await;
        }
    }
    pending.settle(indexer, true).await;
    if let Err(err) = track_unchanged(indexer, indexed_files, unchanged).await {
        stats.files_failed += 1;
        tracing::warn!(index_id = %index_id, "rescan reconcile: could not track the unchanged files; will retry (#14269): {err:#}");
    }

    // #14284: judges every stored file; a root that cannot vouch for its files
    // (#7434: absent, say) keeps them all.
    let swept = sweep_deleted(
        index_id,
        roots,
        &hashes,
        indexer,
        indexed_files,
        &live,
        policy,
    )
    .await;
    stats.files_removed = swept.deleted;
    stats.files_excluded += swept.excluded;
    stats.files_failed += swept.failed;
    stats.files_unreadable += swept.unproven;

    if stats.files_reindexed > 0 || stats.files_removed > 0 || stats.files_excluded > 0 {
        // One rebuild for the whole pass — `index_files_batch_with_hashes` and
        // `remove_file_no_kg_rebuild`'s public sibling both defer it, and the
        // graph is O(N + E) over the entire corpus.
        indexer.read().await.rebuild_symbol_graph_now().await;
    }
    if delete_committed || swept.committed {
        let idx = indexer.read().await;
        idx.record_incremental_commit("rescan delete").await;
    }

    Ok(stats)
}

/// Whether the index stores any chunk or content hash (#14284).
///
/// Why: with none there is no offline delete for a start rescan to apply, and
/// on a new index that rescan would do the first reindex's work beside it.
/// What: a failed read answers `true`, so the rescan still runs.
/// Test: `a_watch_start_on_an_index_with_no_stored_rows_asks_for_no_rescan`,
/// `a_watch_start_applies_an_offline_delete_on_every_backend`.
pub(crate) async fn holds_rows(indexer: &Arc<RwLock<CodeIndexer>>) -> bool {
    let idx = indexer.read().await;
    let chunked = idx.indexed_file_set().await;
    let corpus = idx.corpus_store();
    drop(idx);
    if !chunked.is_ok_and(|files| files.is_empty()) {
        return true;
    }
    let Some(corpus) = corpus else {
        return false;
    };
    let hashes = tokio::task::spawn_blocking(move || corpus.load_file_hashes()).await;
    !matches!(hashes, Ok(Ok(rows)) if rows.is_empty())
}

/// Track the chunk ids of unchanged files the tracker does not hold (#14269).
///
/// Why: the first pass after a boot used to re-index, and so track, every
/// file. Now it skips the unchanged ones, and an untracked file's chunks
/// survive its deletion: the watcher's delete and [`sweep_deleted`] both act
/// on tracked files only.
/// What: reads the ids in one pass and records them, an empty list included.
/// No-op when every file is tracked, which is every later pass.
/// Test: `a_watcher_delete_of_a_skipped_file_takes_its_chunks_and_its_hash`.
async fn track_unchanged(
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    unchanged: Vec<PathBuf>,
) -> anyhow::Result<()> {
    let tracked: HashSet<PathBuf> = indexed_files.paths().await.into_iter().collect();
    let files: std::collections::BTreeSet<String> = unchanged
        .iter()
        .filter(|key| !tracked.contains(*key))
        .map(|key| key.to_string_lossy().into_owned())
        .collect();
    if files.is_empty() {
        return Ok(());
    }
    let ids = indexer.read().await.chunk_ids_by_file(files).await?;
    for (file, ids) in ids {
        indexed_files.record(PathBuf::from(file), ids).await;
    }
    Ok(())
}

/// The stored content hashes this pass skips unchanged files with (#6570).
///
/// Why: re-reading the whole tree after every overflow is the cost the skip
/// removes. #14269: the hashes come from redb and stay in this pass. The
/// in-process cache belongs to the reindex: one that resumes fills it from
/// staging only, and a live hash added there would make it skip a file whose
/// chunks staging lacks. A cached hash can also outlive a failed save.
/// What: every stored `(file, hash)` row. An unreadable table answers none,
/// which costs a full pass. An index with no corpus has only the cache.
/// Test: `rescan_reconcile_warms_the_hash_cache_from_the_corpus`,
/// `a_single_file_write_before_the_first_rescan_keeps_the_stored_hashes_in_use`,
/// `a_rescan_adds_nothing_to_a_resumed_reindexs_hash_cache`,
/// `a_rollback_while_a_rescan_warms_the_cache_leaves_no_stale_hash`.
async fn stored_hashes(
    index_id: &IndexId,
    indexer: &Arc<RwLock<CodeIndexer>>,
) -> HashMap<PathBuf, String> {
    let Some(corpus) = indexer.read().await.corpus_store() else {
        return crate::service::reindex::hash::hashes_for(index_id)
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
    };
    let loaded = tokio::task::spawn_blocking(move || corpus.load_file_hashes()).await;
    #[cfg(test)]
    detach_hook::at(&index_id.0, detach_hook::Window::RescanWarm).await;
    match loaded {
        Ok(Ok(entries)) => entries
            .into_iter()
            .map(|(path, hash)| (PathBuf::from(path), hash))
            .collect(),
        Ok(Err(err)) => {
            tracing::warn!(index_id = %index_id, "rescan reconcile: stored file hashes are unreadable; every file is indexed again: {err:#}");
            HashMap::new()
        }
        Err(err) => {
            tracing::warn!(index_id = %index_id, %err, "rescan reconcile: file-hash load task did not complete");
            HashMap::new()
        }
    }
}

/// Drop one file's chunks and content hash. Returns `(removed, committed)`,
/// or `None` when the fail-closed purge failed: logged at `warn` as
/// [`RescanError::Remove`], with the file's chunks and hash left in place.
///
/// Why (#8922): the hash goes with the chunks, or a re-admitted unchanged file
/// is hash-skipped forever. No per-file graph rebuild: the pass rebuilds once.
/// #9230: `committed` (rows left redb) makes the pass stamp the corpus; a
/// failure is counted per file, never aborting the pass.
/// Caller obligation (#3049): the same as [`sweep_deleted`]'s — the caller
/// holds the teardown guard; declared in `scripts/teardown-guard-manifest.tsv`.
async fn drop_file(
    index_id: &IndexId,
    indexer: &Arc<RwLock<CodeIndexer>>,
    path: &str,
) -> Option<(usize, bool)> {
    let idx = indexer.read().await;
    match idx.purge_file_committed(index_id, path).await {
        Ok(purged) => Some(purged),
        Err(source) => {
            let err = RescanError::Remove {
                index_id: index_id.to_string(),
                path: path.to_string(),
                source,
            };
            tracing::warn!("rescan reconcile: {err:#}; kept for retry (#9230)");
            None
        }
    }
}

/// What [`sweep_deleted`] removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Swept {
    /// Stored files proven deleted.
    deleted: usize,
    /// Tracked files still on disk that the policy now excludes (#8922).
    excluded: usize,
    /// #9230: some removal's rows left redb, so the pass stamps the corpus.
    committed: bool,
    /// #9230: removals redb refused; each file stays for a retry.
    failed: usize,
    /// #14284: files kept because nothing proves them deleted or present.
    unproven: usize,
}

/// Raise the index generation before a pass removes a file it never tracked.
///
/// Why (#14284): such a file may be one a client pushed, and the client asked
/// for no removal. SPEC-OKF-01 §5.6 D1 wants the identity to change then, as
/// the reindex prune changes it (#10738).
/// What: a failed raise makes the identity unreadable until one succeeds, so
/// the removal goes on and no reader sees the old value.
/// Test: `an_offline_delete_of_a_folder_is_swept_and_raises_the_generation`.
async fn raise_generation(index_id: &IndexId, indexer: &Arc<RwLock<CodeIndexer>>) {
    let corpus = indexer.read().await.corpus_store();
    let id = index_id.0.clone();
    let raised = tokio::task::spawn_blocking(move || {
        crate::service::index_identity::bump_with_pending(&id, corpus.as_deref(), "rescan_delete")
    })
    .await;
    if !matches!(raised, Ok(true)) {
        tracing::warn!(index_id = %index_id, "rescan: the index generation was not raised (#14284)");
    }
}

/// Every file the index holds something for: tracked, chunked or hashed.
///
/// Why (#14284): the tracker is empty after a restart, and a file with no
/// chunks has only a hash row.
/// What: `hashes` is the pass's own read. A failed listing is `Err`, and the
/// caller then judges the other two sources only.
async fn stored_files(
    tracked: &HashSet<PathBuf>,
    hashes: &HashMap<PathBuf, String>,
    indexer: &Arc<RwLock<CodeIndexer>>,
) -> (BTreeSet<PathBuf>, anyhow::Result<()>) {
    let mut files: BTreeSet<PathBuf> = tracked.iter().chain(hashes.keys()).cloned().collect();
    let idx = indexer.read().await;
    // #13905: no store lists a refused write's file once the chunk map is evicted.
    files.extend(idx.unsaved_files().into_iter().map(PathBuf::from));
    let chunked = idx.indexed_file_set().await;
    let listed = chunked.map(|chunked| files.extend(chunked.into_iter().map(PathBuf::from)));
    (files, listed)
}

/// Remove stored files that the walk did not find: files proven deleted, and
/// tracked files the index's policy now excludes.
///
/// Why: an overflow drops deletions as readily as writes, and a deletion that
/// is never applied leaves a phantom file answering searches forever. #14284:
/// so does a deletion made while the daemon was down. #8922: a file that
/// became excluded — a new `exclude_globs` entry, a narrowed extension list —
/// answers searches forever the same way.
///
/// What: judges each of [`stored_files`] absent from `live` with
/// [`for_key`]. `Deleted` is removed, and `Unproven` is kept and counted, so
/// the pass is retried. A file still on disk is removed only when it is
/// tracked, `policy` holds and [`crate::service::index_admission::admits`]
/// answers `Excluded`; an `Included` or undetermined answer keeps it (#7396),
/// and with no policy there is nothing to judge it against. An untracked file
/// on disk is kept: a client may have pushed it (#14284).
/// Test: `an_offline_delete_leaves_nothing_after_one_restart_or_two`,
/// `an_absent_root_removes_nothing_and_is_retried`,
/// `an_untracked_file_outside_the_walk_is_kept`.
///
/// Caller obligation (#3049): the purge in [`drop_file`] is a durable write
/// and this function does NOT take the teardown guard — [`reconcile_after_rescan`] holds
/// it across the call, and is the only caller. Do not add a second caller
/// without one, and do not "fix" this by acquiring the guard here: that is the
/// read side twice on one task, and once a concurrent DELETE queues for the
/// write side the second read parks behind it while this task still holds the
/// first, deadlocking the pass.
async fn sweep_deleted(
    index_id: &IndexId,
    roots: &[WatchedRoot],
    hashes: &HashMap<PathBuf, String>,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    live: &HashSet<PathBuf>,
    policy: Option<&crate::core::registry::IndexHandle>,
) -> Swept {
    use crate::service::index_admission::{admits, Admission};
    let mut swept = Swept::default();
    let tracked: HashSet<PathBuf> = indexed_files.paths().await.into_iter().collect();
    let (files, listed) = stored_files(&tracked, hashes, indexer).await;
    if let Err(err) = listed {
        swept.failed += 1;
        tracing::warn!(index_id = %index_id, "rescan: could not list the stored files; will retry (#14284): {err:#}");
    }
    let mut raised = false;
    let mut first_unproven: Option<String> = None;
    for file in files.iter().filter(|file| !live.contains(*file)) {
        // #7434: an `@root<n>/…` key is judged at its own root, not the primary.
        let (abs, found) = for_key(roots, file);
        let excluded = match found {
            Presence::Deleted => false,
            Presence::Outside => continue,
            Presence::Unproven(reason) => {
                swept.unproven += 1;
                first_unproven.get_or_insert(reason);
                continue;
            }
            // #8922: on disk but excluded by the current policy is a removal
            // too. #14284: `admits` also answers `Excluded` for a path that is
            // gone, so the file must still be there after it.
            Presence::OnDisk => {
                let out = tracked.contains(file)
                    && policy.is_some_and(|h| admits(h, &abs) == Admission::Excluded)
                    && for_key(roots, file).1 == Presence::OnDisk;
                if !out {
                    continue;
                }
                true
            }
        };
        if !raised && !tracked.contains(file) {
            raise_generation(index_id, indexer).await;
            raised = true;
        }
        let Some((removed, committed)) =
            drop_file(index_id, indexer, &file.display().to_string()).await
        else {
            swept.failed += 1;
            continue;
        };
        swept.committed |= committed;
        indexed_files.take(file).await;
        if excluded {
            // #8922: counted only when chunks actually left.
            if removed > 0 {
                swept.excluded += 1;
            }
        } else {
            swept.deleted += 1;
        }
    }
    if let Some(reason) = first_unproven {
        tracing::warn!(index_id = %index_id, files = swept.unproven, %reason, "rescan: files not on disk are kept, because nothing proves them deleted; will retry (#14284)");
    }
    swept
}

/// What the watch loop owes after a reconcile pass finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RescanFollowUp {
    /// Every walked file is reconciled. Clear the consecutive-failure count.
    InSync,
    /// The tree is still not in sync. Schedule a retry as this attempt number.
    Retry {
        /// 1-based consecutive-failure count, which drives [`retry_backoff`].
        attempt: u32,
    },
}

/// Map a finished reconcile pass to the watch loop's next step.
///
/// Why: a pass falls short in two ways — it returns [`RescanError`], or it
/// returns `Ok` having skipped files it could not read — and the loop answered
/// them differently. The partial case reset the failure count and scheduled
/// nothing, so a transiently unreadable file was reindexed only if some later
/// event happened to touch it. That is the same silent staleness a dropped
/// `Flag::Rescan` produces, reached through this module's own error handling
/// instead of through the lost events, so it gets the same answer: re-arm.
///
/// What: returns [`RescanFollowUp::InSync`] only for an `Ok` whose
/// [`RescanStats::is_complete`] holds; every other outcome is a retry at
/// `consecutive_failures + 1`. Keeping the decision here rather than in the
/// loop's match arms is what makes it one decision instead of three.
///
/// A permanently unreadable file therefore re-walks the tree every
/// [`RETRY_MAX`] forever. That is the cost this module already accepts for a
/// failed pass, and for the same reason: the alternative is a daemon that
/// believes an index is in sync when it is not.
///
/// Test: `rescan_follow_up_clears_the_counter_only_when_the_tree_is_in_sync`,
/// `rescan_partial_pass_schedules_a_retry_that_fires`.
pub(crate) fn rescan_follow_up(
    outcome: Result<&RescanStats, &RescanError>,
    consecutive_failures: u32,
) -> RescanFollowUp {
    if matches!(outcome, Ok(stats) if stats.is_complete()) {
        RescanFollowUp::InSync
    } else {
        RescanFollowUp::Retry {
            attempt: consecutive_failures.saturating_add(1),
        }
    }
}

/// Re-arm a failed reconcile by pushing another [`WatchEvent::Rescan`] onto the
/// watch loop's own channel after a backoff.
///
/// Why: a pass that did not fully reconcile leaves the index out of sync.
/// Returning to the event loop at that point would leave the daemon serving
/// stale results with nothing scheduled to fix them — the same silent miss, one
/// layer up. Re-queueing keeps the loop in the "not yet reconciled" state until
/// a pass actually succeeds.
///
/// What: one [`RescanGate`] of its own, armed once: a detached timer sends one
/// `Rescan`. If the watch loop has been torn down the timer simply expires.
///
/// Every watch-task caller goes through [`RescanGate`], which is what keeps
/// retries from stacking (#7396). The gate admits two callers and treats them
/// differently: a [`RescanFollowUp::Retry`] arms unconditionally, because its
/// `attempt` carries the backoff and supersedes any coarser timer; a deferred
/// live admission arms only when nothing is already armed. A batch of N
/// undecidable events therefore costs one timer and one full-tree reconcile,
/// not N of each.
///
/// Test: `rescan_partial_pass_schedules_a_retry_that_fires`,
/// `rescan_retry_backoff_grows_and_saturates`,
/// `crate::service::index_admission::tests::three_undecidable_events_schedule_exactly_one_rescan`.
pub fn schedule_rescan_retry(tx: UnboundedSender<WatchEvent>, consecutive_failures: u32) {
    RescanGate::new(tx).arm_retry(consecutive_failures);
}

/// Exponential backoff for reconcile retries, saturating at [`RETRY_MAX`].
///
/// `consecutive_failures` is 1-based: the first failure waits [`RETRY_BASE`].
pub(crate) fn retry_backoff(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(16);
    RETRY_BASE
        .saturating_mul(1u32.checked_shl(shift).unwrap_or(u32::MAX))
        .min(RETRY_MAX)
}

#[cfg(test)]
#[path = "watch_rescan_tests.rs"]
mod watch_rescan_tests;
