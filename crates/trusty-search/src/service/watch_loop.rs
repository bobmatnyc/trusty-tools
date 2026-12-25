//! Glue between [`crate::service::watcher::FileWatcher`] and `CodeIndexer`.
//!
//! Why: The watcher emits raw filesystem events; the indexer wants
//! `index_file` / `remove_chunk_ids_committed` calls. This module bridges them and
//! maintains an [`IndexedFiles`] side-map so that file deletions can locate
//! the chunk IDs that need to come out of the HNSW + corpus.
//!
//! What: [`spawn_watch_loop`] starts the [`FileWatcher`] and a long-running
//! tokio task that consumes events. Returns a `WatcherTask` handle that owns
//! both the `FileWatcher` (so dropping it stops the OS watcher) and the
//! `JoinHandle` of the consumer task.
//!
//! Test: integration test below boots the loop on a temp dir, writes a file,
//! and asserts the indexer's `chunk_count()` increases.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::core::chunker::chunk_ast;
use crate::core::CodeIndexer;
use anyhow::Result;
use tokio::sync::mpsc;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

use crate::core::file_events::FileEventKind;
use crate::service::indexed_files::IndexedFiles;
use crate::service::walker::{rel_path_is_credential, should_skip_path_with_caps};
use crate::service::watch_rescan::{RescanError, RescanFollowUp};
// #7434: which root a watch covers, and its slot in the index's root table.
use crate::service::watch_roots::WatchedRoot;
use crate::service::watcher::{host_watch_mode, start_sends_rescan, FileWatcher, WatchEvent};
use crate::service::watcher_teardown::{
    drop_bounded_async, drop_bounded_blocking, WatcherGuard, WATCHER_TEARDOWN_BOUND,
};

/// Handle for a running watch loop. Drop it (or call [`WatcherTask::stop`]) to
/// stop watching: the OS watcher is torn down and the consumer task is aborted.
///
/// Why: issue #1621 wires the watcher into the daemon and requires it to honour
/// graceful shutdown (SIGTERM). The previous handle only dropped the
/// `FileWatcher` — which stops the OS watch — but *detached* the consumer task
/// (dropping a `JoinHandle` leaves the task running). Holding an `AbortHandle`
/// and aborting it on `Drop` guarantees the consumer task is actually cancelled
/// when the manager tears watchers down, so no orphaned tasks survive a stop.
/// What: owns the OS watcher (OS watch lifetime) and the consumer task's
/// `JoinHandle`; `Drop` aborts the consumer and tears the watcher down within
/// `teardown_bound` (#9315, see `watcher_teardown`).
/// Test: `watcher_task_stop_aborts_consumer` below,
/// `dropping_a_watcher_task_is_bounded_too`.
pub struct WatcherTask {
    // #9315: type-erased so teardown can move it to its own thread, and so a
    // test can install a guard whose drop blocks. `None` once torn down.
    watcher: Option<WatcherGuard>,
    join: JoinHandle<()>,
    // #9315: names the index in the stuck-teardown warning.
    label: String,
    teardown_bound: Duration,
}

impl WatcherTask {
    /// Stop watching and WAIT for the consumer task to terminate.
    ///
    /// Why: the consumer task owns a clone of the index's
    /// `Arc<RwLock<CodeIndexer>>`, and that indexer owns the index's open redb
    /// corpus. redb is single-open, so until the task is gone the corpus file
    /// cannot be reopened. `abort()` alone does not give that: it drops the
    /// future inline only when the task is idle, and a task that is actively
    /// running keeps its captured `Arc` until it reaches its next await point on
    /// some other worker thread. `DELETE /indexes/:id` then released its
    /// teardown guard while the previous generation's corpus was still open, so
    /// a recreate under the same id hit `DatabaseAlreadyOpen`, set
    /// `corpus_open_failed`, and answered `500` — see #3049 and
    /// `unregister_index`. Measured: the watcher held the indexer at the end of
    /// every one of 60 delete runs; the test only passed because the drop
    /// usually landed inside `open_corpus_with_retry`'s single 50 ms retry.
    /// What: aborts the consumer `JoinHandle` and awaits it. A cancelled task
    /// resolves to `Err(JoinError::Cancelled)`, which is the expected outcome
    /// and is discarded. The wait is bounded by construction: an idle or
    /// lock-parked task is dropped by `abort()` itself, and a running one
    /// cancels at its next await. Only then is the OS watcher dropped, on its
    /// own thread and awaited for at most `teardown_bound` (5 s in production):
    /// an FSEvents drop that never returns is detached and logged (#9315).
    /// Test: `watcher_task_stop_aborts_consumer`,
    /// `stop_for_index_releases_the_indexer_before_it_returns`,
    /// `stop_returns_within_the_bound_when_the_watcher_drop_never_returns`.
    pub async fn stop(mut self) {
        self.join.abort();
        // `JoinHandle` is `Unpin` and cannot be moved out of `self` (this type
        // has a `Drop` impl), so await it through a `&mut` borrow.
        let _ = (&mut self.join).await;
        // #9315: the consumer is gone first (corpus safety, #3049); only then
        // is the OS watch torn down, with a bound — fseventsd may never reply.
        if let Some(watcher) = self.watcher.take() {
            drop_bounded_async(watcher, &self.label, self.teardown_bound).await;
        }
    }

    /// A task holding `guard` in place of a real OS watcher (#9315 test seam).
    #[cfg(test)]
    pub(crate) fn with_guard_for_test(
        guard: WatcherGuard,
        join: JoinHandle<()>,
        label: &str,
        teardown_bound: Duration,
    ) -> Self {
        Self {
            watcher: Some(guard),
            join,
            label: label.to_owned(),
            teardown_bound,
        }
    }
}

impl Drop for WatcherTask {
    /// Abort the consumer task on drop so a dropped handle never leaks a
    /// long-running tokio task, then tear the OS watcher down within the
    /// bound — a no-op after [`WatcherTask::stop`] (#9315).
    fn drop(&mut self) {
        self.join.abort();
        if let Some(watcher) = self.watcher.take() {
            drop_bounded_blocking(watcher, &self.label, self.teardown_bound);
        }
    }
}

