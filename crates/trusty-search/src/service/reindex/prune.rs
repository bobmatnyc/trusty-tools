//! Prune-pass logic for non-force incremental reindexes (issue #848).
//!
//! Why: after the #839 carryover fix, `copy_all_from` seeds the staging corpus
//! with ALL live rows before the batch loop runs.  A file deleted from disk is
//! never walked → never re-indexed → its rows survive in the staging corpus
//! untouched and are promoted with the rest.  This module computes the
//! set-difference between the walked files and the staged corpus, then removes
//! every stale file's data from all stores.
//!
//! #7004 adds the force path's counterpart, `reconcile_warm_state_to_promoted_corpus`:
//! force needs no staging prune, but its promotion leaves the WARM state
//! (chunk map, BM25, vectors) still holding the rebuild's obsolete chunks.
//!
//! What: exports `prune_deleted_files_from_staging`,
//! `reconcile_warm_state_to_promoted_corpus`, and `to_corpus_relative_path`.
//! The latter is the single canonical normalisation that BOTH the batch loop
//! and the prune pass use, guaranteeing the strings are identical so the
//! set-difference can never generate false "deleted" entries.
//!
//! Test: see `prune_tests.rs` (loaded as `#[cfg(test)] mod tests`).

use super::zero_walk::{Stored, Walked, WAY_OUT};
use crate::core::registry::{IndexHandle, IndexId};
use dashmap::DashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Convert an absolute `path` to the corpus-relative string form.
///
/// Why: the batch loop and the prune pass must produce IDENTICAL strings
/// for the same file, or the prune's set-difference will falsely classify
/// live files as "deleted" and wipe the staging corpus.  Having one
/// canonical function called from both sites closes that risk permanently.
///
/// What: strips `root` from `path` via `strip_prefix` and calls
/// `display().to_string()`, normalising separators to the platform default
/// (forward-slash on Unix, back-slash on Windows — consistent within the
/// same daemon process, which is all that matters for a set-compare that
/// never crosses machine boundaries).  The `unwrap_or` branch that returns
/// the ABSOLUTE path is intentionally preserved for the edge case where
/// `strip_prefix` fails (e.g. a symlink whose target escapes the root);
/// the batch loop has the same fallback, so the strings still match.
///
/// Test: `additional_root_file_is_stored_root_relative`,
/// `to_corpus_relative_path_agrees_with_batch_loop` and
/// `disk_existence_guard_skips_live_file` in `prune_tests.rs`.
pub(super) fn to_corpus_relative_path(root: &Path, additional: &[PathBuf], path: &Path) -> String {
    // #7434: relative to the root that owns `path` — bare under the primary
    // root (byte-identical to the single-root form), `@root<n>/…` under an
    // additional one, absolute under none.
    crate::core::index_roots::relative_path(root, additional, path)
}

/// What one prune pass did (#9212): files pruned, and files it could not prune.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct PruneOutcome {
    /// Deleted files whose chunks left every store.
    pub(super) pruned: usize,
    /// Unwalked files kept for the next walk: a refused delete, or a deletion
    /// that is not proven (#13873).
    pub(super) failed: usize,
}

