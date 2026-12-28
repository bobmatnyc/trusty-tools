//! M006 — delete the chunk rows an earlier chunking left beside the rows the
//! current chunker produces (issue #12402).
//!
//! Why: before #12315 the batch writer upserted by id and never removed a
//! file's earlier rows. A long function committed whole kept its parent row
//! beside the windows #10481 split it into (`place.rs` `bind_temp_beside` at
//! 84-114 beside its window at 84-107), and a line-shift edit kept the old
//! span's id. #12315 stopped new duplicates; this pass removes the ones
//! already written, at upgrade, per the owner ruling of 2026-12-17.
//!
//! What: phase A ([`scan`]) selects the files holding two overlapping rows of
//! one symbol, re-chunks each with the current pipeline, and plans the stored
//! ids no current chunking produces. The plan ([`plan::M006Plan`]) is written
//! to `_meta` before any delete. Phase B ([`prune`]) deletes in the order
//! redb, memory, BM25, vectors, symbol graph rebuild. The vector graph is not
//! rebuilt. The marker is removed last.
//! Any failed store read or write and an unknown embedder window is an `Err`:
//! the runner keeps `schema_version` at 5, the marker stays, and the next
//! start resumes from the plan. A second run plans nothing.
//!
//! What proves a row stale, one of two:
//! - by hash: the recorded file hash is that of the content on disk, and the
//!   current rows that replace the row are all stored.
//! - by content (for files a rescan re-indexed without
//!   recording a hash): every chunk the current chunker makes of the file on
//!   disk is stored under its id with identical text. The file's hash is
//!   deleted with the rows, so the next reindex reads the file again and a
//!   revert is indexed.
//!
//! Otherwise (also for a file that is gone, cannot be read or cannot be
//! chunked) the file keeps its rows, its hash is forgotten, so the next
//! reindex re-chunks it whatever its content then is and replaces every row,
//! and it is listed: the index status counts it as `m006_files_unproven`.
//! Schema 6 therefore means: each file with overlapping rows was pruned here,
//! or is listed and marked so that the next reindex settles it.
//!
//! How window vectors survive: the pass embeds nothing and deletes only stale
//! ids. A window id the current chunker produces is in the fresh set, so its
//! redb row, BM25 document and vector are never touched; the vector it had
//! before the pass is the vector it has after. The vector drop takes only ids
//! redb no longer holds.
//!
//! Bounds: the pass holds the index permit (`run_migrations_exclusive`), so a
//! reindex waits for it. Work is linear in the candidate files, in batches of
//! [`BATCH_SIZE`], with an INFO line per batch and the #3049 cancel checkpoint
//! at each batch boundary.
//!
//! Out of scope: rows of a renamed symbol share no name with the new rows, so
//! they are not candidates; a force reindex removes them.
//!
//! Test: `m006::tests`.

use anyhow::Result;
use async_trait::async_trait;

use crate::core::registry::IndexHandle;

use super::Migration;

pub(crate) mod plan;
mod prune;
mod scan;
mod timing;

#[cfg(test)]
mod tests;

/// Files re-chunked or pruned per batch. Mirrors M005.
const BATCH_SIZE: usize = 64;

/// Migration M006: drop superseded chunk rows (issue #12402).
///
/// Why: see the module doc.
/// What: a unit struct; the work is in [`M006DropSupersededChunks::run`].
/// Test: `m006_advances_exactly_one_version`,
/// `m006_drops_the_stale_parent_and_keeps_the_windows`.
pub struct M006DropSupersededChunks;

#[async_trait]
impl Migration for M006DropSupersededChunks {
    /// Why: M006 runs after M005 has given every named id its end line.
    fn source_version(&self) -> u32 {
        5
    }

    fn target_version(&self) -> u32 {
        6
    }

    fn description(&self) -> &'static str {
        "M006: drop chunk rows the current chunker no longer produces (issue #12402)"
    }

    /// Apply M006 to `index` through [`M006DropSupersededChunks::run`].
    async fn apply(&self, index: &IndexHandle) -> Result<(), anyhow::Error> {
        self.run(index).await.map(|_| ())
    }
}

/// What a finished M006 pass did (#12402).
///
/// What: `candidates` files had overlapping rows of one symbol; `files_planned`
/// held stale rows (`rows_planned` in all), `files_by_content` of them proven
/// by their stored text; `files_skipped` were gone or could not be read;
/// `files_unproven` (the skipped ones included) keep a row not proven stale,
/// the count the index status reports; `files_pruned` had their stale rows
/// deleted; `files_changed` no longer matched the plan at the delete;
/// `vectors_dropped` vectors left the store. All 0 when nothing was to do.
/// Test: `a_second_m006_run_is_a_no_op`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct M006Report {
    pub candidates: usize,
    pub files_planned: usize,
    pub rows_planned: usize,
    pub files_by_content: usize,
    pub files_skipped: usize,
    pub files_unproven: usize,
    pub files_pruned: usize,
    pub files_changed: usize,
    pub vectors_dropped: usize,
}

impl M006DropSupersededChunks {
    /// Run M006 on `index` and report what it did.
    ///
    /// Why: see the module doc.
    /// What: [`Self::run_with_switch`] with the live
    /// `TRUSTY_DEFERRED_WINDOW_SPLIT` value.
    /// Test: `m006_runs_through_the_production_chain`.
    pub(crate) async fn run(&self, index: &IndexHandle) -> Result<M006Report> {
        self.run_with_switch(index, crate::core::indexer::deferred_split_enabled())
            .await
    }