/// Start watching `root_path` and forward changes into `indexer`.
///
/// `indexed_files` is shared with anyone else who needs to know which chunks
/// belong to which path (e.g. an explicit `remove_file` HTTP handler).
pub fn spawn_watch_loop(
    root_path: &Path,
    // #3049: the watcher is a WRITER (`index_file` / chunk-id removal), so it
    // needs the id to take this index's teardown-lock read side. Passing the id
    // rather than the whole handle keeps the existing `Arc<RwLock<CodeIndexer>>`
    // seam that the watcher tests construct directly.
    index_id: crate::core::registry::IndexId,
    indexer: Arc<RwLock<CodeIndexer>>,
    indexed_files: IndexedFiles,
    // #6524: the index's bounded ring of recent changes. The watcher is the
    // only producer — it is the one place that sees a change at all.
    file_events: crate::core::file_events::SharedFileEventFeed,
) -> Result<WatcherTask> {
    // #7434: a single-root index is the one-entry case of the multi-root form.
    let watched = WatchedRoot::new(root_path, None);
    let table = vec![watched.clone()];
    spawn_watch_loop_for_root(
        watched,
        table,
        index_id,
        indexer,
        indexed_files,
        file_events,
        None,
    )
}

/// Start watching ONE root of a possibly multi-root index (#7434).
///
/// Why: a single `root_path` gave no way to say "this watch covers slot 2, so
/// its events are `@root2/…` chunks"; the manager calls this once per root.
/// What: the pre-#7434 loop with two changes: (a) event paths are keyed
/// through `watched`'s slot, and (b) a dropped-event rescan reconciles `table`
/// — every root of the index — because its deletion sweep walks the shared
/// `IndexedFiles`, and a pass that knew only this root would evict every other
/// root's files. `registry`, when present, is the live #7379 policy lookup.
/// #14284: a start on an index with stored rows gets one rescan. On macOS a
/// root with a top-level folder gets it from the watcher itself, stored rows or
/// not, and the first reindex may wait for it.
/// Test: `every_index_root_is_watched`,
/// `a_watch_start_applies_an_offline_delete_on_every_backend`,
/// `a_stuck_root_start_does_not_block_the_other_roots`,
/// `rescan_covers_every_root`,
/// `a_failed_root_start_leaves_no_rescan_outstanding`.
pub(crate) fn spawn_watch_loop_for_root(
    watched: WatchedRoot,
    table: Vec<WatchedRoot>,
    index_id: crate::core::registry::IndexId,
    indexer: Arc<RwLock<CodeIndexer>>,
    indexed_files: IndexedFiles,
    file_events: crate::core::file_events::SharedFileEventFeed,
    registry: Option<crate::core::registry::IndexRegistry>,
) -> Result<WatcherTask> {
    let (tx, mut rx) = mpsc::unbounded_channel::<WatchEvent>();
    // #9339: `FileWatcher::start` is bounded per root path (`start_bounded`).
    let root_path = watched.raw().to_path_buf();
    // #14284: a start owes one rescan, which applies what changed while
    // nothing watched. The OS watch asks for it only on some hosts and roots.
    let start_rescan = (!start_sends_rescan(&root_path)).then(|| tx.clone());
    let watcher = FileWatcher::start(root_path.clone(), tx.clone())?;
    // Retained so a failed dropped-event reconcile — and an undecidable live
    // admission — can re-arm on this loop's own channel. The gate is what keeps
    // the two callers to one outstanding timer (#7396), and #14284 the loops of
    // one index to one between them. See `watch_rescan::RescanGate`.
    // #14284: made only once the watch runs, because a dropped gate hands a
    // retry to the index's other loops. Events sent so far wait in `rx`.
    let rescan_gate = crate::service::watch_rescan::RescanGate::for_index(tx, &indexed_files);

    // Canonicalize the root exactly as the reindex walker does (issue #402).
    // `std::fs::canonicalize` resolves symlinks so that the macOS `/var` →
    // `/private/var` alias (and similar) never cause a prefix-mismatch when
    // the notify event path and the stored root differ only by symlink target.
    // Fall back to the raw path when canonicalization fails (mount unmounted,
    // permission error) — matching the reindex fallback in `validate.rs`.
    //
    // We keep the raw root too so the deleted-file fallback in
    // `watcher_relative_path` can strip against both canonical and raw forms
    // (the file is gone, so canonicalize of the event path fails and we must
    // try both root variants to avoid an absolute-path mismatch).
    // #7434: both spellings now live in `watched`.
    let index_label = index_id.to_string();

    let join = tokio::spawn(async move {
        if let Some(tx) = start_rescan {
            // #14284: an index with no stored rows has nothing to reconcile.
            let owed = crate::service::watch_rescan::holds_rows(&indexer).await;
            if owed {
                // The receiver is `rx`, held by this task: this cannot fail.
                let _ = tx.send(WatchEvent::Rescan);
            }
        }
        // Consecutive failed reconciles, driving the retry backoff. Reset to 0
        // by the first pass that actually succeeds.
        let mut rescan_failures: u32 = 0;
        while let Some(event) = rx.recv().await {
            match event {
                // `Flag::Rescan`: the OS dropped an unknown batch of events and
                // nothing will redeliver them, so the changed paths can only be
                // re-derived from disk. Discarding this is a silent data loss.
                WatchEvent::Rescan => {
                    // #7396: this pass discharges whatever armed it, so the next
                    // undecidable admission may arm again. Disarming here rather
                    // than after the pass keeps a defer raised DURING the pass —
                    // which the walk may already have gone past — able to do so.
                    rescan_gate.disarm();
                    // #6524: no single path is implicated, so the feed row says
                    // "the whole tree" rather than naming a file it cannot know.
                    file_events
                        .record(FileEventKind::Rescan, RESCAN_FEED_PATH)
                        .await;
                    // #7396: the registry lookup lives inside the pass. An
                    // absent handle is a FAILED pass, not a reason to discard
                    // the batch — see `watch_rescan::reconcile_registered`.
                    // #7434: `table` is every root — see the doc comment above.
                    let outcome = crate::service::watch_rescan::reconcile_registered(
                        &index_id,
                        &table,
                        &indexer,
                        &indexed_files,
                        registry.as_ref(),
                    )
                    .await;
                    // One decision for every way a pass can fall short. The
                    // partial-read case used to reset the counter and schedule
                    // nothing, which left those files stale with only a `warn`
                    // to show for it. See `watch_rescan::rescan_follow_up`.
                    let follow_up = crate::service::watch_rescan::rescan_follow_up(
                        outcome.as_ref(),
                        rescan_failures,
                    );
                    let retry_attempt = match follow_up {
                        RescanFollowUp::InSync => {
                            rescan_failures = 0;
                            None
                        }
                        RescanFollowUp::Retry { attempt } => {
                            rescan_failures = attempt;
                            rescan_gate.arm_retry(attempt);
                            Some(attempt)
                        }
                    };
                    match &outcome {
                        Ok(stats) if retry_attempt.is_none() => {
                            // #6570: `files_unchanged` is what says whether the
                            // overflow found real work or nothing at all.
                            tracing::info!(
                                index_id = %index_id,
                                files_reindexed = stats.files_reindexed,
                                files_unchanged = stats.files_unchanged,
                                chunks_indexed = stats.chunks_indexed,
                                files_removed = stats.files_removed,
                                "reconciled watched tree after a dropped-event rescan",
                            );
                        }
                        // The pass ran, but some files could not be read or
                        // removed (#9230), so the index does not match the tree.
                        Ok(stats) => {
                            tracing::warn!(
                                index_id = %index_id,
                                attempt = retry_attempt,
                                files_reindexed = stats.files_reindexed,
                                files_unchanged = stats.files_unchanged,
                                chunks_indexed = stats.chunks_indexed,
                                files_removed = stats.files_removed,
                                files_unreadable = stats.files_unreadable,
                                files_failed = stats.files_failed,
                                "watched tree is NOT fully reconciled after a dropped-event \
                                 rescan — some files could not be read or removed; will retry",
                            );
                        }
                        // #14284: not a failure; the retry is armed above.
                        Err(busy @ RescanError::Busy { .. }) => {
                            tracing::info!(attempt = retry_attempt, "rescan deferred: {busy}");
                        }
                        Err(err) => {
                            tracing::error!(
                                index_id = %index_id,
                                attempt = retry_attempt,
                                "index is NOT in sync after a dropped-event rescan and will be retried: {err:#}",
                            );
                        }
                    }
                }
                WatchEvent::Modified(path) => {
                    // #6524: record before applying — the feed reports what the
                    // watcher SAW, so a change whose apply then fails still
                    // shows up rather than vanishing with the error.
                    record_file_event(&file_events, FileEventKind::Modified, &watched, &path).await;
                    if let Some(registry) = &registry {
                        crate::service::index_admission::apply_modified(
                            registry,
                            &index_id,
                            &path,
                            &watched,
                            &indexer,
                            &indexed_files,
                            // #7396: an admission the filesystem could not
                            // answer defers to a rescan rather than deleting
                            // the file's chunks. The gate coalesces a batch of
                            // them into one pass.
                            Some(&rescan_gate),
                        )
                        .await;
                    } else {
                        // #11655: no registry means no handle, so no
                        // per-index caps; the defaults apply.
                        if let Some(err) = handle_modified_in_root(
                            &path,
                            &index_id,
                            &watched,
                            &indexer,
                            &indexed_files,
                            crate::service::size_caps::FileSizeCaps::default(),
                        )
                        .await
                        {
                            crate::service::index_admission::settle_read_failure(
                                &index_id,
                                &path,
                                err,
                                Some(&rescan_gate),
                            );
                        }
                    }
                }
                WatchEvent::Removed(path) => {
                    // #6524: same key `handle_removed` looks the file up by.
                    record_file_event(&file_events, FileEventKind::Removed, &watched, &path).await;
                    // #14284: only a proven deletion removes the file.
                    crate::service::index_admission::apply_removed(
                        &index_id,
                        &path,
                        &watched,
                        &indexer,
                        &indexed_files,
                        &rescan_gate,
                    )
                    .await;
                }
            }
        }
    });

    Ok(WatcherTask {
        watcher: Some(Box::new(watcher)),
        join,
        label: format!("index {index_label} ({})", root_path.display()),
        teardown_bound: WATCHER_TEARDOWN_BOUND,
    })
}