/// Prune stale data from the staging corpus for files deleted from disk (issue #848).
///
/// Why: after the #839 carryover fix, `copy_all_from` seeds the staging corpus
/// with ALL live rows before the batch loop runs.  A file deleted from disk is
/// never walked → never re-indexed → its rows survive in the staging corpus
/// untouched and are promoted with the rest. Search then returns results from
/// files that no longer exist. Only a `--force` reindex (empty staging, full
/// re-walk) avoided this; an incremental reindex permanently carried stale data.
///
/// What: computes `deleted_files = (files stored in staging corpus) − (walked
/// file set)` and, for each deleted file:
///   1. verifies its deletion is proven (#13873, `Walked::judge`), or that
///      the index's admission policy now EXCLUDES it (#8922),
///   2. removes its data from: the staging redb corpus (chunk rows, entity row,
///      file-hash entry, all in one transaction — #11087), the in-memory HNSW +
///      BM25 + chunk map + embedding LRU, and the in-process file-hash DashMap.
///
/// Errors from individual store operations are counted and a single aggregated
/// `warn!` is emitted at the end if any files partially failed (fix 3).
/// #9212: the chunk delete fails closed. A refused delete leaves the file's
/// chunks, entity list and hash in every store and skips the file, so the
/// next walk finds it again; the caller withholds its stamps on `failed > 0`.
///
/// The function is a no-op when `deleted_files` is empty (no files were removed
/// since the last reindex).  Corpus errors from `list_indexed_files` bubble up
/// via `warn` only (same tolerance as every other corpus helper in this module).
///
/// Applies ONLY to the NON-force incremental path (corpus_swap_tmp.is_some()
/// && !force && !memory_aborted); the caller already gates it.
///
/// #10738: before the first removal it writes the identity bump marker into
/// the staging corpus, so the promotion raises the generation; a failed marker
/// write prunes nothing and counts as one failure.
/// Test: `prune_pass_removes_deleted_file_from_staged_corpus`,
/// `a_prune_that_removes_a_pushed_path_raises_the_generation`,
/// `disk_existence_guard_skips_live_file` and
/// `reindex_prunes_a_file_that_became_excluded_and_sops_content` in `prune_tests.rs`;
/// the refused arm by `a_refused_prune_delete_keeps_the_file_and_withholds_the_stamps`;
/// an absent additional root by `a_missing_additional_root_keeps_its_chunks`;
/// an unproven deletion by `unread_walk_13873_tests`;
/// a refused write by `a_reindex_drops_a_deleted_file_whose_write_was_refused`.
pub(super) async fn prune_deleted_files_from_staging(
    handle: &IndexHandle,
    walked_files: &[PathBuf],
    canonical_root: &Path,
    hashes: &Arc<DashMap<PathBuf, String>>,
    index_id: &IndexId,
) -> PruneOutcome {
    // Build the walked set using the shared canonical normalisation so strings
    // are guaranteed identical to those stored by the batch loop.
    let walked_set: std::collections::HashSet<String> = walked_files
        .iter()
        .map(|p| to_corpus_relative_path(canonical_root, &handle.additional_roots, p))
        .collect();

    // Query the staging corpus for all file paths currently stored.
    // TODO: `list_indexed_files` is a full CHUNKS_TABLE scan; a future
    // FILES_TABLE secondary index would make this O(1) per file instead of
    // O(total_chunks). Tracked as a known perf improvement — do not implement
    // a secondary index here.
    // #13905: redb does not list a file whose write was refused.
    let (corpus, unsaved) = {
        let indexer = handle.indexer.read().await;
        (indexer.corpus_store(), indexer.unsaved_files())
    };
    let Some(corpus) = corpus else {
        return PruneOutcome::default(); // No durable corpus — nothing to prune.
    };
    // #13873: an unknown file list proves nothing current; withhold the stamps.
    let (pruned, failed) = (0, 1);
    let indexed_files = match tokio::task::spawn_blocking(move || corpus.list_indexed_files()).await
    {
        Ok(Ok(files)) => files,
        Ok(Err(e)) => {
            tracing::warn!(
                "reindex[{}]: prune pass: could not list indexed files ({e}) — \
                     skipping prune",
                index_id.0
            );
            return PruneOutcome { pruned, failed };
        }
        Err(e) => {
            tracing::warn!(
                "reindex[{}]: prune pass: list_indexed_files task panicked ({e}) — \
                     skipping prune",
                index_id.0
            );
            return PruneOutcome { pruned, failed };
        }
    };

    // Set-difference: files in the corpus that were NOT walked.
    let deleted_files: std::collections::BTreeSet<String> = indexed_files
        .into_iter()
        .chain(unsaved)
        .filter(|f| !walked_set.contains(f.as_str()))
        .collect();

    if deleted_files.is_empty() {
        tracing::debug!(
            "reindex[{}]: prune pass: no deleted files detected",
            index_id.0
        );
        return PruneOutcome::default();
    }

    tracing::info!(
        "reindex[{}]: prune pass: {} deleted file(s) detected — pruning stale data",
        index_id.0,
        deleted_files.len()
    );

    // Per-file removal from in-memory + staging redb structures.
    // `remove_file_no_kg_rebuild` handles: in-memory chunks/HNSW/BM25/LRU
    // + redb chunks + redb entities + redb hash, in one transaction (#11087).
    // The KG rebuild is omitted per-file because Phase 3 rebuilds it once for
    // the whole reindex.
    //
    // Fix 3: count per-file failures; emit one aggregated warn at the end.
    let mut total_pruned_chunks: usize = 0;
    let mut pruned_paths_for_hash: Vec<String> = Vec::new();
    let mut failed_count: usize = 0;
    // #10738: set once the staging corpus carries the prune's bump marker.
    let mut bump_marked = false;

    let walked = Walked::new(handle, canonical_root, walked_files);
    // #13873: how many files were kept unseen, and why the first one was.
    let mut kept: Option<(usize, String)> = None;
    for file_path in &deleted_files {
        // SAFETY GUARD (fix 1, #13873): remove a file only when its deletion is
        // proven or the index's settings exclude it (#8922).
        let mut verdict = walked.judge(handle, file_path);

        // #10738: a prune removes a path no caller asked to remove (a pushed
        // path not on disk among them); mark staging so its promotion bumps.
        // Fail closed: no marker, no removal; the next walk retries.
        if verdict == Stored::Removable && !bump_marked {
            let corpus = handle.indexer.read().await.corpus_store();
            if let Err(e) = crate::service::index_identity::mark_staging_before_prune(corpus).await
            {
                tracing::warn!("reindex[{}]: prune pass skipped: {e:#}", index_id.0);
                failed_count += 1;
                break;
            }
            bump_marked = true;
        }
        // #13873: asked again directly before the removal, so a volume that
        // went away since keeps its files.
        if verdict == Stored::Removable {
            verdict = walked.judge(handle, file_path);
        }
        if verdict != Stored::Removable {
            tracing::debug!(
                "reindex[{}]: prune: keeping {file_path}: {verdict:?}",
                index_id.0
            );
            // Only an unseen file is a failure, which withholds the stamps. The
            // others are on disk (#7396); a cloud folder must still be stamped.
            if let Stored::Unseen(reason) = verdict {
                kept.get_or_insert((0, reason)).0 += 1;
                failed_count += 1;
            }
            continue;
        }
        let n = {
            let indexer = handle.indexer.read().await;
            match indexer.remove_file_no_kg_rebuild(file_path).await {
                Ok(count) => count,
                Err(e) => {
                    tracing::warn!(
                        "reindex[{}]: prune pass: remove_file_no_kg_rebuild for {} failed ({e})",
                        index_id.0,
                        file_path,
                    );
                    failed_count += 1;
                    // #9212: the delete failed closed, so the file's rows are
                    // still in every store; keep its hash for the next walk.
                    continue;
                }
            }
        };
        total_pruned_chunks += n;

        // Evict from the in-process PathBuf-keyed DashMap.
        // Chunk paths are relative strings; the DashMap is keyed by PathBuf.
        hashes.remove(&PathBuf::from(file_path));

        pruned_paths_for_hash.push(file_path.clone());

        tracing::debug!(
            "reindex[{}]: prune pass: removed {} stale chunk(s) for deleted file {}",
            index_id.0,
            n,
            file_path,
        );
    }

    // #11087: no batched hash delete here any more. Each file's hash row left
    // in its chunks' transaction above; a separate later delete left a
    // committed hash with no chunks when the process exited between the two.

    if let Some((count, first)) = kept {
        let report = format!(
            "stored chunks kept for {count} file(s) not proven deleted ({first}). {WAY_OUT} (#13873)"
        );
        tracing::warn!("reindex[{}]: prune pass: {report}", index_id.0);
        handle.walk_diagnostics.write().await.last_walk_error = Some(report);
    }

    // Fix 3: aggregate failure report.
    if failed_count > 0 {
        tracing::warn!(
            "reindex[{}]: prune pass: {} file(s) failed to fully prune — \
             the next reindex retries them",
            index_id.0,
            failed_count,
        );
    }

    tracing::info!(
        "reindex[{}]: prune pass: pruned {} stale chunk(s) from {} deleted file(s)",
        index_id.0,
        total_pruned_chunks,
        pruned_paths_for_hash.len(),
    );
    PruneOutcome {
        pruned: pruned_paths_for_hash.len(),
        failed: failed_count,
    }
}

