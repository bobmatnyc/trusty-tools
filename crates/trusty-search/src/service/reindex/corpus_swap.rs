//! Atomic corpus swap: open/seed/commit/abort for staged reindex (#28, #603).
//!
//! Why: every reindex (force or incremental) stages its rebuilt corpus in a
//! sibling `index.redb.tmp` and atomically renames it into place only on
//! success (#603). Before this change, any reindex failure destroyed the only
//! searchable corpus. Keeping the swap plumbing in one file makes the
//! safety-critical rename path easy to audit.
//!
//! What:
//! - `staging_corpus_path` — the one place the staging path is resolved (#3979).
//! - `begin_staged_corpus_swap` — open a fresh staging store, seed it from the
//!   live corpus for an incremental reindex (#839), always carry the
//!   contributed graph overlay and applied migration stamp across, or ADOPT an interrupted run's
//!   staging store when resuming (#3979).
//! - `commit_staged_corpus_swap` — rename staging → live on success, gated on
//!   the `PromotionRelease` token so the resume checkpoint cannot be left in a
//!   promoted corpus by reordering the caller's statements (#4721).
//! - `abort_staged_corpus_swap` — delete staging and re-open live on failure.
//!
//! Test: `incremental_reindex_no_durable_data_loss` and
//! `incremental_reindex_carryover_failure_aborts` in `service::reindex::tests`;
//! the adopt path in `service::reindex::resume_tests`.

use crate::core::corpus::CorpusOpenFailure;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::index_identity;
use anyhow::Context;
use std::path::{Path, PathBuf};

use super::checkpoint::{ReindexCheckpoint, ResumeState};

// #10738: split out to keep this file under the line cap.
#[path = "corpus_swap_adopt.rs"]
mod adopt;

// #10738: parks a test inside the detach windows below.
#[cfg(test)]
#[path = "corpus_swap_detach_hook.rs"]
pub(in crate::service) mod detach_hook;

/// #14194: how long a swap waits for the word index to let a corpus go. A page
/// takes milliseconds; the longest read compares all chunk ids of an index.
const WORD_READERS_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Resolve this run's staging corpus path for this index, or `None` when it
/// cannot be resolved.
///
/// Why (#3979): `begin_staged_corpus_swap` used to compute this inline, but the
/// resume probe has to look at the SAME file before staging begins. Two copies
/// of the colocated-vs-legacy routing would be a silent correctness hazard — the
/// probe could inspect one file while the swap wrote another — so both callers
/// share this one function.
/// What: returns `staging_name` (the run's own file, #8889) inside the
/// registry-named storage directory
/// (#8438 — never chosen by probing for `<root>/.trusty-search/`). A resolution
/// failure is logged — a #8438 guard refusal at `error`, anything else at
/// `warn` — and returns `None`, which puts the caller on the
/// direct-write-to-live fallback; the live
/// path goes through the same resolver and is refused the same way.
/// Test: `super::resume_tests::interrupted_reindex_resumes_to_identical_index`
/// depends on the probe and the swap agreeing on one path.
pub(super) async fn staging_corpus_path(
    handle: &IndexHandle,
    index_id: &IndexId,
    staging_name: &str,
) -> Option<PathBuf> {
    // #8889: a per-run name, never the shared `index.redb.tmp`.
    let resolved = crate::service::storage_layout::handle_file(handle, staging_name).await;
    match resolved {
        Ok(p) => Some(p),
        Err(e) => {
            // #8438: a resolver refusal is a misconfiguration, logged at error.
            if crate::service::storage_layout::is_write_refusal(&e) {
                tracing::error!(
                    "staged corpus swap: staging corpus path for '{}' refused ({e:#}) — the \
                     live corpus path is refused the same way",
                    index_id.0
                );
            } else {
                tracing::warn!(
                    "staged corpus swap: cannot resolve staging corpus path for '{}' ({e:#}) \
                     — reindex will write directly to the live corpus",
                    index_id.0
                );
            }
            None
        }
    }
}