/// The `path` a `Rescan` feed row carries — the whole watched tree (#6524).
pub const RESCAN_FEED_PATH: &str = ".";

/// Push one watcher observation onto the index's feed (#6524).
///
/// Why: the feed's `path` must be the same repo-root-relative key the reindex
/// walker stores and a search result reports, or a consumer cannot line a feed
/// row up against the file it names. Reusing
/// [`watcher_relative_path`] — rather than stripping the root again here — is
/// what guarantees that, including its dual-root fallback for a deleted file.
/// What: computes the relative key and records it. Recomputing the key costs
/// one `strip_prefix` and is not shared with `handle_modified` on purpose:
/// threading it through would change two `pub` handler signatures that
/// integration tests call directly.
/// Test: `service::rpc::streams::tests::file_events_replays_the_ring_then_streams_live`
/// end to end; the key itself is pinned by
/// `removed_event_produces_same_relative_key_as_modified` below.
async fn record_file_event(
    feed: &crate::core::file_events::FileEventFeed,
    kind: FileEventKind,
    // #7434: the watch's root, so an additional root's row carries the same
    // `@root<n>/…` key its chunks do.
    watched: &WatchedRoot,
    event_path: &Path,
) {
    feed.record(kind, watched.corpus_path(event_path)).await;
}

