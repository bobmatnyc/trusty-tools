//! Post-loop teardown helpers for `finish_reindex`.
//!
//! Why: extracted from `finish.rs` (this repo's 500-SLOC production cap) to
//! keep `finish_reindex` itself in one file while the swap-resolution and
//! poller-teardown steps it calls live in another. Splits along the same
//! seam `finish.rs`'s own module doc already describes: prune → swap commit
//! → KG rebuild → poller teardown → terminal event.
//!
//! What: `stop_pollers` (RSS poller shutdown), `resolve_corpus_swap` /
//! `resolve_hnsw_swap` (staged-write commit-or-rollback, issues #603 / #3970),
//! and `rebuild_kg` (Phase 3 symbol-graph rebuild). All four are called from
//! exactly one place, `finish::finish_reindex`.
//!
//! Test: covered by `reindex_walks_directory_and_emits_events` (primary
//! integration test) and the swap-specific unit tests in `corpus_swap.rs` /
//! `hnsw_swap.rs`.

use crate::core::registry::{IndexHandle, IndexId};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;

use super::completion::{rebuild_symbol_graph_for_reindex, KgRebuildOutcome};
use super::corpus_swap::{abort_staged_corpus_swap, commit_staged_corpus_swap};
use super::hnsw_swap::{abort_staged_hnsw_swap, commit_staged_hnsw_swap, HnswSwapPaths};
use super::pollers::PollerStop;
use super::progress::ReindexProgress;
use super::stages::{mark_graph_failed, mark_graph_ready};
use super::staging;
use super::validate;

/// Stop both RSS pollers and await their join handles.
///
/// Why: the same teardown sequence is needed on two code paths (hard failure
/// exit and the normal success path). Extracted to avoid duplication. #5047:
/// this used to cost 584–952ms per reindex, from two compounding waits — a
/// parked poller could not see its stop flag until its tick expired, and the
/// sidecar poller was not even told to stop until the daemon poller had joined,
/// so the two shutdowns ran back to back instead of together.
/// What: signals BOTH pollers first (so their shutdowns overlap), then awaits
/// both join handles. `PollerStop::signal` wakes a parked poller immediately, so
/// each join costs one final loop iteration rather than the rest of a tick. The
/// pollers do no work between the signal and their exit — they re-check the flag
/// at the top of the loop and break before sampling — so nothing is skipped;
/// `finish_reindex` takes its own synchronous post-teardown RSS sample for both
/// peaks either way. No-ops for `None` handles.
/// Test: the two halves are pinned separately in `pollers_tests.rs` —
/// `stop_pollers_returns_without_waiting_out_the_tick` for the wakeup,
/// `stop_pollers_signals_both_before_awaiting_either` for the signal-both-first
/// order (which is too cheap, ~100µs, for any wall-clock assertion to catch).
/// `stop_pollers_still_joins_both_pollers` covers completeness. Plus every
/// `finish_reindex` code path.
pub(super) async fn stop_pollers(
    poller_stop: Arc<PollerStop>,
    poller_handle: tokio::task::JoinHandle<()>,
    embedderd_stop: Option<Arc<PollerStop>>,
    embedderd_handle: Option<tokio::task::JoinHandle<()>>,
) {
    // #5047: signal both before awaiting either — serial signalling made the
    // sidecar poller's tick wait strictly additive to the daemon poller's.
    poller_stop.signal();
    if let Some(stop) = embedderd_stop.as_ref() {
        stop.signal();
    }
    let _ = poller_handle.await;
    if let Some(h) = embedderd_handle {
        let _ = h.await;
    }
}