    /// Run M006 with the deferred-split switch given, so a test sets no env.
    ///
    /// Why: the switch decides whether an unreported window is unknown or
    /// assumed (see `scan::resolve_pipelines`).
    /// What: resumes an outstanding plan, or (absent one) builds a plan and
    /// stores it when it deletes anything, then runs phase B and removes the
    /// marker. Deletes no row when the plan is empty.
    /// Test: `m006_drops_the_stale_parent_and_keeps_the_windows`,
    /// `a_second_m006_run_is_a_no_op`,
    /// `m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop`,
    /// `an_unknown_window_fails_and_deletes_nothing`.
    pub(crate) async fn run_with_switch(
        &self,
        index: &IndexHandle,
        switch: bool,
    ) -> Result<M006Report> {
        let corpus = index.indexer.read().await.corpus_store();
        let Some(corpus) = corpus else {
            tracing::debug!(index_id = %index.id, "M006: no durable corpus, skipping");
            return Ok(M006Report::default());
        };
        let (plan, mut report) = match plan::M006Plan::load(&corpus).await? {
            Some(plan) => {
                tracing::warn!(
                    index_id = %index.id,
                    files = plan.files.len(),
                    rows = plan.stale_count(),
                    "M006: a previous pass did not finish; resuming from its plan"
                );
                let report = M006Report {
                    files_planned: plan.files.len(),
                    rows_planned: plan.stale_count(),
                    files_by_content: plan.by_content_count(),
                    ..M006Report::default()
                };
                (plan, report)
            }
            None => {
                let (plan, report) = scan::build_plan(index, &corpus, switch).await?;
                if plan.is_empty() {
                    tracing::info!(
                        index_id = %index.id,
                        candidates = report.candidates,
                        skipped = report.files_skipped,
                        files_unproven = report.files_unproven,
                        "M006: no superseded chunk rows to delete"
                    );
                    return Ok(report);
                }
                plan.store(&corpus).await?;
                (plan, report)
            }
        };
        tracing::info!(
            index_id = %index.id,
            files = report.files_planned,
            rows = report.rows_planned,
            "M006: deleting superseded chunk rows (#12402)"
        );
        prune::apply_plan(index, &plan, &mut report).await?;
        // #12402: the only step that records the pass as done; every earlier
        // failure returned above with the marker in place.
        plan::M006Plan::clear(&corpus).await?;
        // Read back, so a resumed pass logs what the status reports.
        let kept = index.indexer.read().await.m006_files_unproven().await;
        report.files_unproven = kept.unwrap_or(report.files_unproven);
        tracing::info!(
            index_id = %index.id,
            files_pruned = report.files_pruned,
            files_changed = report.files_changed,
            files_skipped = report.files_skipped,
            rows = report.rows_planned,
            vectors_dropped = report.vectors_dropped,
            files_unproven = report.files_unproven,
            files_by_content = report.files_by_content,
            "M006: complete; no chunk was re-embedded"
        );
        Ok(report)
    }
}

/// M006 stopped at a batch boundary because the index is being deleted (#12402).
///
/// What: raised before the marker is removed, so a surviving index resumes;
/// the runner keeps the schema at 5. See `M005Cancelled` for why the
/// checkpoint exists (#3049, #6581).
#[derive(Debug, thiserror::Error)]
#[error(
    "index '{index_id}': M006 stopped during its {phase} phase because this index is being \
     deleted (#3049 cancel); the schema stays at 5 and the plan marker is kept"
)]
pub struct M006Cancelled {
    /// The index whose delete signalled the cancel.
    pub index_id: String,
    /// `plan` or `delete`.
    pub phase: &'static str,
}

/// Log the stop and build the [`M006Cancelled`] error.
fn cancelled(index: &IndexHandle, phase: &'static str) -> anyhow::Error {
    tracing::warn!(index_id = %index.id, phase, "M006: index is being deleted; stopping at a checkpoint");
    anyhow::Error::new(M006Cancelled {
        index_id: index.id.to_string(),
        phase,
    })
}

/// The indexable text of `abs`, `None` when it cannot be read (#12402).
///
/// What: a file that is gone or unreadable is no proof, so its rows are kept;
/// the reason is logged. Never an `Err`: one unreadable file must not hold the
/// index at schema 5.
/// Test: `an_unreadable_file_is_kept_and_counted`,
/// `a_file_absent_during_the_pass_loses_its_duplicate_when_it_returns`.
async fn read_source(index: &IndexHandle, abs: &std::path::Path) -> Option<String> {
    let cap = index.size_caps.office;
    match crate::core::extract::read_content_with_cap(abs, cap).await {
        Ok(text) => Some(text),
        Err(_) if matches!(tokio::fs::try_exists(abs).await, Ok(false)) => {
            tracing::info!(index_id = %index.id, path = %abs.display(), "M006: file is gone from disk; the reindex prune owns its rows");
            None
        }
        Err(e) => {
            tracing::warn!(index_id = %index.id, path = %abs.display(), "M006: could not read the file; its rows are kept ({e})");
            None
        }
    }
}