/// Normalize an absolute watcher event path to a repo-root-relative string,
/// matching the path convention used by the reindex pipeline (issue #402).
///
/// Why: `notify` delivers absolute filesystem paths (e.g.
/// `/Volumes/SSD1/proj/src/lib.rs`). The reindex walker stores paths
/// *relative* to the canonical index root (e.g. `src/lib.rs`) via
/// `strip_prefix`. When the watcher stored absolute paths instead, branch
/// boosting (`set.contains("src/lib.rs")`) silently failed and the index
/// became non-portable across worktrees or CI machines.
///
/// For `WatchEvent::Removed` the file is already gone, so
/// `std::fs::canonicalize(event_path)` fails and we fall back to the raw
/// event path. On macOS, `notify` may deliver the path under the raw root
/// (e.g. `/var/folders/…`) while `canonical_root` was resolved to
/// `/private/var/folders/…` (or vice versa). The dual-root fallback
/// (`canonical_root` then `raw_root`) ensures at least one strip succeeds so
/// we always return a relative key rather than an absolute path.
///
/// What: (1) canonicalize `event_path` and strip `canonical_root`. (2) If
/// canonicalization fails (file deleted), attempt `strip_prefix` against
/// both `canonical_root` and `raw_root` on the raw event path. (3) If the
/// file is genuinely outside both roots (symlink target outside the tree,
/// cross-device glitch), fall back to `event_path.to_string_lossy()`.
///
/// Test: unit tests at the bottom of this module cover the normal case,
/// nested subdirs, files outside root, the symlink-root case, deleted-file
/// dual-root fallback, and consistency between Modified and Removed arms.
pub fn watcher_relative_path(canonical_root: &Path, raw_root: &Path, event_path: &Path) -> String {
    // Fast path: file still exists → canonicalize resolves symlinks.
    // On macOS `/var/folders/…` → `/private/var/folders/…`; canonical root
    // was already resolved, so strip_prefix reliably hits.
    if let Ok(canonical_event) = std::fs::canonicalize(event_path) {
        if let Ok(rel) = canonical_event.strip_prefix(canonical_root) {
            return rel.to_string_lossy().into_owned();
        }
        // Canonical event exists but is outside canonical_root (genuinely
        // out-of-root file). Fall through to the string fallback below.
        return canonical_event.to_string_lossy().into_owned();
    }

    // Slow path: canonicalize failed — file was deleted before this call.
    // Try stripping both the canonical root and the raw root against the
    // raw event path so a macOS /var↔/private/var mismatch doesn't leave
    // an absolute key when one form matches and the other does not.
    if let Ok(rel) = event_path.strip_prefix(canonical_root) {
        return rel.to_string_lossy().into_owned();
    }
    if let Ok(rel) = event_path.strip_prefix(raw_root) {
        return rel.to_string_lossy().into_owned();
    }

    // Out-of-root or unknown path — preserve the raw string as-is,
    // matching the reindex `unwrap_or(&path)` convention.
    event_path.to_string_lossy().into_owned()
}

/// Re-chunk the file and merge it into the indexer. Stale chunks from a
/// previous version of the same file are removed first so we don't accumulate
/// dead entries on edit.
///
/// Every chunk this function leaves in the corpus is recorded in
/// `indexed_files`, including on the `index_file` error path — see the comment
/// at that arm (#100). `handle_removed` can only evict what is recorded here,
/// so anything committed but unrecorded is orphaned for the index's lifetime.
///
/// Test: `partial_commit_at_cap_then_delete_leaves_no_orphan_chunks` and
/// `partial_commit_at_cap_then_edit_replaces_the_landed_chunk` in
/// `tests/watcher_chunk_cap_orphans_100.rs`; the #9230 stale-chunk delete by
/// `watcher_edit_delete_stamps_only_when_committed`.
///
/// Public so that integration test can call it directly instead of racing real
/// OS watcher events for a state the debouncer makes hard to hit on purpose;
/// `#[doc(hidden)]` keeps it off the documented API surface.
#[doc(hidden)]
pub async fn handle_modified(
    path: &Path,
    index_id: &crate::core::registry::IndexId,
    canonical_root: &Path,
    raw_root: &Path,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
) {
    // #7434: a bare root pair is the PRIMARY root, which is what this meant.
    let watched = WatchedRoot::from_pair(canonical_root, raw_root);
    handle_modified_in_root(
        path,
        index_id,
        &watched,
        indexer,
        indexed_files,
        crate::service::size_caps::FileSizeCaps::default(),
    )
    .await;
}