/// Resolve the atomic corpus swap: commit, rollback, or write indexed_root only.
///
/// Why: extracted from `finish_reindex` to keep line count manageable.
/// What: if `corpus_swap_tmp` is `Some`, commits or aborts the staged swap;
/// otherwise writes `indexed_root` when the reindex succeeded without staging.
/// A CONFIRMED force promotion is followed by the #7004 warm-state
/// reconciliation — the force path skips the prune pass, so this is the only
/// place obsolete warm chunks are dropped. Incremental runs are unchanged:
/// their prune pass already removed deleted files from every store.
/// #7991: returns `true` when the promotion gate REFUSED — every stage
/// succeeded but the live corpus is held, so the run's staged work was
/// discarded and `finish_reindex` must report `PromotionDeferred` rather than
/// `Complete`. Distinguished from the other `promoted == false` arms by the
/// deferral record the gate writes, so a path-resolution or rename/re-open
/// failure does not borrow this status. Quarantine does NOT cover those arms
/// here: it makes them visible on `GET /indexes/:id/status` and `search_health`
/// and says nothing about the run's terminal status, which is why
/// `finish_reindex` re-reads `is_write_quarantined` after this call and routes
/// both through `finish::settled_promotion_status` (#7920).
/// Test: `reindex_walks_directory_and_emits_events` exercises the commit path;
/// `super::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file` covers
/// the reconciliation;
/// `super::live_corpus_lock_tests::a_deferred_promotion_is_reported_in_status_and_is_not_complete`
/// covers the refusal and
/// `super::live_corpus_lock_tests::a_rename_failure_quarantines_and_is_not_reported_as_a_deferral`
/// covers the rename arm that must NOT borrow that status.
/// #10738: a rollback, a memory abort and a promotion that did not land each
/// raise the index generation, since puts taken during the run are gone from
/// the corpus a restart attaches; `a_rollback_that_discards_a_put_raises_the_generation`
/// and `a_deferred_promotion_raises_the_generation` cover them.
// #7004 pushed this to 8 parameters; `rebuild_kg` below carries the same allow.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_corpus_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    canonical_root: &Path,
    corpus_swap_tmp: Option<&Path>,
    staging_resolution: &staging::StagingResolution,
    reindex_outcome: &validate::ReindexOutcome,
    memory_aborted: bool,
    force: bool,
) -> bool {
    let mut promotion_deferred = false;
    if let Some(tmp_path) = corpus_swap_tmp {
        if staging_resolution.is_commit() {
            let promoted = commit_staged_corpus_swap(handle, index_id, tmp_path).await;
            // #7991: `promoted == false` covers several arms; only the gate's
            // refusal records a deferral, and only that one must change the
            // run's terminal status.
            promotion_deferred =
                !promoted && handle.indexer.read().await.promotion_deferred().is_some();
            if !promoted {
                // #10738: staging stays attached (deferral, unresolvable path) or
                // nothing is; either way the corpus a restart attaches lacks the
                // puts this run took, and its stamp still matches. No stamp here:
                // the restart's attach sees the mismatch and bumps again.
                crate::service::index_identity::bump_with_pending(
                    &index_id.0,
                    None,
                    "promotion_not_landed",
                );
            }
            // #7004: force stages an EMPTY corpus and skips the prune pass, so
            // the warm map, BM25 and vector store still hold the rebuild's
            // obsolete chunks.
            if force && promoted {
                // #10738: the promoted corpus started empty; raise the generation
                // before the warm reconcile drops the obsolete chunks.
                // #10738: pending marker in the promoted corpus first.
                let corpus = handle.indexer.read().await.corpus_store();
                crate::service::index_identity::bump_with_pending(
                    &index_id.0,
                    corpus.as_deref(),
                    "force_promotion",
                );
                super::prune::reconcile_warm_state_to_promoted_corpus(handle, index_id).await;
            }
            // #9169: only a promoted corpus records a reindex commit.
            if promoted {
                stamp_reindex_commit(handle, index_id).await;
            }
            if let Err(e) = handle.write_indexed_root(canonical_root).await {
                tracing::warn!(
                    "reindex[{}]: failed to persist indexed_root {} ({e}) — \
                     a future root-move may not re-relativize paths",
                    index_id.0,
                    canonical_root.display(),
                );
            }
        } else {
            let reason = match staging_resolution {
                staging::StagingResolution::Rollback { reason } => Some(reason.as_str()),
                staging::StagingResolution::Commit => None,
            };
            rollback_staged_corpus_swap(handle, index_id, tmp_path, reason).await;
        }
    } else if reindex_outcome.is_ready() && !memory_aborted {
        if let Err(e) = handle.write_indexed_root(canonical_root).await {
            tracing::debug!(
                "reindex[{}]: indexed_root not persisted (no durable corpus): {e}",
                index_id.0,
            );
        }
        // #9169: the direct-write path committed into the live corpus itself.
        stamp_reindex_commit(handle, index_id).await;
    }
    promotion_deferred
}