/// Begin the atomic-swap corpus staging for a reindex (issue #28, Phase 4;
/// durable-data-loss fix issue #839).
///
/// Why: every reindex (force or incremental) stages its rebuilt corpus in a
/// sibling `index.redb.tmp` and atomically renames it into place only on
/// success (#603). For a NON-force incremental reindex, before any batch
/// writes, copy every row from the LIVE corpus into the fresh staging store
/// so that hash-skipped (unchanged) files survive the atomic rename.
///
/// The contributed graph overlay (`kg_contrib`) is carried across on BOTH
/// paths, force included. The rename is the whole mechanism: a table the
/// staging file does not hold ceases to exist when the swap commits, and
/// `kg_contrib` is written only by the external `POST /indexes/{id}/graph`
/// ingest, which a reindex never calls. Leaving it behind on the force path
/// therefore destroyed data the daemon cannot rebuild while the run reported
/// `Complete` (ADR-0009 §Decision 1 requires the opposite).
///
/// What: when the index has a durable corpus store, deletes earlier runs'
/// leftover staging files and opens a fresh staging corpus under this run's own
/// `staging_name` (#8889), seeds it from the live corpus (whole corpus when
/// `!force`, contributed overlay and applied migration stamp always), and
/// swaps it onto the indexer. Force preserves the exact prior schema version;
/// only the migration runner can advance it after applying a migration (#6985).
/// Returns `Ok(Some(path))` on success; `Ok(None)` when staging is skipped
/// (BM25-only / unresolvable temp path) or, on the force path, when staging
/// could not be opened or seeded — direct-write-to-live performs no rename, so
/// the live corpus and its contributions stay intact; `Err(e)` when a seeding
/// copy failed for an incremental reindex — caller MUST abort the reindex
/// immediately.
///
/// Issue #3979: `resume` is `Some` only when [`super::checkpoint::probe_resume`]
/// already proved an existing staging corpus adoptable. In that case this
/// function ADOPTS that file (plain `open`, no `open_fresh`, no carryover copy —
/// the carryover is already inside it from the interrupted run) instead of
/// recreating it. When `resume` is `None` the behaviour is byte-for-byte the
/// pre-#3979 path, plus a checkpoint record stamped into the fresh staging
/// corpus so a future interruption is itself resumable.
/// Test: `incremental_reindex_no_durable_data_loss`,
/// `incremental_reindex_carryover_failure_aborts`,
/// `super::resume_tests::interrupted_reindex_resumes_to_identical_index`, and
/// `super::contrib_survival_tests` for the contributed-overlay carry on both
/// the force and incremental paths; `schema_tests::staging_preserves_exact_applied_schema_without_advancing_it`
/// and `schema_tests::force_reindex_preserves_schema_and_vectors_after_reopen`
/// cover the migration stamp through actual promotion and cold reopen.
pub(super) async fn begin_staged_corpus_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    force: bool,
    // #4721: taken BY VALUE so the adoption consumes the probe's open store —
    // a shared handle left behind would still hold the redb file at promote
    // time, when the rename requires every handle released.
    resume: Option<ResumeState>,
    checkpoint: Option<&ReindexCheckpoint>,
    staging_name: &str,
) -> Result<Option<PathBuf>, anyhow::Error> {
    begin_staged_corpus_swap_with_schema_reader(
        handle,
        index_id,
        force,
        resume,
        checkpoint,
        staging_name,
        crate::core::corpus::CorpusStore::read_schema_version_sync,
    )
    .await
}