/// [`handle_modified`] for one root of a multi-root index (#7434).
///
/// Why: the corpus key is the one thing that differs between a save under
/// the primary root and one under an additional root, and it decides which
/// chunks are replaced.
/// What: the pre-#7434 body keyed by `watched.corpus_path(path)`; for the
/// primary root that is byte-identical to `watcher_relative_path`. #13137:
/// returns the typed read failure when the file could not be read, so the
/// caller settles it with `index_admission::settle_read_failure` (a
/// transient one is deferred to a rescan); `None` otherwise.
/// Test: `modified_file_under_additional_root_updates_its_root_relative_chunks`,
/// `edit_whose_read_times_out_is_deferred_to_rescan_not_dropped`.
#[doc(hidden)]
pub async fn handle_modified_in_root(
    path: &Path,
    index_id: &crate::core::registry::IndexId,
    watched: &WatchedRoot,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
    // #11655: the index's own size caps, so a raised cap is honoured here.
    caps: crate::service::size_caps::FileSizeCaps,
) -> Option<crate::core::extract::ReadFailure> {
    // Skip directories — the watcher fires on parent mtime updates too.
    if path.is_dir() {
        return None;
    }

    // Apply the same exclusions as the recursive walker: a file modified
    // inside an excluded subtree (e.g. `cdk.out/`, `node_modules/`) or a
    // minified/binary/large file must not enter the index incrementally.
    //
    // Issue #118: the v0.8.2 watcher additionally filtered `.md` /
    // CHANGELOG / LICENSE edits via `is_default_doc_excluded` to mirror
    // the reindex-time exclusion. With the reindex default flipped to
    // `include_docs: true`, the watcher must follow so live doc edits
    // don't go stale. The per-mode `is_allowed_for_mode` filter still
    // gates the docs out of `mode=code` results, so this only widens
    // text-mode coverage.
    // #13721: root-relative skip test on FSEvents only; elsewhere main's.
    let rel = watcher_relative_path(watched.canonical(), watched.raw(), path);
    if host_watch_mode().skips_event(path, Path::new(&rel))
        || should_skip_path_with_caps(path, caps)
    {
        tracing::debug!(?path, "skip excluded file");
        return None;
    }
    // #10273: the credential rule is judged root-relative, as the walk does;
    // a hidden segment of the root itself must not count.
    if Path::new(&rel).is_relative() && rel_path_is_credential(Path::new(&rel)) {
        tracing::debug!(?path, "skip credential path");
        return None;
    }

    // Issue #4122: refuse the write outright when this index is
    // write-quarantined because its durable redb corpus failed to open. This
    // is the exact path that caused unrecoverable data loss in production —
    // ordinary saves in the worktree kept feeding a handle whose corpus had
    // never opened, so a fresh PARTIAL corpus was built and persisted over
    // the original. `CodeIndexer::index_file` carries the same guard (it is
    // the choke point for the reconcile and HTTP incremental paths too);
    // checking here as well means a quarantined index does not read and chunk
    // every saved file just to throw the result away, and it keeps the
    // refusal attributable to the watcher in the ERROR record's `op` field.
    // Placed AFTER the exclusion filters so excluded saves — which would
    // never have been indexed anyway — are not reported as refused writes.
    {
        let idx = indexer.read().await;
        if idx.refuse_incremental_write("watcher-modified", &path.display().to_string()) {
            return None;
        }
    }

    // #12159: a new file is indexed only while the index stays inside the
    // walk's `IndexBudget`; an edit to a file it holds always passes.
    if !crate::service::watch_budget::admit(
        index_id,
        std::slice::from_ref(watched),
        indexer,
        path,
        &watched.corpus_path(path),
    )
    .await
    {
        return None;
    }

    // Issue #2923: pdf/docx/xls/xlsx/xlsm route through the office document
    // extractor instead of being treated as UTF-8 text — mirrors
    // `service::reindex::batch`'s dispatch so the watcher and the
    // reindex/ingest path behave identically for these formats.
    let content = match crate::core::extract::read_content_classified(path, caps.office).await {
        Ok(s) => s,
        // #13137: the caller settles it by kind (rescan or warn-and-skip).
        Err(err) => return Some(err),
    };

    // Issue #402 — normalize to repo-root-relative path before indexing.
    // The reindex pipeline strips `root_path` from every walked file so the
    // corpus stores portable relative paths (e.g. `src/lib.rs`).  The
    // watcher previously forwarded the absolute event path (e.g.
    // `/Volumes/SSD1/.../src/lib.rs`), diverging from that convention and
    // silently breaking branch-boost (`set.contains("src/lib.rs")`) as well
    // as making the index non-portable across worktrees and CI machines.
    //
    // Compute the relative key first so the stale-chunk removal and the
    // subsequent record both use the same key (the relative path string).
    // This also ensures a subsequent Removed event — which computes the same
    // relative key — finds the entry even when `notify` delivers a different
    // symlink form for the delete event.
    // #7434: keyed through the watch's own root (`@root<n>/…` off the primary).
    let path_str = watched.corpus_path(path);

    // #3049 round 4: acquired BEFORE the stale-chunk removal below, not just
    // before `index_file`. `remove_chunk_ids_committed` deletes from redb
    // (fail-closed, #9212), so the removal is a durable write of its
    // own; taking the guard after it left that loop racing a delete's
    // `remove_dir_all`. Held to the end of the function, which covers the
    // `index_file` write too.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(index_id).await;

    // Drop any prior chunks for this file before re-indexing.
    if let Some(stale_ids) = indexed_files
        .take(&std::path::PathBuf::from(&path_str))
        .await
    {
        let idx = indexer.read().await;
        // #9230: fail-closed and stamped, so an edit whose new content commits
        // no chunks still moves `reindexed_unix`. A refused delete keeps the
        // ids and their entry, and this edit is retried on the next event.
        // #14269: the hash goes first, or an exit before `index_file` below
        // leaves it over no rows and the next rescan skips the file. Under the
        // path lock, released before `index_file` takes it.
        let path_lock = idx.lock_path_for_write(&path_str).await;
        let removed = match crate::service::reindex::hash::forget_file_hash(
            index_id, &idx, &path_str,
        )
        .await
        {
            Ok(()) => idx.remove_chunk_ids_committed(&stale_ids).await,
            Err(err) => Err(err),
        };
        drop(path_lock);
        match removed {
            Ok(true) => {
                idx.rebuild_symbol_graph_now().await;
                idx.record_incremental_commit(&path_str).await;
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(?err, file = %path_str, "watcher stale-chunk delete failed; kept for retry (#9230)");
                drop(idx);
                indexed_files
                    .record(std::path::PathBuf::from(&path_str), stale_ids)
                    .await;
                return None;
            }
        }
    }
    let (chunks, _entities) = chunk_ast(&path_str, &content);
    let new_ids: Vec<String> = chunks.iter().map(|c| c.id.clone()).collect();

    // The teardown guard taken above is still held here — the watcher writes
    // redb + HNSW in this call, and a DELETE that found no contention would
    // remove the data directory mid-write (#3049).
    let idx = indexer.read().await;
    let outcome = idx.index_file_outcome(&path_str, &content).await;
    // #8922: the indexer refused sops content and removed the file's chunks,
    // so there is nothing to track; recording the parsed ids would track
    // chunks that never landed.
    if matches!(
        outcome,
        Ok(crate::core::indexer::IndexFileOutcome::SopsEncrypted)
    ) {
        return None;
    }
    if let Err(err) = outcome {
        tracing::warn!(?err, ?path, "index_file failed");
        // #100: `index_file` refuses a write the `TRUSTY_MAX_CHUNKS` cap
        // discarded, and raises that refusal AFTER committing the chunks that
        // did fit. Returning without recording anything would leave those
        // committed chunks untracked: a later delete finds no `IndexedFiles`
        // entry, `handle_removed` returns early, and they stay in the corpus,
        // BM25 and HNSW forever, with a later edit's stale-removal pass
        // skipped the same way.
        //
        // Recorded from the corpus rather than from `new_ids` above, which is
        // what the file PARSED into, not what landed. When the two disagree
        // the corpus is the set a removal has to act on, so reading it here
        // cannot leave a real chunk untracked. Error paths that commit nothing
        // (the quarantine refusal, an embed failure) return an empty set and
        // record nothing, which is also correct — the stale-removal pass above
        // already took this file's prior entry.
        // #10209: an unreadable corpus falls back to the parsed ids, a
        // superset of what landed; removing an id that never landed is harmless.
        let landed = idx.file_chunk_ids(&path_str).await.unwrap_or_else(|e| {
            tracing::warn!(
                ?path,
                "landed-chunk read failed; tracking parsed ids: {e:#}"
            );
            new_ids
        });
        drop(idx);
        if !landed.is_empty() {
            indexed_files
                .record(std::path::PathBuf::from(&path_str), landed)
                .await;
        }
        return None;
    }
    drop(idx);

    // Key by the relative path string so Removed events (which compute the
    // same relative key) find the entry even when `notify` delivers a
    // different symlink form for the delete event.
    indexed_files
        .record(std::path::PathBuf::from(&path_str), new_ids)
        .await;
    None
}