/// Reconcile the warm in-memory state to the corpus a force reindex just
/// promoted (issue #7004).
///
/// Why: the prune pass above is skipped on the force path, because force stages
/// an EMPTY corpus and therefore carries no stale rows forward. That reasoning
/// covers redb and nothing else. The warm chunk map, the BM25 index and the
/// vector store all survive the promotion untouched, still holding chunks for
/// files that no longer exist or no longer match the walker's include set —
/// and both `embed_deferred_chunks_gated` and `flush_corpus_to_disk` enumerate
/// that warm map, so deferred embedding gives the obsolete chunks vectors again
/// and the next graceful shutdown writes them back into the promoted corpus.
/// What: delegates to [`reconcile_with_id_reader`] with the real corpus scan.
/// Test: `prune_tests::force_rebuild_drops_chunks_for_a_deleted_file` and
/// `prune_tests::force_rebuild_drops_chunks_for_a_file_outside_the_include_set`;
/// a refused write by `a_forced_reindex_drops_a_deleted_file_whose_write_was_refused`.
pub(super) async fn reconcile_warm_state_to_promoted_corpus(
    handle: &IndexHandle,
    index_id: &IndexId,
) {
    reconcile_with_id_reader(handle, index_id, |corpus| corpus.list_chunk_ids()).await;
    // #13905: the drop above goes by chunk id, so a deleted or excluded file
    // whose write was refused kept its mark. A file still in the tree keeps it.
    let indexer = handle.indexer.read().await;
    let walked = Walked::new(handle, &handle.root_path, &[]);
    for file in indexer.unsaved_files() {
        if walked.judge(handle, &file) != Stored::Removable {
            continue;
        }
        if let Err(e) = indexer.remove_file_no_kg_rebuild(&file).await {
            tracing::warn!(
                "reindex[{}]: force reconcile: {file} kept its refused chunks ({e:#})",
                index_id.0
            );
        }
    }
}