/// Share the real staging path with per-call metadata read failure coverage.
/// Why: a failed read must leave the live store installed, without global
/// failpoints or constructing a corpus that violates redb's table invariants.
/// Test: `schema_tests::failed_schema_read_does_not_promote_force_staging`.
async fn begin_staged_corpus_swap_with_schema_reader(
    handle: &IndexHandle,
    index_id: &IndexId,
    force: bool,
    resume: Option<ResumeState>,
    checkpoint: Option<&ReindexCheckpoint>,
    staging_name: &str,
    read_schema: impl FnOnce(&crate::core::corpus::CorpusStore) -> anyhow::Result<u32> + Send + 'static,
) -> Result<Option<PathBuf>, anyhow::Error> {
    // #3979: adopt the already-validated staging corpus rather than deleting it.
    if let Some(state) = resume {
        return adopt::adopt_staged_corpus(handle, index_id, state).await;
    }
    // Quick read-lock probe: nothing to stage if no durable corpus.
    // Also capture the live corpus Arc for the incremental copy path (#839).
    let (live_corpus, writes_before) = {
        let indexer = handle.indexer.read().await;
        if !indexer.has_corpus_store() {
            return Ok(None);
        }
        // Captured on BOTH paths: an incremental reindex copies the whole live
        // corpus (#839), and a force reindex — which deliberately starts with
        // no chunks — still has to carry the contributed overlay across the
        // swap (ADR-0009), because nothing in the pipeline can regenerate it.
        // #10738: the finished-write count, taken before the copy begins.
        (indexer.corpus_store(), indexer.live_writes_finished())
    };
    // Whether this is an incremental (carryover) reindex — tracked so the
    // error path can distinguish a copy failure from a staging-open failure.
    // Derived from `force` rather than from `live_corpus`, which is now `Some`
    // on both paths.
    let is_incremental_carryover = !force;
    // Issue #403: route tmp corpus path to colocated or legacy storage
    // (extracted to `staging_corpus_path` for #3979 — the resume probe must
    // resolve the identical path).
    let Some(tmp_path) = staging_corpus_path(handle, index_id, staging_name).await else {
        return Ok(None);
    };
    // #8889: delete earlier runs' staging files; this run never opens them.
    super::staging_leftovers::sweep(&tmp_path, index_id).await;
    // Open the staging store on a blocking worker (redb's API is sync), then
    // seed it from the live corpus when performing an incremental reindex.
    //
    // IMPORTANT: if the carryover copy fails we propagate the error upward so
    // the caller can abort the reindex entirely.
    let tmp_for_open = tmp_path.clone();
    let index_id_str = index_id.0.clone();
    let staged_result = tokio::task::spawn_blocking(move || {
        let store = crate::core::corpus::CorpusStore::open_fresh(&tmp_for_open)?;
        if let Some(live) = live_corpus {
            if !force {
                // Copy all durable rows (chunks + entities + file_hashes +
                // _meta) from the live corpus into the fresh staging store.
                store.copy_all_from(&live).with_context(|| {
                    format!(
                        "reindex[{index_id_str}]: failed to seed staging corpus from live corpus \
                         — aborting incremental reindex to preserve live corpus integrity"
                    )
                })?;
            } else {
                // #6985: force rebuilds derived rows, but promotion must retain
                // which migrations already ran. Copy only the applied stamp;
                // using CURRENT_SCHEMA_VERSION would skip pending migrations.
                // An absent/unversioned stamp remains absent in fresh staging.
                let version = read_schema(&live).with_context(|| {
                    format!("reindex[{index_id_str}]: read live migration stamp for force staging")
                })?;
                if version != 0 {
                    store.write_schema_version_sync(version).with_context(|| {
                        format!(
                            "reindex[{index_id_str}]: preserve migration stamp in force staging"
                        )
                    })?;
                }
                // #9169: keep the last reindex stamp readable while the
                // indexer serves staging; the commit writes a new one.
                if let Ok(Some(unix)) = live.read_reindexed_unix_sync() {
                    store.write_reindexed_unix_sync(unix).with_context(|| {
                        format!("reindex[{index_id_str}]: carry the reindex stamp into staging")
                    })?;
                }
            }
            // See PR #5527. ADR-0009: the promotion is a rename, so a contribution absent
            // from staging is destroyed by it — and nothing regenerates
            // `kg_contrib` the way the chunk rebuild regenerates `kg_nodes` /
            // `kg_edges`. Unconditional, because force is the path that
            // otherwise carries nothing at all.
            //
            // Its own read transaction, opened after `copy_all_from` commits.
            // An ingest landing between this snapshot and `swap_corpus_store`
            // below writes to the LIVE corpus and is missed by the promotion —
            // a window bounded by this copy's own duration, so narrower than
            // the #839 chunk window it sits inside. It also extends that
            // pre-existing chunk window by however long this copy takes, which
            // is small: `kg_contrib` holds one blob per producer against a
            // whole-corpus copy.
            let carried = store.copy_contrib_from(&live).with_context(|| {
                format!(
                    "reindex[{index_id_str}]: failed to carry the contributed graph overlay into \
                     the staging corpus — aborting rather than promoting a corpus that would \
                     silently drop externally-supplied data no reindex can rebuild"
                )
            })?;
            if carried > 0 {
                tracing::info!(
                    "reindex[{index_id_str}]: carried {carried} contributed graph(s) into the \
                     staging corpus (ADR-0009)"
                );
            }
        }
        Ok::<_, anyhow::Error>(store)
    })
    .await;
    let staged = match staged_result {
        Ok(Ok(store)) => store,
        Ok(Err(e)) => {
            if is_incremental_carryover {
                // Carryover copy failed: propagate so the caller aborts the reindex.
                tracing::error!(
                    "reindex[{}]: ABORTING — could not copy live corpus into staging store ({e}); \
                     live corpus remains intact",
                    index_id.0
                );
                // Best-effort removal of the orphaned staging tmp.
                if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
                    tracing::warn!(
                        path = %tmp_path.display(),
                        error = %rm_err,
                        "reindex[{}]: could not remove orphaned staging tmp after \
                         carryover copy failure — stale file may remain until next \
                         daemon restart (issue #845)",
                        index_id.0
                    );
                }
                return Err(e);
            }
            // For a force reindex (no carryover), failure to open or seed
            // staging is non-fatal: fall through to direct-write mode. That is
            // also the safe answer when the contributed-overlay carry is what
            // failed — direct-write never renames anything over the live
            // corpus, so its `kg_contrib` rows are exactly where they were.
            tracing::warn!(
                "staged corpus swap: could not open or seed the staging corpus for '{}' ({e}) — \
                 reindex will write directly to the live corpus, which keeps any contributed \
                 graph overlay in place",
                index_id.0
            );
            return Ok(None);
        }
        Err(e) => {
            tracing::warn!(
                "staged corpus swap: staging corpus open task panicked for '{}': {e}",
                index_id.0
            );
            return Ok(None);
        }
    };
    // Swap the staging store onto the indexer. The prior live store's `Arc` is
    // dropped here; reads during the reindex are served from the in-memory
    // `chunks` HashMap, so dropping the durable handle does not affect search.
    let mut indexer = handle.indexer.write().await;
    // #12064: a live write finished after the copy began (#839) stops the
    // run with live attached. #10738: otherwise mark the outgoing live corpus
    // so a restart or a re-attach bumps; a failed mark abandons the run too.
    index_identity::mark_before_swap(&indexer, &tmp_path, writes_before, force)?;
    let _prev = indexer.swap_corpus_store(std::sync::Arc::new(staged));
    drop(indexer);
    tracing::info!(
        "staged corpus swap: staging corpus opened for '{}' at {}",
        index_id.0,
        tmp_path.display()
    );
    // #3979: stamp the fresh staging corpus so an interruption from here on is
    // resumable. Written AFTER the carryover copy so the record and the rows it
    // describes land in the same file; `copy_all_from` deliberately does not
    // carry this key over, so it can only ever describe THIS run.
    if let Some(cp) = checkpoint {
        adopt::write_checkpoint(handle, index_id, cp).await;
    }
    Ok(Some(tmp_path))
}