/// Drop everything the index holds for the deleted file `path`.
///
/// Why: `WatchEvent::Removed` fires after a file is deleted. We must look up
/// the chunk IDs that were recorded when the file was indexed and evict them
/// from the HNSW + BM25 corpus so deleted files do not silently linger.
///
/// What: normalizes the event path to the same repo-root-relative key used by
/// `handle_modified` when it recorded the chunks, removes the file's chunks,
/// hash and entities, rebuilds the symbol graph once, and stamps the corpus
/// when the delete left redb (#9230). #14284: a file the tracker does not hold
/// is removed only when it is proven deleted and the index stores chunks for
/// it. A failed redb delete keeps the ids and re-records the entry, so a
/// later event or rescan retries it. Uses `watcher_relative_path` with both
/// the canonical and raw roots so that even when `notify` delivers the path
/// in a different symlink form (e.g. `/var/…` vs `/private/var/…` on macOS)
/// the lookup still hits the entry stored by `handle_modified`.
///
/// Test: `removed_event_produces_same_relative_key_as_modified` and
/// `removed_deleted_file_dual_root_fallback` unit tests below;
/// `partial_commit_at_cap_then_delete_leaves_no_orphan_chunks` in
/// `tests/watcher_chunk_cap_orphans_100.rs` covers the case where the entry it
/// looks up was written by `handle_modified`'s error arm; the #9230 stamp by
/// `watcher_delete_stamps_only_when_committed`; the #14269 hash removal by
/// `a_watcher_delete_of_a_skipped_file_takes_its_chunks_and_its_hash`; #14284
/// by `a_live_delete_of_an_untracked_file_removes_it`.
///
/// Public for that integration test on the same terms as `handle_modified`.
#[doc(hidden)]
pub async fn handle_removed(
    path: &Path,
    index_id: &crate::core::registry::IndexId,
    canonical_root: &Path,
    raw_root: &Path,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
) {
    // #7434: see `handle_modified`'s wrapper.
    let watched = WatchedRoot::from_pair(canonical_root, raw_root);
    // A failure is logged there, and only a watch loop can arm a retry.
    let _ = handle_removed_in_root(path, index_id, &watched, indexer, indexed_files).await;
}

