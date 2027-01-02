//! Refuse a zero-file walk that would empty a populated index (#13768).
//!
//! Why: a forced run stages an empty corpus and promotes it over the live one,
//! so a walk that found nothing erased the index. An incremental run over an
//! absent or unreadable primary root, or over unreadable directories below it,
//! pruned every file, because each stored path then looks deleted.
//! What: [`check_zero_walk`] answers the refusal reason, and the runner fails
//! the run through its budget-refusal arm, before any store is touched. The old
//! index stays searchable. To empty an index on purpose, delete it with
//! `trusty-search index remove` and register it again.
//! #13873: [`Walked::judge`] says whether a stored file may be dropped; the
//! prune asks it per file, and [`check_forced_walk`] refuses a forced run that
//! would lose one.
//! Test: `zero_walk_13768_tests`, `unread_walk_13873_tests`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::walk_bound::{walk_deadline_from, zero_files_reason, WALK_DEADLINE_ENV};
use crate::core::bounded_io::run_bounded;
use crate::core::cloud_file::is_dataless;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::IndexHandle;
use crate::service::deletion_proof::{for_key, Presence};
use crate::service::index_admission::{admits, configured_file, Admission, RootsWalk};
use crate::service::walker::WalkResult;
use crate::service::watch_roots::WatchedRoot;

/// #13873: what an operator can do about a stored file a reindex keeps.
pub(super) const WAY_OUT: &str = "Make the location readable, or exclude it with \
     `exclude_globs`; delete a dead link; if a root is gone for good or empty on purpose, remove \
     the index and register it again";

/// #13873: `paths` for a report, the first five and a count of the rest.
pub(super) fn locations(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(5)
        .map(|p| p.display().to_string())
        .collect();
    match paths.len().saturating_sub(shown.len()) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// What a reindex may do with one stored file (#13873).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stored {
    /// Proven deleted, left out by the settings, or absent under no root.
    Removable,
    /// The walk delivered this file, or the same file under another name.
    Delivered(PathBuf),
    /// On disk, but its content is only in the cloud.
    CloudOnly,
    /// It may exist, and the walk missed it or the settings check could not
    /// answer. Holds the path and the reason.
    Unseen(String),
}

/// The index's roots, and the files one walk delivered (#13873).
pub(super) struct Walked(Vec<WatchedRoot>, HashSet<PathBuf>);

impl Walked {
    pub(super) fn new(handle: &IndexHandle, root: &Path, files: &[PathBuf]) -> Self {
        let roots = WatchedRoot::table(root, &handle.additional_roots);
        Self(roots, files.iter().cloned().collect())
    }

    /// Judge the file stored as `key`.
    ///
    /// Why: "the stat failed" is not a deletion (ADR-0045), and neither is a
    /// file on disk that the walk missed.
    /// What: see [`Stored`]. It never opens a cloud-only or a special file: that
    /// starts a download or blocks. A file the walk missed is unseen even when its
    /// root or folder is back; so is a link that does not resolve, and a file whose
    /// admission cannot be checked, as in a folder that cannot be listed. `admits`
    /// also answers `Excluded` for a path that is gone, so the file must still be
    /// there after it (#14284).
    /// Test: `an_incremental_reindex_with_an_unreadable_subdirectory_keeps_its_files`,
    /// `a_prune_counts_an_admitted_file_the_walk_missed`,
    /// `a_folder_that_cannot_be_listed_withholds_the_stamps`,
    /// `an_incremental_reindex_keeps_an_evicted_cloud_file_and_stamps`,
    /// `a_second_name_of_a_walked_file_blocks_nothing`,
    /// `an_incremental_reindex_never_opens_an_unwalked_file`.
    pub(super) fn judge(&self, handle: &IndexHandle, key: &str) -> Stored {
        let Self(roots, files) = self;
        let (path, found) = for_key(roots, Path::new(key));
        let unseen = |why: &str| Stored::Unseen(format!("{}: {why}", path.display()));
        let verdict = match found {
            Presence::Deleted => Stored::Removable,
            Presence::Unproven(why) => unseen(&why),
            Presence::OnDisk | Presence::Outside => match (path.metadata(), path.canonicalize()) {
                (Err(e), _) if found == Presence::Outside && e.kind() == ErrorKind::NotFound => {
                    Stored::Removable
                }
                (Err(e), _) => unseen(&e.to_string()),
                (Ok(meta), _) if is_dataless(&meta) => Stored::CloudOnly,
                (Ok(meta), _) if !meta.is_file() => Stored::Removable,
                (_, Ok(real)) if files.contains(&path) || files.contains(&real) => {
                    return Stored::Delivered(real);
                }
                _ => match admits(handle, &path) {
                    // #13873: returned here, because the settings check below
                    // cannot be trusted when `admits` could not answer.
                    Admission::Undetermined => {
                        return unseen("whether the index admits it could not be checked");
                    }
                    Admission::Excluded if for_key(roots, Path::new(key)).1 == found => {
                        Stored::Removable
                    }
                    _ => unseen("the walk did not deliver it"),
                },
            },
        };
        // The settings can exclude a file that cannot be read.
        match verdict {
            Stored::CloudOnly | Stored::Unseen(_) if !configured_file(handle, &path) => {
                Stored::Removable
            }
            verdict => verdict,
        }
    }