/// The failed-stage reason for a staged swap that did not begin (#12064).
///
/// Why: a run stopped by a live write in the carryover copy is not a copy
/// fault; the status and the stream must say which one happened.
/// Test: `a_write_and_a_delete_in_the_carryover_window_stop_the_run`.
pub(super) fn begin_failure_reason(e: &anyhow::Error) -> &'static str {
    if is_window_stop(e) {
        "a live write landed during the carryover copy — run stopped, live corpus intact, \
         retried by the next reindex"
    } else {
        "carryover copy failed — live corpus intact"
    }
}

/// Whether `e` is the #12064 carryover-window stop.
fn is_window_stop(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.is::<index_identity::CarryoverWindowWrite>())
}

/// Settle the stages of a staged swap that did not begin; returns the reason
/// and whether the failure counts toward quarantine.
///
/// Why: #12064 — a window stop leaves the live corpus attached and intact;
/// failing its lanes reports a healthy index degraded, and counting it lets a
/// busy index be quarantined for a benign race.
/// What: a window stop restores the pre-run stages and does not count; any
/// other error fails semantic and graph and counts, as before.
/// Test: `a_carryover_window_stop_keeps_stages_stamps_and_quarantine`.
pub(super) async fn settle_begin_failure(
    handle: &std::sync::Arc<IndexHandle>,
    e: &anyhow::Error,
    prior: &crate::core::registry::IndexStages,
) -> (&'static str, bool) {
    let reason = begin_failure_reason(e);
    if is_window_stop(e) {
        super::stages::restore_stages(handle, prior).await;
        return (reason, false);
    }
    super::stages::mark_reindex_failed(handle, reason).await;
    (reason, true)
}

/// Proof that a staging corpus was released for promotion with its resume
/// checkpoint already cleared (issue #4721).
///
/// Why: "a promoted corpus never carries an in-progress checkpoint" used to hold
/// only because `commit_staged_corpus_swap` happened to call
/// `clear_checkpoint_before_promote` before `take_corpus_store`. The clear needs
/// the OPEN store, so swapping those two statements — a reorder no compiler,
/// type, or test would object to — turns the clear into a silent no-op and
/// promotes a finished corpus that advertises itself as mid-reindex. Nothing
/// ever cleans that up: the probe only reads `*.tmp` paths.
///
/// What: an opaque token with a private field, so the ONLY way to obtain one is
/// [`release_staging_for_promotion`], which performs the clear and the release
/// in that order and verifies the outcome. `rename_staging_over_live` takes the
/// token by reference, so the rename is unreachable without it. This is the
/// [`crate::service::warm_boot::BoundedRestoreOutcome`] pattern from #4718:
/// remove the call site's opportunity to get the order wrong rather than
/// documenting the right order and hoping.
/// Test: `super::resume_tests::promotion_clears_the_checkpoint_even_when_the_store_was_released_early`.
struct PromotionRelease {
    /// Private: only this module can mint the token.
    _sealed: (),
}