/// Share the real reconciliation with per-call id-scan failure coverage.
///
/// Why: `list_chunk_ids` has no reachable failure from outside — redb's file
/// lock means a test cannot break a read behind the store's back — so the
/// fail-closed arm has to be reached through an injected reader. Mirrors
/// `corpus_swap::begin_staged_corpus_swap_with_schema_reader`, which exists for
/// the same reason. The injection also lets a test hand over a DELIBERATELY
/// STALE id set, which is what the concurrent-write race looks like from here.
/// What: four steps, every failure arm leaving the warm state untouched — read
/// the promoted id set, collect the warm ids absent from it, RE-CONFIRM those
/// candidates against the corpus, then drop only the ones it no longer holds.
///
/// The re-confirmation is the race fix. `index_file` runs under
/// `indexer.read()`, the same shared lock this pass takes, and nothing gates it
/// on `ReindexStatus::Running`; a call landing between the id scan and the warm
/// snapshot leaves its new id in the warm map but not in `keep`. Dropping it
/// would strip a chunk from BM25 and the vector store while its redb row
/// stayed — a write that answered `indexed: true` becoming unsearchable until
/// the next reindex. `commit_parsed_batch` writes redb BEFORE the warm map, so
/// any such id already has its row by the time the re-confirmation reads, and
/// the candidate is kept.
/// Test: `prune_tests::force_reconcile_keeps_a_chunk_written_after_the_id_snapshot`,
/// `prune_tests::force_reconcile_leaves_warm_chunks_alone_when_the_id_scan_fails`,
/// `prune_tests::force_reconcile_leaves_warm_chunks_alone_without_a_corpus`.
async fn reconcile_with_id_reader(
    handle: &IndexHandle,
    index_id: &IndexId,
    read_ids: impl FnOnce(
            &crate::core::corpus::CorpusStore,
        ) -> anyhow::Result<std::collections::HashSet<String>>
        + Send
        + 'static,
) {
    let corpus = {
        let indexer = handle.indexer.read().await;
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        tracing::warn!(
            "reindex[{}]: force reconcile: no corpus installed after promotion — \
             warm chunks left as they are",
            index_id.0
        );
        return;
    };
    let scan_corpus = std::sync::Arc::clone(&corpus);
    let promoted_ids = match tokio::task::spawn_blocking(move || read_ids(&scan_corpus)).await {
        Ok(Ok(ids)) => ids,
        Ok(Err(e)) => {
            tracing::warn!(
                "reindex[{}]: force reconcile: could not list the promoted corpus's \
                 chunk ids ({e}) — warm chunks left as they are",
                index_id.0
            );
            return;
        }
        Err(e) => {
            tracing::warn!(
                "reindex[{}]: force reconcile: chunk-id scan task panicked ({e}) — \
                 warm chunks left as they are",
                index_id.0
            );
            return;
        }
    };
    let candidates = {
        let indexer = handle.indexer.read().await;
        indexer.warm_chunk_ids_absent_from(&promoted_ids).await
    };
    if candidates.is_empty() {
        return;
    }
    // #7004: a candidate whose row is in the corpus was written by someone else
    // between the two snapshots — keep it.
    let confirm_corpus = std::sync::Arc::clone(&corpus);
    let confirm_ids = candidates.clone();
    let still_durable =
        match tokio::task::spawn_blocking(move || confirm_corpus.existing_chunk_ids(&confirm_ids))
            .await
        {
            Ok(Ok(present)) => present,
            Ok(Err(e)) => {
                tracing::warn!(
                    "reindex[{}]: force reconcile: could not re-confirm {} candidate \
                     chunk(s) against the promoted corpus ({e}) — warm chunks left as \
                     they are",
                    index_id.0,
                    candidates.len()
                );
                return;
            }
            Err(e) => {
                tracing::warn!(
                    "reindex[{}]: force reconcile: re-confirmation task panicked ({e}) — \
                     warm chunks left as they are",
                    index_id.0
                );
                return;
            }
        };
    let obsolete: Vec<String> = candidates
        .into_iter()
        .filter(|id| !still_durable.contains(id))
        .collect();
    if !still_durable.is_empty() {
        tracing::info!(
            "reindex[{}]: force reconcile: kept {} chunk(s) written after the id \
             snapshot",
            index_id.0,
            still_durable.len(),
        );
    }
    let dropped = {
        let indexer = handle.indexer.read().await;
        indexer.drop_warm_chunks(&obsolete).await
    };
    if dropped > 0 {
        tracing::info!(
            "reindex[{}]: force reconcile: dropped {} obsolete warm chunk(s) absent \
             from the promoted corpus ({} promoted)",
            index_id.0,
            dropped,
            promoted_ids.len(),
        );
    }
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod prune_tests;
