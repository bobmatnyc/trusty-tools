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
//! #13873: [`check_walk`] also refuses a forced run over a walk that found
//! files but could not read a root, include path or directory.
//! Test: `zero_walk_13768_tests`, `unread_walk_13873_tests`.

use super::walk_bound::{walk_deadline_from, zero_files_reason, WALK_DEADLINE_ENV};
use crate::core::bounded_io::run_bounded;
use crate::core::registry::IndexHandle;
use crate::service::walker::WalkResult;
use std::path::PathBuf;

/// `Err(reason)` when `walk` must not replace or prune the index.
///
/// Why (#13873): a forced run stages an empty corpus, so the chunks of every
/// location the walk could not read are gone after the promotion, whatever
/// number of files it found elsewhere. Ruling 1: refuse, keep, name it.
/// What: a zero-file walk goes to [`check_zero_walk`]; otherwise a forced run
/// over a populated index with unread locations is refused. An incremental
/// run passes: the prune keeps those locations' files.
/// Test: `a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store`,
/// `a_forced_reindex_with_an_absent_additional_root_keeps_every_store`,
/// `a_forced_reindex_ignores_an_unreadable_excluded_subdirectory`.
pub(super) async fn check_walk(
    handle: &IndexHandle,
    force: bool,
    walk: &WalkResult,
) -> Result<(), String> {
    if walk.files.is_empty() {
        return check_zero_walk(handle, force, walk).await;
    }
    if !force || walk.unread_paths.is_empty() || !may_hold_chunks(handle).await {
        return Ok(());
    }
    Err(format!(
        "the walk could not read {}; nothing was replaced, the index keeps its stored chunks \
         (#13873). Make it readable, or exclude it with `exclude_globs`, and run the forced \
         reindex again",
        locations(&walk.unread_paths)
    ))
}

/// #13873: the report of an incremental run that kept unread locations.
pub(super) fn unread_report(unread: &[PathBuf]) -> String {
    format!(
        "the walk could not read {}; their stored chunks were kept, not pruned (#13873)",
        locations(unread)
    )
}

/// #13873: every location, comma-separated, for `last_walk_error`.
fn locations(paths: &[PathBuf]) -> String {
    let named: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    named.join(", ")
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
/// `an_incremental_reindex_still_prunes_when_every_file_was_deleted`,
/// `an_incremental_zero_file_walk_ignores_an_unreadable_excluded_subdirectory`;
/// the named locations by `an_incremental_reindex_with_a_locked_include_parent_prunes_nothing`.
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
        // #13873: name each location, as the forced-run refusal does.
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