/// Clear the resume checkpoint, then release the staging store, then verify
/// (issue #3979; made unbypassable by #4721).
///
/// Why: promotion is a RENAME, so whatever sits in the staging corpus's `_meta`
/// table becomes live metadata. The clear must happen while the store is still
/// open, and the store must then be released so redb lets go of the file before
/// the rename — two steps whose order is load-bearing in opposite directions.
/// Fusing them into one function that returns the [`PromotionRelease`] the
/// rename requires makes the order structural.
/// What: (1) clears via the installed store when there is one; (2) takes the
/// store out of the indexer, dropping its last `Arc`; (3) when step 1 could not
/// CONFIRM the clear — no store installed (e.g. a #4122 quarantine or a future
/// reorder), a redb error, or a panicked worker — re-opens the now-released
/// staging file and clears it there, which is possible precisely because step 2
/// already ran. A failure of that fallback is logged at ERROR and promotion
/// still proceeds: a stale record in a live corpus is inert (the probe never
/// reads live corpora and `copy_all_from` never copies this key), so refusing to
/// promote would throw away a completed reindex to avoid a cosmetic defect.
/// Test: `super::resume_tests::completed_reindex_leaves_no_checkpoint`,
/// `super::resume_tests::promotion_clears_the_checkpoint_even_when_the_store_was_released_early`.
async fn release_staging_for_promotion(
    handle: &IndexHandle,
    index_id: &IndexId,
    tmp_path: &Path,
) -> PromotionRelease {
    let cleared = clear_checkpoint_before_promote(handle, index_id).await;
    // Drop the staging store's last Arc so redb releases the temp file before
    // the rename.
    let lane = {
        let mut indexer = handle.indexer.write().await;
        let _ = indexer.take_corpus_store();
        indexer.lexical_lane().cloned()
    };
    // #14194: a word-index rebuild may hold the store for one more page.
    CodeIndexer::word_readers_gone(lane, WORD_READERS_WAIT).await;
    // #4721: the clear could not be confirmed through the installed store —
    // do it on the released file instead, so the invariant does not depend on
    // the store still being installed at this point.
    if !cleared {
        clear_checkpoint_on_released_file(tmp_path, index_id).await;
    }
    PromotionRelease { _sealed: () }
}

/// Clear the resume checkpoint through the currently-installed corpus store.
///
/// Why: the fast path of [`release_staging_for_promotion`] — while the store is
/// open, clearing is one redb transaction with no extra file open.
/// What: returns `true` only when the clear was CONFIRMED (a store was installed
/// and `clear_reindex_checkpoint_sync` returned `Ok`). `false` means "not proven
/// cleared", which is what drives the fallback — #4721 made this a `bool`
/// precisely because the old `()` return let an absent store look like success.
/// Test: `super::resume_tests::completed_reindex_leaves_no_checkpoint`.
async fn clear_checkpoint_before_promote(handle: &IndexHandle, index_id: &IndexId) -> bool {
    let corpus = {
        let indexer = handle.indexer.read().await;
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        tracing::debug!(
            "reindex[{}]: no corpus store installed at promote time — clearing the \
             resume checkpoint on the released staging file instead (issue #4721)",
            index_id.0
        );
        return false;
    };
    let res = tokio::task::spawn_blocking(move || corpus.clear_reindex_checkpoint_sync()).await;
    if matches!(res, Ok(Ok(()))) {
        return true;
    }
    tracing::debug!(
        "reindex[{}]: could not clear the resume checkpoint through the installed \
         staging store — retrying on the released file (issue #4721)",
        index_id.0
    );
    false
}