/// Discard a staged corpus, re-attach live, and raise the generation.
///
/// Why: the one rollback path, shared by `resolve_corpus_swap` and by the
/// termination guard of a staged run that died mid-run (#10738). The
/// discarded staging corpus held every put this run took, and the
/// re-attached live corpus still carries the stored stamp, so its attach
/// does not bump.
/// What: logs `reason` when given, runs `abort_staged_corpus_swap` (which
/// quarantines when live cannot be reopened), then bumps the generation with
/// the pending marker in the attached corpus first. Returns whether the bump
/// succeeded.
/// Test: `a_rollback_that_discards_a_put_raises_the_generation`,
/// `a_staged_run_dropped_mid_batch_refuses_or_rolls_back`,
/// `a_dropped_runs_rollback_whose_bump_fails_keeps_refusing_puts`.
pub(super) async fn rollback_staged_corpus_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    tmp_path: &Path,
    reason: Option<&str>,
) -> bool {
    if let Some(reason) = reason {
        tracing::warn!(
            "reindex[{}]: rolling back staged corpus — {reason}",
            index_id.0,
        );
    }
    abort_staged_corpus_swap(handle, index_id, tmp_path).await;
    let corpus = handle.indexer.read().await.corpus_store();
    crate::service::index_identity::bump_with_pending(
        &index_id.0,
        corpus.as_deref(),
        "staged_corpus_discarded",
    )
}

/// Record in the live corpus that a reindex just committed it (#9169).
///
/// Why: `search.project.resolve` picks a repo's most recently indexed index,
/// and the `index.redb` mtime moves whenever redb opens the file, so a load
/// looked like a reindex. This stamp moves only on a committed write: here
/// for a full reindex, and through `CodeIndexer::record_incremental_commit`
/// for any committed incremental write or delete (#9230). It is not
/// `PersistedIndex::last_indexed_unix`, which reconcile reads (#4391).
/// What: writes the current unix time into the handle's corpus `_meta` on a
/// blocking worker. A handle with no durable corpus is a no-op; a write
/// failure is logged and leaves the previous stamp, so the resolver falls
/// back to that stamp or to the mtime.
/// Test: `reindex_stamp_tests::a_committed_reindex_stamps_the_corpus_and_a_reload_does_not`,
/// `reindex_stamp_tests::the_direct_write_path_stamps_the_live_corpus`.
pub(super) async fn stamp_reindex_commit(handle: &IndexHandle, index_id: &IndexId) {
    let Some(corpus) = handle.indexer.read().await.corpus_store() else {
        return;
    };
    // #9230: shared with the incremental stamp; a pre-epoch clock no longer stamps 0.
    let written = tokio::task::spawn_blocking(move || corpus.write_reindexed_now_sync()).await;
    match written {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("reindex[{}]: reindex stamp not written: {e:#}", index_id.0),
        Err(e) => tracing::warn!("reindex[{}]: reindex stamp task failed: {e}", index_id.0),
    }
}

/// Resolve the staged HNSW swap: commit or roll back (issue #3970).
///
/// Why: extracted so `finish_reindex` stays readable — mirrors
/// `resolve_corpus_swap`, reusing the SAME `staging_resolution` the corpus
/// swap already computed (a `Ready` outcome with no memory-abort commits,
/// anything else rolls back). No-op when `hnsw_swap_paths` is `None` (staging
/// was never begun, e.g. an unresolvable path at reindex start) — the caller
/// already fell back to the old detached forced-save-to-live in that case.
/// What: `Commit` publishes the staged snapshot atomically to the live path;
/// `Rollback` discards the staged snapshot and leaves the live one untouched.
/// Test: `hnsw_swap::tests::commit_staged_hnsw_swap_publishes_final_state`,
/// `hnsw_swap::tests::abort_staged_hnsw_swap_leaves_live_untouched_and_cleans_staging`.
pub(super) async fn resolve_hnsw_swap(
    handle: &IndexHandle,
    index_id: &IndexId,
    hnsw_swap_paths: Option<&HnswSwapPaths>,
    staging_resolution: &staging::StagingResolution,
) {
    let Some(paths) = hnsw_swap_paths else {
        return;
    };
    if staging_resolution.is_commit() {
        commit_staged_hnsw_swap(handle, index_id, paths).await;
    } else {
        if let staging::StagingResolution::Rollback { reason } = staging_resolution {
            tracing::warn!(
                "reindex[{}]: rolling back staged HNSW snapshot — {reason}",
                index_id.0,
            );
        }
        abort_staged_hnsw_swap(handle, index_id, paths).await;
    }
}