/// [`handle_removed`] for one root of a multi-root index (#7434).
///
/// Why: the delete must find the file under the SAME key
/// [`handle_modified_in_root`] recorded, or it misses (a phantom file keeps
/// answering) or hits a same-named primary-root file.
/// What: the pre-#7434 body keyed by `watched.corpus_path(path)`; the #9230
/// fail-closed delete and its stamp apply unchanged to every root's key.
/// #14284: `Some` is a store read or a delete that failed. Nothing was removed,
/// and the caller arms the rescan that tries again.
/// Test: `a_failed_delete_under_an_additional_root_withholds_its_stamp`,
/// `a_live_delete_whose_purge_fails_is_retried_by_a_rescan`,
/// `a_live_delete_whose_store_read_fails_is_retried_by_a_rescan`,
/// `a_live_delete_of_an_unknown_file_does_not_stop_a_reindex`.
#[doc(hidden)]
pub async fn handle_removed_in_root(
    path: &Path,
    index_id: &crate::core::registry::IndexId,
    watched: &WatchedRoot,
    indexer: &Arc<RwLock<CodeIndexer>>,
    indexed_files: &IndexedFiles,
) -> Option<anyhow::Error> {
    // Compute the same relative key that handle_modified stored so the
    // lookup succeeds even when notify delivers a different symlink form
    // for the delete event (e.g. /var vs /private/var on macOS).
    let rel_key = watched.corpus_path(path);
    let key = std::path::PathBuf::from(&rel_key);
    let tracked = indexed_files.take(&key).await;
    // #14284: the tracker is empty after a restart, so the stored rows answer
    // for a file it does not hold.
    if tracked.is_none()
        && crate::service::deletion_proof::for_event(watched, path)
            != crate::service::deletion_proof::Presence::Deleted
    {
        return None;
    }
    // #3049: the removal mutates the corpus — same guard as `handle_modified`.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(index_id).await;
    let idx = indexer.read().await;
    // #14269: under the path lock, so a write of the same file never stores its
    // hash over rows this delete then takes.
    let path_lock = idx.lock_path_for_write(&rel_key).await;
    if tracked.is_none() {
        // #14284: most deletes are of files the index never held. Read under
        // the lock, so another writer of the file is seen; nothing is written,
        // so it must not count as a live write and stop a running reindex.
        match idx.chunk_ids_by_file([rel_key.clone()].into()).await {
            Ok(held) if held.values().all(Vec::is_empty) => {
                path_lock.release_unwritten();
                return None;
            }
            Ok(_) => {}
            Err(err) => {
                path_lock.release_unwritten();
                tracing::warn!(?err, file = %rel_key, "watcher delete: stored chunks unreadable (#14284)");
                return Some(err);
            }
        }
    }
    // #9230: fail-closed, so a delete whose rows left redb stamps the corpus;
    // a refused one keeps the ids in memory and re-tracks them for a retry.
    // #14284: chunk, hash and entity rows leave redb in one transaction.
    let purged = idx.purge_file_committed(index_id, &rel_key).await;
    drop(path_lock);
    match purged {
        Ok((removed, committed)) => {
            if removed > 0 {
                idx.rebuild_symbol_graph_now().await;
            }
            if committed {
                idx.record_incremental_commit(&rel_key).await;
            }
            None
        }
        Err(err) => {
            tracing::warn!(?err, file = %rel_key, "watcher delete failed; kept for retry (#9230)");
            drop(idx);
            indexed_files.record(key, tracked.unwrap_or_default()).await;
            Some(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::watch_test_support::{
        await_watch_condition, await_watch_condition_within, start_until_ready,
    };
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::sync::RwLock;

    // ── Pure unit tests for `watcher_relative_path` ──────────────────────────

    /// Why: the primary fix for issue #402 — a file directly inside the root
    /// must be stored as a bare relative name, not the absolute path.
    /// Test: this test.
    #[test]
    fn watcher_relative_path_strips_root_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize root");
        let file = root.join("lib.rs");
        std::fs::write(&file, "").expect("create file");
        let rel = watcher_relative_path(&root, &root, &file);
        assert_eq!(rel, "lib.rs", "expected bare filename, got {rel:?}");
        assert!(!rel.starts_with('/'), "must not start with '/'");
    }

    /// Why: files nested under subdirectories must produce multi-component
    /// relative paths (e.g. `src/auth/mod.rs`), not just the basename.
    /// Test: this test.
    #[test]
    fn watcher_relative_path_preserves_subdirectory_structure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize root");
        let subdir = root.join("src").join("auth");
        std::fs::create_dir_all(&subdir).expect("create subdir");
        let file = subdir.join("mod.rs");
        std::fs::write(&file, "").expect("create file");
        let rel = watcher_relative_path(&root, &root, &file);
        assert_eq!(
            rel,
            PathBuf::from("src")
                .join("auth")
                .join("mod.rs")
                .display()
                .to_string(),
            "expected src/auth/mod.rs"
        );
        assert!(!rel.starts_with('/'), "must not start with '/'");
    }

    /// Why: a notify event for a file outside the index root (symlink target
    /// outside tree, cross-device glitch) must fall back to the raw/canonical
    /// path rather than panicking or returning an empty string.
    /// Test: this test.
    #[test]
    fn watcher_relative_path_falls_back_for_file_outside_root() {
        let root_dir = tempfile::tempdir().expect("tempdir root");
        let other_dir = tempfile::tempdir().expect("tempdir other");
        let root = std::fs::canonicalize(root_dir.path()).expect("canonicalize root");
        let outside = other_dir.path().join("x.rs");
        std::fs::write(&outside, "").expect("create outside file");
        let result = watcher_relative_path(&root, &root, &outside);
        assert!(
            !result.starts_with(root.to_str().unwrap_or("")),
            "result must not start with root: {result:?}"
        );
        assert!(!result.is_empty(), "result must not be empty");
    }

    /// Why: on macOS `/var` is a symlink to `/private/var`; canonicalization
    /// must resolve both forms so strip_prefix succeeds.
    /// Test: this test.
    #[cfg(unix)]
    #[test]
    fn watcher_relative_path_resolves_symlinked_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("create real");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let file = real.join("foo.rs");
        std::fs::write(&file, "").expect("create file");
        let canonical_root = std::fs::canonicalize(&link).expect("canonicalize link");
        let rel = watcher_relative_path(&canonical_root, &link, &file);
        assert_eq!(rel, "foo.rs", "expected bare filename, got {rel:?}");
        assert!(!rel.starts_with('/'), "must not start with '/'");
    }

    /// Why: a Removed-style event with an absolute in-root path must normalize
    /// to the relative key, matching what Modified stored. This is the primary
    /// guard against deleted files silently lingering in the index (issue #804).
    /// Test: this test.
    #[test]
    fn removed_event_produces_same_relative_key_as_modified() {
        let dir = tempfile::tempdir().expect("tempdir");
        let raw_root = dir.path().to_path_buf();
        let canonical_root = std::fs::canonicalize(&raw_root).expect("canonicalize");
        // Simulate file existing (Modified arm) then deleted (Removed arm).
        let abs_path = canonical_root.join("src").join("lib.rs");
        std::fs::create_dir_all(abs_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&abs_path, "").expect("write");
        let modified_key = watcher_relative_path(&canonical_root, &raw_root, &abs_path);
        // Now delete the file and compute the Removed-arm key.
        std::fs::remove_file(&abs_path).expect("remove");
        let removed_key = watcher_relative_path(&canonical_root, &raw_root, &abs_path);
        assert_eq!(
            modified_key, removed_key,
            "Removed arm key {removed_key:?} must equal Modified arm key {modified_key:?}"
        );
        assert!(
            !removed_key.starts_with('/'),
            "must be relative: {removed_key:?}"
        );
    }

    /// Why: when the deleted file's path uses the raw root form (e.g. `/var/…`)
    /// while `canonical_root` is `/private/var/…`, the dual-root strip must
    /// still yield a relative key rather than an absolute path.
    /// Test: this test exercises the raw-root fallback branch deterministically
    /// by constructing a scenario where the event path is under `raw_root` but
    /// `canonical_root` is a different resolved path (symlink target).
    #[cfg(unix)]
    #[test]
    fn removed_deleted_file_dual_root_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("proj");
        std::fs::create_dir(&real).expect("create proj");
        let link = dir.path().join("proj-link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        // canonical_root resolves through the symlink; raw_root is the link.
        let canonical_root = std::fs::canonicalize(&link).expect("canonicalize");
        let raw_root = link.clone();
        // Event path is under the raw root (link form), file is now deleted.
        let event_path = raw_root.join("src").join("main.rs");
        // Do NOT create event_path — it must not exist, simulating a deletion.
        // canonicalize(event_path) will fail; fallback must try raw_root.
        let result = watcher_relative_path(&canonical_root, &raw_root, &event_path);
        assert_eq!(
            result,
            PathBuf::from("src").join("main.rs").display().to_string(),
            "dual-root fallback must yield relative key, got {result:?}"
        );
        assert!(!result.starts_with('/'), "must be relative: {result:?}");
    }

    /// End-to-end: writing a `.rs` file inside a watched directory causes the
    /// indexer's chunk count to grow.
    ///
    /// #4731: the save is re-applied until the indexer reacts, so a dropped
    /// FSEvents batch no longer strands a fixed 2 s deadline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn modified_file_triggers_indexing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("test", dir.path())));
        let tracker = IndexedFiles::new();

        let _task = start_until_ready("watch loop", || {
            // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
            spawn_watch_loop(
                dir.path(),
                crate::core::registry::IndexId::new("watch-loop-test"),
                Arc::clone(&indexer),
                tracker.clone(),
                Arc::new(crate::core::file_events::FileEventFeed::new()),
            )
        });

        let file = dir.path().join("lib.rs");
        let indexed = {
            let indexer = Arc::clone(&indexer);
            await_watch_condition(
                |generation| {
                    std::fs::write(
                        &file,
                        format!("fn alpha() {{}}\nfn beta{generation}() {{}}\n"),
                    )
                    .expect("write file");
                },
                move || {
                    let indexer = Arc::clone(&indexer);
                    async move { indexer.read().await.chunk_count() > 0 }
                },
            )
            .await
        };

        assert!(indexed, "chunk_count never grew above 0");
        assert!(
            tracker.len().await >= 1,
            "expected at least one tracked file"
        );
    }

    /// Issue #129: a file created inside `cdk.out/` must NOT be indexed by the
    /// watcher — the build-artefact subtree exclusion applies incrementally.
    ///
    /// #4731: both files are re-saved until the positive control indexes, then
    /// the excluded file keeps being re-saved through a bounded window. The
    /// exclusion therefore gets MORE chances to wrongly fire than the single
    /// write plus 300 ms sleep it replaces, not fewer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cdk_out_file_is_not_indexed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("test", dir.path())));
        let tracker = IndexedFiles::new();

        let _task = start_until_ready("watch loop", || {
            // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
            spawn_watch_loop(
                dir.path(),
                crate::core::registry::IndexId::new("watch-loop-test"),
                Arc::clone(&indexer),
                tracker.clone(),
                Arc::new(crate::core::file_events::FileEventFeed::new()),
            )
        });

        let cdk_dir = dir.path().join("cdk.out/asset.abc/python");
        std::fs::create_dir_all(&cdk_dir).expect("mkdir");
        let vendored = cdk_dir.join("vendored.py");
        let handler = dir.path().join("handler.py");

        let save_vendored = |generation: u32| {
            std::fs::write(&vendored, format!("import boto3\nV = {generation}\n"))
                .expect("write vendored");
        };

        let indexed = {
            let indexer = Arc::clone(&indexer);
            await_watch_condition(
                |generation| {
                    save_vendored(generation);
                    std::fs::write(&handler, format!("def handler{generation}(): pass\n"))
                        .expect("write handler");
                },
                move || {
                    let indexer = Arc::clone(&indexer);
                    async move { indexer.read().await.chunk_count() > 0 }
                },
            )
            .await
        };
        assert!(indexed, "real source was never indexed");

        // Negative control: keep feeding the excluded path and assert it never
        // becomes tracked. `false` here is the passing outcome.
        let leaked = {
            let tracker = tracker.clone();
            await_watch_condition_within(Duration::from_secs(1), save_vendored, move || {
                let tracker = tracker.clone();
                async move { tracker.len().await > 1 }
            })
            .await
        };
        assert!(!leaked, "the cdk.out file must never be tracked");

        // Only handler.py should be tracked; vendored.py must be excluded.
        let tracked = tracker.len().await;
        assert_eq!(
            tracked, 1,
            "exactly one file (handler.py) should be tracked, got {tracked}"
        );
    }

    /// Issue #1621: `WatcherTask::stop` must abort the consumer task so a stop
    /// (graceful shutdown / DELETE index) leaves no file events being processed.
    /// After stop, writing a file must NOT change the indexer's chunk count.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_task_stop_aborts_consumer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("test", dir.path())));
        let tracker = IndexedFiles::new();

        let task = start_until_ready("watch loop", || {
            // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
            spawn_watch_loop(
                dir.path(),
                crate::core::registry::IndexId::new("watch-loop-test"),
                Arc::clone(&indexer),
                tracker.clone(),
                Arc::new(crate::core::file_events::FileEventFeed::new()),
            )
        });

        // Stop immediately. #3049: `stop` now AWAITS the consumer's termination,
        // so there is no in-flight teardown left to sleep for — the settle sleep
        // this replaces was the only thing standing between the abort and the
        // write below.
        task.stop().await;

        tokio::fs::write(dir.path().join("after_stop.rs"), "fn z() {}\n")
            .await
            .expect("write file");

        // Give the (now-stopped) loop a generous window to (not) react.
        tokio::time::sleep(Duration::from_millis(700)).await;

        assert_eq!(
            indexer.read().await.chunk_count(),
            0,
            "no chunks should be indexed after the watcher was stopped"
        );
        assert!(
            tracker.is_empty().await,
            "no files should be tracked after the watcher was stopped"
        );
    }

    /// Issue #2923: writing a `.docx` inside a watched directory must be
    /// indexed via the office-document extractor — the watcher path must not
    /// diverge from the reindex/ingest path (`service::reindex::batch`) that
    /// already routes these extensions through `core::extract`.
    ///
    /// #4731: the docx is re-written per generation rather than once behind a
    /// fixed sleep.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn modified_docx_file_triggers_indexing_via_extractor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("test", dir.path())));
        let tracker = IndexedFiles::new();

        let _task = start_until_ready("watch loop", || {
            // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
            spawn_watch_loop(
                dir.path(),
                crate::core::registry::IndexId::new("watch-loop-test"),
                Arc::clone(&indexer),
                tracker.clone(),
                Arc::new(crate::core::file_events::FileEventFeed::new()),
            )
        });

        let file = dir.path().join("memo.docx");
        let indexed = {
            let indexer = Arc::clone(&indexer);
            await_watch_condition(
                |generation| {
                    std::fs::write(&file, minimal_docx(generation)).expect("write docx");
                },
                move || {
                    let indexer = Arc::clone(&indexer);
                    async move { indexer.read().await.chunk_count() > 0 }
                },
            )
            .await
        };

        assert!(indexed, "docx was never indexed via the watcher path");
        assert!(
            tracker.len().await >= 1,
            "expected the docx to be tracked after indexing"
        );
    }

    /// Minimal valid docx: a zip containing just `word/document.xml` with one
    /// paragraph — enough for `core::extract::docx::extract` to recover text.
    /// `generation` varies the body so successive saves are never identical
    /// (see `core::extract::docx` for the full fixture pattern; kept minimal
    /// here since only the watcher dispatch is under test, not extraction
    /// correctness).
    fn minimal_docx(generation: u32) -> Vec<u8> {
        use std::io::Write as _;

        let document_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Watched document paragraph {generation}.</w:t></w:r></w:p></w:body></w:document>"#
        );
        let mut docx_bytes = Vec::new();
        {
            let cursor = std::io::Cursor::new(&mut docx_bytes);
            let mut zip = zip::ZipWriter::new(cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts)
                .expect("start docx entry");
            zip.write_all(document_xml.as_bytes())
                .expect("write docx entry");
            zip.finish().expect("finish docx zip");
        }
        docx_bytes
    }

    /// #10273: a saved credential file is never indexed by the watcher, even
    /// under a root whose own path has a hidden segment (the macOS `.tmpXXXX`
    /// tempdir); a hidden CI file and a `secrets/` source dir still are.
    /// Fails against b8103ecdc2, which indexed both credential files.
    #[tokio::test]
    async fn watcher_never_indexes_credential_saves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonicalize root");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("w10273", &root)));
        let tracker = IndexedFiles::new();
        let id = crate::core::registry::IndexId::new("w10273");
        for (rel, indexed) in [
            (".aws/credentials.toml", false),
            (".streamlit/secrets.toml", false),
            (".github/workflows/ci.yml", true),
            ("secrets/prod.yml", true),
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "key: value\n").unwrap();
            handle_modified(&path, &id, &root, &root, &indexer, &tracker).await;
            let ids = indexer.read().await.chunk_ids_for_file(rel).await;
            assert_eq!(!ids.is_empty(), indexed, "{rel}");
        }
    }
}