/// Fallback clear: re-open the released staging file and remove the record.
///
/// Why: the last line of defence for the checkpoint-exclusion invariant when the
/// in-store clear could not be confirmed. Safe to open here — and only here —
/// because the caller has already dropped the store's last `Arc`.
/// What: `open_serialized` + `clear_reindex_checkpoint_sync`, dropping the store
/// again immediately so the rename that follows is not blocked. Failure is
/// logged at ERROR (the operator-visible surface) and swallowed.
/// Test: `super::resume_tests::promotion_clears_the_checkpoint_even_when_the_store_was_released_early`.
async fn clear_checkpoint_on_released_file(tmp_path: &Path, index_id: &IndexId) {
    let open_path = tmp_path.to_path_buf();
    let opened = crate::core::corpus::open_serialized(tmp_path, move || {
        crate::core::corpus::CorpusStore::open(&open_path)
            .with_context(|| format!("re-open staging corpus {}", open_path.display()))
    })
    .await;
    let store = match opened {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(
                "reindex[{}]: could not re-open the staging corpus at {} to clear its \
                 resume checkpoint before promotion ({e}) — the promoted corpus will \
                 carry an inert in-progress record (issue #4721)",
                index_id.0,
                tmp_path.display(),
            );
            return;
        }
    };
    let res = tokio::task::spawn_blocking(move || {
        let out = store.clear_reindex_checkpoint_sync();
        drop(store);
        out
    })
    .await;
    if !matches!(res, Ok(Ok(()))) {
        tracing::error!(
            "reindex[{}]: could not clear the resume checkpoint on the released staging \
             corpus at {} — the promoted corpus will carry an inert in-progress record \
             (issue #4721)",
            index_id.0,
            tmp_path.display(),
        );
    }
}

/// Finalize (commit) the atomic corpus swap after a successful reindex
/// (issue #28, Phase 4).
///
/// Why: once the reindex has committed every batch to `index.redb.tmp`, the
/// temp file holds the complete rebuilt corpus. Renaming it over the live
/// `index.redb` makes the swap atomic.
/// What: resolves the live path, calls [`release_staging_for_promotion`] (which
/// clears the resume checkpoint and then takes the staging store out of the
/// indexer, dropping its last `Arc` — redb keeps the file mapped while any
/// handle is alive, so the handle MUST be dropped before the rename), renames
/// `index.redb.tmp` → `index.redb` via [`rename_staging_over_live`], re-opens a
/// `CorpusStore` on the swapped-in file, and installs it on the indexer. A
/// path-resolution failure leaves the staging store attached and logs at
/// `warn`. A rename or re-open failure after the release leaves no corpus
/// attached, so it quarantines the index (#7920) — a botched swap must not
/// crash the daemon, and must not leave the snapshot writers unguarded.
///
/// #7991: before any of that, [`super::live_corpus_lock::acquire_for_promotion`]
/// takes redb's own advisory lock on the live file and holds it across the
/// rename. Without it, a second daemon on a shared filesystem could open the
/// live corpus inside the reindex window and be left reading an unlinked inode.
/// A refusal returns `false` with staging still attached and the checkpoint
/// intact, so nothing is released into a half-promoted state and the live
/// corpus keeps serving. It does NOT survive for the next run to adopt: this
/// process still holds `index.redb.tmp`, so the next run's `probe_resume`
/// (`runner.rs`) hits `DatabaseAlreadyOpen` and `checkpoint::probe_resume`
/// discards the staging file. Detaching it here to make it adoptable would put
/// the index in the no-corpus state the post-release arms quarantine, for a
/// saving the deferral makes visible anyway — the refusal is recorded as
/// `promotion_deferred` and the run's terminal status is
/// `ReindexStatus::PromotionDeferred`, not `Complete`.
///
/// #7004: returns `true` only when the promoted corpus is INSTALLED on the
/// indexer. Every failure arm below returns `false`, which is what gates the
/// force path's warm-state reconciliation — that pass drops warm chunks against
/// the promoted id set, so it must never run on a corpus that was not promoted.
/// Test: `incremental_reindex_no_durable_data_loss` verifies the promoted
/// corpus contains all chunks (changed + unchanged);
/// `super::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file` covers
/// the `true` arm reaching the reconciliation.
pub(super) async fn commit_staged_corpus_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    tmp_path: &Path,
) -> bool {
    // #8438: the live corpus path comes from the registry-named layout.
    let live_path = match crate::service::storage_layout::handle_file(
        handle,
        crate::service::storage_layout::REDB_FILE,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(
                "staged reindex: cannot resolve live corpus path for '{}' ({e:#}) — \
                 staged corpus left at {}",
                index_id.0,
                tmp_path.display()
            );
            return false;
        }
    };
    // #7991: take redb's own advisory lock on the live corpus and HOLD it
    // across the rename, so no opener can arrive on the inode about to be
    // unlinked. Deliberately before the release below: a refusal here leaves
    // staging attached and the checkpoint intact, so the run defers rather than
    // landing in the no-corpus state the post-release arms quarantine.
    // #14194: first let a word-index rebuild go that still reads the old live
    // corpus, or this lock is refused.
    let lane = handle.indexer.read().await.lexical_lane().cloned();
    CodeIndexer::word_readers_gone(lane, WORD_READERS_WAIT).await;
    let Some(live_lock) =
        super::live_corpus_lock::acquire_for_promotion(&live_path, index_id).await
    else {
        // #7991: a refusal that is only a `false` return is invisible — the run
        // still reported Complete and the indexer kept serving staging.
        handle
            .indexer
            .read()
            .await
            .record_promotion_deferred(super::live_corpus_lock::deferral_reason(&live_path));
        return false;
    };
    // #4721: one call performs the checkpoint clear AND the handle release, in
    // the only order in which both can work, and yields the token
    // `rename_staging_over_live` demands. Reordering is not expressible.
    let release = release_staging_for_promotion(handle, index_id, tmp_path).await;
    #[cfg(test)]
    detach_hook::at(&index_id.0, detach_hook::Window::Promotion).await;
    let live = live_path.clone();
    let rename_result = rename_staging_over_live(&release, tmp_path, &live, index_id).await;
    // The descriptor now names the replaced inode; nothing still reads it.
    drop(live_lock);
    // Re-open the swapped-in live corpus, serialized + panic-safe (issue
    // #3659) against any other concurrent opener of this SAME path (e.g. a
    // lazy-load or another handler racing this reindex's swap) — this used
    // to call `CorpusStore::open` directly on a blocking worker with no
    // serialization against the persistence_loader path.
    let reopened: anyhow::Result<crate::core::corpus::CorpusStore> = match rename_result {
        Ok(()) => {
            let live_for_open = live.clone();
            let index_id_for_open = index_id.0.clone();
            crate::core::corpus::open_serialized(&live, move || {
                crate::core::corpus::CorpusStore::open(&live_for_open)
                    .with_context(|| format!("re-open swapped corpus for '{index_id_for_open}'"))
            })
            .await
        }
        Err(e) => Err(e),
    };
    match reopened {
        Ok(store) => {
            let mut indexer = handle.indexer.write().await;
            // #7991: this promotion landed, so any earlier deferral is stale.
            indexer.clear_promotion_deferred();
            indexer.set_corpus_store(std::sync::Arc::new(store));
            drop(indexer);
            // #14528: every staged run swaps, so the text must not say "force".
            tracing::info!(
                "staged reindex: atomically swapped rebuilt corpus into {} for '{}'",
                live_path.display(),
                index_id.0
            );
            true
        }
        Err(e) => {
            // #7920: the staging store was released above; nothing is attached.
            handle.indexer.write().await.quarantine_detached_corpus(
                CorpusOpenFailure::classify(&e),
                &format!("atomic corpus swap failed: {e:#}"),
            );
            false
        }
    }
}