/// Run Phase 3: rebuild the symbol graph and flip the graph stage to Ready.
///
/// Why: extracted from `finish_reindex` to reduce function length.
/// What: emits `kg_start` / `kg_complete` SSE events; reloads evicted corpus
/// caches; rebuilds the KG; flips the graph stage. Returns the
/// `KgRebuildOutcome` for logging.
/// Test: `reindex_walks_directory_and_emits_events` exercises KG rebuild,
/// `a_memory_stop_over_a_slow_reload_leaves_the_graph_ready` the reload.
#[allow(clippy::too_many_arguments)]
pub(super) async fn rebuild_kg(
    handle: &Arc<IndexHandle>,
    progress: &Arc<ReindexProgress>,
    index_id: &IndexId,
    peak_rss_atomic: &Arc<AtomicU64>,
    mem_limit: Option<u64>,
    mem_limit_hit: bool,
    mem_abort: &Arc<AtomicBool>,
) -> KgRebuildOutcome {
    if handle.skip_kg {
        tracing::info!(
            "reindex[{}]: KG construction skipped (skip_kg=true)",
            index_id.0,
        );
        return KgRebuildOutcome {
            symbol_count: 0,
            edge_count: 0,
            kg_ms: 0,
            kg_skipped: true,
            contrib_merge_error: None,
        };
    }

    // Emit `kg_start` so the CLI activates the KG progress bar (issue #401).
    progress
        .push(serde_json::json!({
            "event": "kg_start",
            "index_id": index_id.0,
        }))
        .await;

    // #13894: a rollback leaves the caches evicted, and the rebuild waits only a
    // query's budget for their reload before it defers, which no later pass
    // short of a reindex makes good. Wait the reload out here, with no lock held.
    if let Err(e) = crate::core::indexer::warm_corpus(&handle.indexer).await {
        tracing::warn!("reindex[{}]: caches not reloaded: {e}", index_id.0);
    }
    let outcome = rebuild_symbol_graph_for_reindex(handle).await;

    // Issue #401: emit `kg_complete` with timing + graph stats.
    progress
        .push(serde_json::json!({
            "event": "kg_complete",
            "index_id": index_id.0,
            "kg_ms": outcome.kg_ms,
            "symbol_count": outcome.symbol_count,
            "edge_count": outcome.edge_count,
            // #5505: set ⇒ the counts above are the PREVIOUS graph's.
            "contrib_merge_error": outcome.contrib_merge_error,
        }))
        .await;

    // #5505: a rebuild that installed no graph did not make this index's graph
    // lane current — flipping it to Ready would report a stale graph as this
    // reindex's product. Fail the stage with the reason instead.
    match &outcome.contrib_merge_error {
        None => mark_graph_ready(handle).await,
        Some(reason) => {
            tracing::error!(
                "reindex[{}]: graph stage NOT ready — contributed overlay not merged \
                 ({reason}); the serving graph is the one from before this reindex",
                index_id.0,
            );
            mark_graph_failed(handle, reason).await;
        }
    }
    if mem_limit_hit || mem_abort.load(AtomicOrdering::Acquire) {
        tracing::warn!(
            "reindex: memory limit was breached during batch processing for \
             index {} (peak_rss={}MB, limit={:?}MB) — KG was still rebuilt \
             (symbols={}, edges={}) because graph construction is bounded by \
             TRUSTY_MAX_KG_NODES and independent of the embedding spike",
            index_id.0,
            peak_rss_atomic.load(AtomicOrdering::Acquire),
            mem_limit,
            outcome.symbol_count,
            outcome.edge_count,
        );
    }
    outcome
}
