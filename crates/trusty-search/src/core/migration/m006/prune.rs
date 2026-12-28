//! M006 phase B: delete the planned rows in the order redb, memory, BM25,
//! vectors, graph (#12402).
//!
//! Why: the durable rows go first so a stop leaves nothing in memory that redb
//! lost, and the vector drop reads the corpus so a resumed pass removes the
//! vectors of rows an earlier run already deleted. Every failure is an `Err`:
//! the runner then keeps schema 5 and the plan marker.
//! What: [`apply_plan`] stamps the durable graph-dirty mark, then per batch
//! deletes each unchanged file's stale ids under that file's write lock, sweeps
//! the batch's ids out of the vector store, and finally saves the snapshot and
//! rebuilds the symbol graph. It never rebuilds the vector graph.
//! Test: `m006_drops_the_stale_parent_and_keeps_the_windows`,
//! `a_failed_redb_delete_keeps_schema_5_and_the_marker`,
//! `a_failed_vector_drop_keeps_schema_5_and_the_marker`,
//! `m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop`,
//! `m006_leaves_a_file_edited_since_the_plan`,
//! `an_unreadable_file_is_kept_and_counted`.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};

use super::plan::M006Plan;
use super::timing::DeleteTimes;
use super::{M006Report, BATCH_SIZE};
use crate::core::indexer::CodeIndexer;
use crate::core::registry::IndexHandle;
use crate::service::reindex::hash::hash_content;

/// #12402: test-only fault seam. The M006 snapshot save fails for each index
/// id listed here.
#[cfg(test)]
pub(super) static TEST_FAIL_M006_SAVE: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// Phase B: carry out `plan` on `index` (#12402).
///
/// What: a file's rows are deleted only while the disk content and the proof
/// (the recorded hash and the replacement rows, or the text of the rows) are
/// still the plan's. Otherwise the file keeps its rows, its hash is forgotten,
/// so the next reindex re-chunks it even after a revert, and it is listed as
/// kept, unless another hash recorded since says it was re-indexed; only ids
/// redb already lost are swept. A file that cannot be read has changed; a
/// failed store read or write is an `Err`. Holds each file's
/// write lock (#8959) across the re-read and the delete, so an `index_file`
/// of that file cannot interleave. One indexer read guard spans the deletes,
/// never nested: a queued writer on tokio's fair lock would block a second
/// read. Polls the #3049 cancel flag per batch. Logs the [`DeleteTimes`] line
/// when it ends without an `Err`.
/// Test: `a_file_edited_since_the_plan_loses_its_duplicate_at_the_next_reindex`,
/// `a_file_edited_after_the_proof_by_content_is_kept`,
/// `an_unreadable_file_is_kept_and_counted`.
pub(super) async fn apply_plan(
    index: &IndexHandle,
    plan: &M006Plan,
    report: &mut M006Report,
) -> Result<()> {
    // #12402: where the delete phase's time goes.
    let started = Instant::now();
    let mut times = DeleteTimes::default();
    let cancel = crate::service::reindex::index_cancel_flag(&index.id);
    // Resolved before the guard below: the resolver reads the indexer too.
    let hnsw_path = super::super::m005::resolve_hnsw_path(index)
        .await
        .context("M006: could not resolve the HNSW snapshot path")?;
    let indexer = index.indexer.read().await;
    let roots = indexer.chunk_roots();
    {
        // #8959: the durable stale mark lands before any row leaves, so a
        // stop at any later point still rebuilds the graph at the next load.
        // Held across the deletes so the quiet-window ticker does not rebuild
        // mid-pass; dropped before the rebuild below.
        let _graph_write = if indexer.skip_kg {
            None
        } else {
            Some(
                indexer
                    .begin_graph_write()
                    .await
                    .context("M006: could not mark the symbol graph stale")?,
            )
        };
        let rows_started = Instant::now();
        for (n, batch) in plan.files.chunks(BATCH_SIZE).enumerate() {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err(super::cancelled(index, "delete"));
            }
            let mut sweep: Vec<String> = Vec::new();
            for file in batch {
                sweep.extend(file.stale.iter().cloned());
                let _path_lock = indexer.lock_path_for_write(&file.path).await;
                let abs = roots.resolve_absolute(&file.path);
                let unchanged = super::read_source(index, &abs)
                    .await
                    .is_some_and(|text| hash_content(&text) == file.content_hash);
                let recorded = indexer.recorded_hash(&file.path).await?;
                let same_revision = recorded.as_ref() == Some(&file.content_hash);
                let by_content = file.rows_digest.is_some();
                if unchanged
                    && (same_revision || by_content)
                    && indexer.drop_superseded_rows(file).await.with_context(|| {
                        format!("M006: delete the superseded rows of '{}'", file.path)
                    })?
                {
                    report.files_pruned += 1;
                    continue;
                }
                report.files_changed += 1;
                tracing::warn!(index_id = %index.id, file = %file.path, "M006: file changed since the plan; its own re-index replaces its rows");
                if by_content || same_revision || recorded.is_none() {
                    // A revert to the plan's content would otherwise be
                    // hash-skipped and keep the duplicate.
                    indexer
                        .keep_unproven_files(std::slice::from_ref(&file.path), false)
                        .await
                        .context("M006: could not mark a kept file for re-chunking")?;
                }
            }
            report.vectors_dropped += indexer
                .drop_rows_absent_from_corpus(&sweep)
                .await
                .context("M006: drop the vectors of the deleted rows")?;
            tracing::info!(
                index_id = %index.id,
                batch = n + 1,
                batches = plan.files.len().div_ceil(BATCH_SIZE),
                files_pruned = report.files_pruned,
                vectors_dropped = report.vectors_dropped,
                "M006: deleting superseded rows"
            );
        }
        times.rows = rows_started.elapsed();
    }
    finish_stores(&indexer, &hnsw_path, report, &mut times).await?;
    tracing::info!("{}", times.line(&index.id.to_string(), started.elapsed()));
    Ok(())
}