/// Rename the staging corpus over the live one — the promotion itself.
///
/// Why: takes `_release` so it is unreachable without the
/// [`PromotionRelease`] token, i.e. without having cleared the resume checkpoint
/// and released the staging handle first (#4721). The token is the whole point:
/// this signature is what makes "clear, then release, then rename" a property of
/// the types rather than of the order statements happen to appear in.
/// What: `std::fs::rename` on a blocking worker (filesystem sync call), with a
/// panicked worker rendered as an `Err` rather than a lost result.
/// Test: `super::resume_tests::completed_reindex_leaves_no_checkpoint`;
/// `super::live_corpus_lock_tests::a_rename_failure_quarantines_and_is_not_reported_as_a_deferral`
/// covers the error arm.
async fn rename_staging_over_live(
    _release: &PromotionRelease,
    tmp_path: &Path,
    live_path: &Path,
    index_id: &IndexId,
) -> anyhow::Result<()> {
    let tmp = tmp_path.to_path_buf();
    let live = live_path.to_path_buf();
    let index_id_inner = index_id.0.clone();
    let index_id_for_msg = index_id_inner.clone();
    tokio::task::spawn_blocking(move || {
        std::fs::rename(&tmp, &live).with_context(|| {
            format!(
                "atomic-swap rename {} -> {} for '{index_id_for_msg}'",
                tmp.display(),
                live.display()
            )
        })
    })
    .await
    .unwrap_or_else(|join_err| {
        Err(anyhow::anyhow!(
            "atomic-swap rename task panicked for '{index_id_inner}': {join_err}"
        ))
    })
}