    /// The stored files a forced run leaves out because they are only in the
    /// cloud, or `Err(why)` for the first other one it would lose.
    ///
    /// What: opens a delivered file, which is regular and local, to see that
    /// it can be read.
    /// Test: `a_forced_reindex_with_an_unreadable_stored_file_keeps_every_store`,
    /// `a_forced_reindex_with_an_evicted_and_an_unreadable_file_is_refused`.
    fn left_out(&self, handle: &IndexHandle, keys: Vec<String>) -> Result<Vec<String>, String> {
        let mut cloud = Vec::new();
        for key in keys {
            match self.judge(handle, &key) {
                Stored::Removable => {}
                Stored::Delivered(path) => {
                    std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                }
                // #13873: the one exception. Refusing would switch vector search
                // off after every model change until every placeholder is
                // downloaded (Architect ruling); the caller names the files.
                Stored::CloudOnly => cloud.push(key),
                Stored::Unseen(why) => return Err(why),
            }
        }
        cloud.sort();
        Ok(cloud)
    }
}

/// `Err(reason)` while the corpus is taken out of the index (#14545).
///
/// Why: an unload takes the corpus out and can put it back. A run that read the
/// gap as "nothing stored" then staged an empty corpus over the live one.
/// What: the retryable read error, with the text of a refused run. An index
/// that never had a corpus passes. Call it under the guard that reads the
/// corpus.
/// Test: `a_forced_reindex_during_a_rolled_back_unload_keeps_the_stored_chunks`,
/// `an_index_that_never_had_a_corpus_passes_both_checks`.
fn refuse_while_detached(indexer: &CodeIndexer) -> Result<(), String> {
    indexer.refuse_read_if_detached().map_err(|e| {
        format!("{e:#}; nothing was replaced, the index keeps its stored chunks. Reindex again")
    })
}

/// `Err(reason)` when a forced run would lose stored files it could not see.
///
/// Why (#13873): a forced run stages an empty corpus, so every stored file it
/// cannot read is gone after the promotion.
/// What: refuses when [`Walked::left_out`] names a file; a folder with nothing
/// in the index does not count. Cloud-only files do not refuse the run: each
/// one is named in the log and in `last_walk_error`. When the stored files
/// cannot be listed, a walk that missed a location is refused and a whole one
/// passes, since a forced run is the repair of a broken corpus. A check that
/// does not finish is refused, and so is a corpus that is taken out (#14545).
/// The caller handles a zero-file walk.
/// Open limit: a volume lost during a forced reindex, after this check, can
/// replace the index with a partial one; a new reindex restores it.
/// Test: `a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store`,
/// `a_forced_reindex_beside_a_never_indexed_unreadable_folder_completes`,
/// `a_forced_reindex_names_the_evicted_cloud_file_it_leaves_out`,
/// `a_forced_check_refuses_files_missed_while_the_primary_root_was_absent`,
/// `a_forced_reindex_over_an_unlisted_corpus_is_refused_beside_an_unreadable_folder`,
/// `a_forced_check_refuses_a_corpus_that_is_taken_out`.
pub(super) async fn check_forced_walk(
    handle: &Arc<IndexHandle>,
    walk: &WalkResult,
) -> Result<(), String> {
    let id = &handle.id.0;
    let diag = handle.walk_diagnostics.read().await.clone();
    let roots_read =
        diag.missing_index_roots.is_empty() && primary_root_error(handle).await.is_none();
    let (corpus, open_failed) = {
        let indexer = handle.indexer.read().await;
        // #14545: here, because an error of the scan below can be accepted.
        refuse_while_detached(&indexer)?;
        (indexer.corpus_store(), indexer.corpus_open_failed)
    };
    let (held, files) = (Arc::clone(handle), walk.files.clone());
    let scan = move || -> anyhow::Result<Result<Vec<String>, String>> {
        let Some(corpus) = corpus else {
            anyhow::ensure!(!open_failed, "the corpus did not open");
            return Ok(Ok(Vec::new()));
        };
        // #13873: resolving the roots can block, so it runs under the deadline.
        let root = super::validate::canonical_walk_root(&held.root_path);
        let walked = Walked::new(&held, &root, &files);
        Ok(walked.left_out(&held, corpus.list_indexed_files()?))
    };
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let cause = match run_bounded(scan, limit).await {
        Ok(Ok(Ok(cloud))) if cloud.is_empty() => return Ok(()),
        Ok(Ok(Ok(cloud))) => {
            let (count, names) = (cloud.len(), cloud.join(", "));
            let report = format!(
                "a forced reindex, if it completes, leaves out {count} stored file(s) whose \
                 content is only in the cloud: {names}. Download them, then reindex (#13873)"
            );
            tracing::warn!("reindex[{id}]: {report}");
            handle.walk_diagnostics.write().await.last_walk_error = Some(report);
            return Ok(());
        }
        Ok(Ok(Err(why))) => format!("stored files cannot be read, such as {why}"),
        Ok(Err(e)) if roots_read && walk.unreadable == 0 => {
            tracing::warn!("reindex[{id}]: forced over a corpus that cannot be listed: {e:#}");
            return Ok(());
        }
        Ok(Err(e)) => format!("the walk missed a location and stored files are unknown ({e:#})"),
        Err(_) => "the check of the stored files did not finish".to_owned(),
    };
    Err(format!(
        "{cause}; nothing was replaced, the index keeps its stored chunks. {WAY_OUT}. If this \
         refused the rebuild for a new embedding model, vector search returns when the index is \
         loaded again (#13873)"
    ))
}