/// Persist the vector removals and rebuild the symbol graph (#12402).
///
/// What: saves the snapshot on every pass that had a plan, not only one that
/// dropped a vector this run: a retry after a failed save drops nothing new,
/// yet the snapshot on disk still holds the vectors the failed run removed in
/// memory. A failed save is an `Err`, so the marker stays and the stamp
/// stays 5. For a store in view mode the save writes nothing: each removal is
/// already durable in the tombstone file (#10303). The vector graph is not
/// rebuilt, unlike in M005: the removals count as churn, and the store
/// compacts itself once that is due (#9450). The symbol graph is then rebuilt
/// from the corpus; a failed rebuild leaves the durable dirty mark, which the
/// load heal and the rebuild ticker act on.
/// Test: `a_failed_snapshot_save_is_saved_by_the_retry_before_schema_6`,
/// `m006_drops_vectors_without_a_whole_graph_rebuild`,
/// `m006_on_a_view_mode_store_keeps_its_removals_across_a_reopen`.
async fn finish_stores(
    indexer: &CodeIndexer,
    hnsw_path: &Path,
    report: &M006Report,
    times: &mut DeleteTimes,
) -> Result<()> {
    let save_started = Instant::now();
    // #12402: save whenever the pass had a plan; `vectors_dropped` counts
    // only this run, and a retry after a failed save drops nothing.
    // #12402: no `compact_vector_store` here. It re-links the whole vector
    // graph (238 s of a 649 s pass at 380k rows) and no removal depends on it.
    if report.rows_planned > 0 {
        #[cfg(test)]
        if TEST_FAIL_M006_SAVE
            .lock()
            .is_ok_and(|f| f.contains(&indexer.index_id))
        {
            anyhow::bail!("injected M006 snapshot save failure (#12402 test seam)");
        }
        indexer
            .save_vector_store(hnsw_path)
            .await
            .context("M006: could not save the HNSW snapshot after the vector drop")?;
    }
    times.save = save_started.elapsed();
    let graph_started = Instant::now();
    if !indexer.skip_kg {
        let _ = indexer.rebuild_symbol_graph_now().await;
    }
    times.symbol_graph = graph_started.elapsed();
    Ok(())
}
