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
//! #13873: [`unseen`] says whether a stored file the walk did not find may be
//! dropped; the prune asks it per file, and [`check_forced_walk`] refuses a
//! forced run that would lose one.
//! Test: `zero_walk_13768_tests`, `unread_walk_13873_tests`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::walk_bound::{walk_deadline_from, zero_files_reason, WALK_DEADLINE_ENV};
use crate::core::bounded_io::run_bounded;
use crate::core::registry::IndexHandle;
use crate::service::deletion_proof::{for_key, Presence};
use crate::service::walker::WalkResult;
use crate::service::watch_roots::WatchedRoot;

/// #13873: what an operator can do about a file [`unseen`] keeps.
pub(super) const WAY_OUT: &str = "Make the location readable, or exclude it with \
     `exclude_globs`; if an empty index root is intended, remove the index and register it again";

/// The absolute path of stored `key`, and why its file may exist unseen.
///
/// Why (#13873): "the stat failed" is not a deletion (ADR-0045).
/// What: the reason is `None` when the file can be opened, is proven deleted
/// ([`for_key`]), is absent and under no root of the index, or is left out by
/// the index's own file filters. A file under a root in `missing`, absent at
/// walk time, is unseen even when the root is back; a link that does not
/// resolve is unseen too.
/// Test: `an_incremental_reindex_with_an_unreadable_subdirectory_keeps_its_files`,
/// `an_incremental_reindex_with_an_absent_primary_root_keeps_its_files`,
/// `an_incremental_reindex_keeps_the_file_of_an_unresolved_link`,
/// `an_excluded_unreadable_folder_blocks_nothing_and_its_files_go`.
pub(super) fn unseen(
    handle: &IndexHandle,
    roots: &[WatchedRoot],
    missing: &[PathBuf],
    key: &str,
) -> (PathBuf, Option<String>) {
    let (path, found) = for_key(roots, Path::new(key));
    let why = match found {
        _ if missing.iter().any(|root| path.starts_with(root)) => {
            Some("its index root was absent".to_owned())
        }
        Presence::Deleted => None,
        Presence::Unproven(why) => Some(why),
        Presence::OnDisk => std::fs::File::open(&path).err().map(|e| e.to_string()),
        Presence::Outside => path.try_exists().err().map(|e| e.to_string()),
    };
    let reason = why
        .filter(|_| crate::service::index_admission::configured_file(handle, &path))
        .map(|why| format!("{}: {why}", path.display()));
    (path, reason)
}

/// `Err(reason)` when a forced run would lose stored files it could not see.
///
/// Why (#13873): a forced run stages an empty corpus, so every stored file it
/// cannot read is gone after the promotion.
/// What: refuses when a stored file is [`unseen`]; a folder with nothing in the
/// index does not count. When the stored files cannot be listed, a walk that
/// missed a location is refused and a whole one passes, since a forced run is
/// the repair of a broken corpus. A check that does not finish is refused. The
/// caller handles a zero-file walk.
/// Test: `a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store`,
/// `a_forced_reindex_with_an_unreadable_stored_file_keeps_every_store`,
/// `a_forced_reindex_beside_a_never_indexed_unreadable_folder_completes`,
/// `a_forced_reindex_over_an_unlisted_corpus_is_refused_beside_an_unreadable_folder`.
pub(super) async fn check_forced_walk(
    handle: &Arc<IndexHandle>,
    walk: &WalkResult,
) -> Result<(), String> {
    let missing = missing_roots(handle).await;
    let root_error = primary_root_error(handle).await;
    let whole = walk.unreadable == 0 && missing.is_empty() && root_error.is_none();
    let (corpus, open_failed) = {
        let indexer = handle.indexer.read().await;
        (indexer.corpus_store(), indexer.corpus_open_failed)
    };
    let held = Arc::clone(handle);
    let scan = move || -> anyhow::Result<Option<String>> {
        let Some(corpus) = corpus else {
            anyhow::ensure!(!open_failed, "the corpus did not open");
            return Ok(None);
        };
        let roots = WatchedRoot::table(&held.root_path, &held.additional_roots);
        let keys = corpus.list_indexed_files()?;
        Ok(keys
            .iter()
            .find_map(|key| unseen(&held, &roots, &missing, key).1))
    };
    let limit = walk_deadline_from(std::env::var(WALK_DEADLINE_ENV).ok().as_deref());
    let cause = match run_bounded(scan, limit).await {
        Ok(Ok(None)) => return Ok(()),
        Ok(Ok(Some(first))) => format!("stored files cannot be read, such as {first}"),
        Ok(Err(_)) if whole => return Ok(()),
        Ok(Err(e)) => format!("the walk missed a location and stored files are unknown ({e:#})"),
        Err(_) => "the check of the stored files did not finish".to_owned(),
    };
    Err(format!(
        "{cause}; nothing was replaced, the index keeps its stored chunks. {WAY_OUT} (#13873)"
    ))
}

/// The additional roots that were absent at the last walk (#7434).
pub(super) async fn missing_roots(handle: &IndexHandle) -> Vec<PathBuf> {
    let diag = handle.walk_diagnostics.read().await;
    diag.missing_index_roots.iter().map(PathBuf::from).collect()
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
/// `an_incremental_reindex_over_an_empty_root_keeps_its_files`.
pub(super) async fn check_zero_walk(
    handle: &IndexHandle,
    force: bool,
    walk: &WalkResult,
) -> Result<(), String> {
    let root_error = primary_root_error(handle).await;
    let unread = root_error.is_some() || walk.unreadable > 0;
    if !(force || unread) || !may_hold_chunks(handle).await {
        return Ok(());
    }
    let cause = match root_error {
        Some(e) => format!(
            "the index root {} cannot be read ({e})",
            handle.root_path.display()
        ),
        None if unread => format!(
            "the walk found zero files under {} and could not read {} of its entries",
            handle.root_path.display(),
            walk.unreadable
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
/// to open or to answer counts as populated: unknown is not empty.
/// Test: `a_forced_reindex_over_zero_files_is_refused_when_the_count_is_unknown`,
/// `a_forced_reindex_over_zero_files_completes_on_an_empty_index`.
async fn may_hold_chunks(handle: &IndexHandle) -> bool {
    let corpus = {
        let indexer = handle.indexer.read().await;
        if indexer.corpus_open_failed || indexer.in_memory_chunk_count().await > 0 {
            return true;
        }
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        return false;
    };
    let count = tokio::task::spawn_blocking(move || corpus.chunk_count()).await;
    !matches!(count, Ok(Ok(0)))
}