/// `Err(reason)` when a walk that found zero files must not replace the index.
///
/// What: refuses a populated index (see [`may_hold_chunks`]) when the run is
/// forced, when the primary root cannot be listed, or when the walk met entries
/// it could not read. An incremental run over a fully readable tree passes: its
/// files were deleted or excluded, and the prune removes them as before. The
/// caller checks that `walk` found zero files.
/// Test: `a_forced_reindex_over_zero_files_keeps_every_store`,
/// `an_incremental_reindex_over_an_absent_root_prunes_nothing`,
/// `an_incremental_reindex_over_an_unreadable_subdirectory_prunes_nothing`,
/// `an_incremental_reindex_still_prunes_when_every_file_was_deleted`; the prune
/// keeps the files of an empty root (#13873),
/// `an_incremental_reindex_over_an_empty_root_keeps_its_files`; the named
/// locations by `a_zero_file_refusal_names_the_unread_folder`.
pub(super) async fn check_zero_walk(
    handle: &IndexHandle,
    force: bool,
    walk: &RootsWalk,
) -> Result<(), String> {
    let root_error = primary_root_error(handle).await;
    let unread = root_error.is_some() || walk.unreadable > 0;
    if !(force || unread) || !may_hold_chunks(handle).await? {
        return Ok(());
    }
    let cause = match root_error {
        Some(e) => format!(
            "the index root {} cannot be read ({e})",
            handle.root_path.display()
        ),
        // #13873: name each location, and the setting that skips one.
        None if unread => format!(
            "the walk found zero files under {} and could not read {} (exclude a folder with \
             `exclude_globs` to skip it)",
            handle.root_path.display(),
            locations(&walk.unread_paths)
        ),
        None => zero_files_reason(&handle.root_path, 0, walk.cloud_only.len(), false)
            .unwrap_or_default(),
    };
    Err(format!(
        "{cause}; nothing was replaced, the index keeps its stored chunks (#13768). To empty \
         it on purpose, run `trusty-search index remove` and register it again"
    ))
}

/// Why the primary root cannot be listed, or `None` when it can.
///
/// What: reads every entry on the blocking pool under the walk deadline, since
/// a failing mount can open the directory and then fail the read. A stalled or
/// failed probe counts as unreadable.
async fn primary_root_error(handle: &IndexHandle) -> Option<String> {
    let root = handle.root_path.clone();
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let probe = move || std::fs::read_dir(root)?.try_for_each(|entry| entry.map(drop));
    match run_bounded(probe, limit).await {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => Some("the directory listing did not finish".to_owned()),
    }
}

/// Whether the index holds chunks, or may hold some that cannot be counted.
///
/// What: the warm map or the durable corpus has a chunk. A corpus that failed
/// to open or to answer counts as populated: unknown is not empty. `Err` while
/// the corpus is taken out (#14545).
/// Test: `a_forced_reindex_over_zero_files_is_refused_when_the_count_is_unknown`,
/// `a_forced_reindex_over_zero_files_completes_on_an_empty_index`,
/// `a_zero_file_check_refuses_a_corpus_that_is_taken_out`.
async fn may_hold_chunks(handle: &IndexHandle) -> Result<bool, String> {
    let corpus = {
        let indexer = handle.indexer.read().await;
        refuse_while_detached(&indexer)?;
        if indexer.corpus_open_failed || indexer.in_memory_chunk_count().await > 0 {
            return Ok(true);
        }
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        return Ok(false);
    };
    let count = tokio::task::spawn_blocking(move || corpus.chunk_count()).await;
    Ok(!matches!(count, Ok(Ok(0))))
}