/// Discard the staging corpus after an aborted / failed reindex
/// (issue #28, Phase 4).
///
/// Why: if the reindex aborts (memory limit) or fails, the partially-written
/// `index.redb.tmp` must not survive — leaving multi-GB stale temp files
/// on disk between reindexes wastes space. The live `index.redb` is untouched
/// by an aborted reindex, so reverting just means deleting the temp and
/// re-opening the original live store.
/// What: takes the staging store out of the indexer, drops its `Arc`, clears
/// the in-process file hashes (#13888), deletes `index.redb.tmp`, then re-opens and re-installs the live `index.redb` store
/// so the indexer's durable corpus points back at the untouched original.
/// The in-memory corpus caches are replaced in the same step (#13894).
/// When the live path is unresolvable or the re-open fails, no corpus is
/// attached, so the index is quarantined (#7920).
/// Test: `incremental_reindex_carryover_failure_aborts`,
/// `a_rollback_empties_the_hash_cache`,
/// `shutdown_flush_after_failed_reattach_leaves_chunks_json_byte_identical`.
pub(super) async fn abort_staged_corpus_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    tmp_path: &Path,
) {
    // #8438: the layout is read under the same write guard that detaches the
    // staging store, then the live path is resolved from it.
    let (layout, lane) = {
        let mut indexer = handle.indexer.write().await;
        let _ = indexer.take_corpus_store();
        // #13888: the cached hashes may name chunks only staging held. Cleared
        // with the detach, before any step that can fail. A put records its
        // hash under the read guard of its commit, so either it is in the cache
        // by now, or that commit comes after this and is refused until a corpus
        // is attached. The insert itself is never refused. A rescan caches no
        // hash while a corpus is attached (#14269). The run's own batches
        // record before the run rolls back.
        super::hash::hashes_for(index_id).clear();
        (indexer.storage_layout(), indexer.lexical_lane().cloned())
    };
    CodeIndexer::word_readers_gone(lane, WORD_READERS_WAIT).await; // #14194
    #[cfg(test)]
    detach_hook::at(&index_id.0, detach_hook::Window::Abort).await;
    let live_path = layout.file(
        &index_id.0,
        &handle.root_path,
        crate::service::storage_layout::REDB_FILE,
    );
    let tmp = tmp_path.to_path_buf();
    let index_id_inner = index_id.0.clone();

    // Delete the staging tmp on a blocking worker (filesystem sync call).
    {
        let tmp = tmp.clone();
        let index_id_for_msg = index_id_inner.clone();
        let removed = tokio::task::spawn_blocking(move || match std::fs::remove_file(&tmp) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        })
        .await;
        match removed {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(
                "staged reindex: could not delete staging corpus {} for '{index_id_for_msg}': {e}",
                tmp_path.display()
            ),
            Err(join_err) => tracing::warn!(
                "staged reindex: staging-corpus delete task panicked for '{index_id_for_msg}': \
                 {join_err}"
            ),
        }
    }

    // Re-open the live corpus, serialized + panic-safe (issue #3659) against
    // any other concurrent opener of this SAME path — this used to call
    // `CorpusStore::open` directly on a blocking worker with no
    // serialization against the persistence_loader path.
    let restored: anyhow::Result<Option<crate::core::corpus::CorpusStore>> = match live_path {
        Ok(live) => {
            let live_for_open = live.clone();
            let index_id_for_open = index_id_inner.clone();
            crate::core::corpus::open_serialized(&live, move || {
                crate::core::corpus::CorpusStore::open(&live_for_open).with_context(|| {
                    format!("re-open live corpus for '{index_id_for_open}' after abort")
                })
            })
            .await
            .map(Some)
        }
        Err(e) => {
            tracing::warn!(
                "staged reindex: cannot resolve live corpus path for '{index_id_inner}' \
                 ({e}) — index left without a durable corpus until next restart"
            );
            Ok(None)
        }
    };
    match restored {
        Ok(Some(store)) => {
            let mut indexer = handle.indexer.write().await;
            // #13894: the caches hold the discarded run's chunks; replaced
            // under this guard, and freed after it.
            let retired = indexer.reattach_after_rollback(std::sync::Arc::new(store));
            drop(indexer);
            drop(retired);
            tracing::warn!(
                "staged reindex: aborted — discarded staging corpus and restored the \
                 original durable corpus for '{}'",
                index_id.0
            );
        }
        // #7920: the staging store was taken above and nothing is attached.
        Ok(None) => handle.indexer.write().await.quarantine_detached_corpus(
            CorpusOpenFailure::Unclassified,
            "the live corpus path is unresolvable",
        ),
        Err(e) => handle.indexer.write().await.quarantine_detached_corpus(
            CorpusOpenFailure::classify(&e),
            &format!("could not restore the original corpus after abort: {e:#}"),
        ),
    }
}

#[cfg(test)]
#[path = "corpus_swap_schema_tests.rs"]
mod schema_tests;

#[cfg(test)]
#[path = "detached_corpus_7920_tests.rs"]
mod detached_corpus_7920_tests;
