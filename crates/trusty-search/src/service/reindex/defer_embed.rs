//! Deferred-embedding background pass for issue #923 (DEFER-EMBED).
//!
//! Why: the fast pass (C1) stores all chunks in BM25 + redb without embedding
//! them so the index is searchable lexically within seconds. This module
//! provides the C2 catch-up job that embeds all corpus chunks and upserts the
//! resulting vectors into HNSW, then marks the semantic stage `Ready` (or
//! `Failed` on error, so /indexes/:id/status exposes the failure — issue #928).
//!
//! What: `spawn_deferred_embed_pass` is the post-reindex entry point
//! (acquires the background semaphore, then delegates); `run_embed_catch_up`
//! (issue #2984 Phase 1) is the reusable core, callable directly by a caller
//! that already holds a concurrency permit — e.g. the runtime vector
//! component re-enable path in `service::server::components`.
//! 1. Acquires the background reindex semaphore (serialises against concurrent
//!    reindexes on the same handle) — `spawn_deferred_embed_pass` only.
//! 2. Per wave, loads the owed chunks under the indexer's READ lock, embeds
//!    with NO indexer lock held, then commits under a fresh READ lock (#8600),
//!    checkpointing the vectors on a cadence (#10294).
//! 3. On success: the final checkpoint is written; marks semantic `Ready`.
//! 4. On failure: marks semantic `Failed` with the error reason (issue #928).
//!
//! Test: `deferred_embed_pass_marks_semantic_ready_and_is_idempotent` and
//! `failing_deferred_embed_pass_marks_semantic_failed` in
//! `service::reindex::defer_embed::tests`.

use super::defer_embed_queue;
use super::progress::ReindexProgress;
use super::stages::now_rfc3339;
use crate::core::registry::{IndexHandle, StageState, StageStatus};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Spawn the C2 deferred-embed background pass (issue #923).
///
/// Why: the fast pass (C1) stored all chunks in BM25 + redb without embedding
/// them so the index was searchable lexically within seconds. This function
/// enqueues the catch-up job that embeds all corpus chunks and upserts the
/// resulting vectors into HNSW, then marks the semantic stage `Ready`.
///
/// What: pushes the job onto the size-ordered catch-up queue (issue #3748
/// slice A — see `defer_embed_queue` module docs), which acquires the
/// background reindex semaphore (one permit, so the embed pass never races a
/// concurrent reindex) before delegating to [`run_embed_catch_up`] for the
/// actual embed/commit/mark-ready work. `total_chunks` is the size-ordering
/// key; callers read it from the same indexer read-lock they already hold
/// right before calling this (see `finish::finish_reindex`).
///
/// Test: `deferred_embed_pass_marks_semantic_ready_and_is_idempotent` and
/// `failing_deferred_embed_pass_marks_semantic_failed` in this module's
/// tests; queue ordering is covered in `defer_embed_queue`'s tests.
pub(crate) fn spawn_deferred_embed_pass(
    handle: Arc<IndexHandle>,
    progress: Arc<ReindexProgress>,
    total_chunks: usize,
) {
    defer_embed_queue::enqueue(handle, progress, total_chunks);
}

/// Embed every un-embedded corpus chunk and mark the semantic stage
/// `Ready`/`Failed` — the reusable core of the C2 deferred-embed pass (issue
/// #923), generalised for issue #2984 Phase 1's runtime vector re-enable
/// catch-up.
///
/// Why: [`spawn_deferred_embed_pass`] (the post-reindex deferred-embed job)
/// and the `PATCH /indexes/:id/config { vector: true }` runtime catch-up
/// (issue #2984 Phase 1, `service::server::components`) both need the
/// identical "embed all corpus chunks, upsert HNSW, mark semantic
/// Ready/Failed" behaviour. Extracting it here means both callers share one
/// implementation instead of drifting. Callers are responsible for their own
/// concurrency guard — this function does NOT acquire the background
/// semaphore itself, so a caller that already holds a permit (the runtime
/// toggle path) can call this directly without a nested-acquire deadlock.
/// What: per wave, loads under the indexer READ lock, embeds with no indexer
/// lock held, commits under a fresh READ lock (#8600) and checkpoints on a
/// cadence (#10294), then marks semantic `Ready` (or `Failed` when embedding
/// or a checkpoint errors, issue #928).
/// Idempotent: re-running after a partial failure re-embeds all not-yet-embedded
/// chunks (HNSW upsert is idempotent).
/// Test: `deferred_embed_pass_marks_semantic_ready_and_is_idempotent` and
/// `failing_deferred_embed_pass_marks_semantic_failed` (via
/// `spawn_deferred_embed_pass`, which is a thin wrapper over this function).
pub(crate) async fn run_embed_catch_up(handle: Arc<IndexHandle>, progress: Arc<ReindexProgress>) {
    let index_id = handle.id.clone();
    // #8600: a pass that reaches its turn after shutdown began must not start.
    // The stage and the durable pending marker are left as they are, so the
    // next boot re-arms the work instead of this process opening new writes.
    if handle.embedding_pause.is_drained() {
        tracing::info!(
            "deferred_embed[{}]: daemon is shutting down — not starting (#8600)",
            index_id.0
        );
        return;
    }
    let total_chunks = {
        let indexer = handle.indexer.read().await;
        indexer.chunk_count()
    };

    tracing::info!(
        "deferred_embed[{}]: starting background embed pass ({} chunks)",
        index_id.0,
        total_chunks,
    );

    // Issue #929: populate total + embedded=0 before embedding starts so
    // `GET /indexes/:id/status` shows real N/total progress rather than 0/0.
    {
        let mut stages = handle.stages.write().await;
        stages.semantic.started_at = Some(now_rfc3339());
        stages.semantic.total = Some(total_chunks);
        stages.semantic.embedded = Some(0);
    }

    // Emit an SSE event so observers (UI, CLI `--watch`) know embedding
    // has started. This fires on the progress handle after the fast-pass
    // `complete` event, so late SSE subscribers may see it.
    progress
        .push(serde_json::json!({
            "event": "embed_start",
            "index_id": index_id.0,
            "total_chunks": total_chunks,
        }))
        .await;

    // Issue #929: wire a per-wave progress channel so the stage counter
    // advances in real time while embedding is in progress.
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel::<(usize, u64)>();
    let embedded_counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&embedded_counter);
    let stages_clone = Arc::clone(&handle.stages);
    // Spawn a task that drains wave notifications and updates stages.semantic.embedded.
    let progress_updater = tokio::spawn(async move {
        while let Some((wave_chunks, _ms)) = progress_rx.recv().await {
            let n = counter_clone.fetch_add(wave_chunks, Ordering::AcqRel) + wave_chunks;
            let mut stages = stages_clone.write().await;
            stages.semantic.embedded = Some(n);
        }
    });

    // #8600: the indexer read guard is held to plan, load and commit each
    // wave, never across embedding — a writer queued behind a long-held guard
    // blocked every later reader, `GET /indexes/{id}/status` included. The
    // per-index permit and the teardown read-guard still exclude a reindex and
    // a DELETE. #6524: the pass stops at the next wave boundary while
    // embedding is paused; it does not park here, since this task holds the
    // one background permit. #10294: each wave is committed before the next
    // starts and the vectors are checkpointed on a cadence and on every exit;
    // a stall still comes back as the `Err` that settles `Failed` below.
    let result = crate::core::indexer::run_deferred_embed(
        || handle.indexer.read(),
        Some(&progress_tx),
        Some(&handle.embedding_pause),
    )
    .await;
    // Drop the sender so the updater task's recv loop terminates.
    drop(progress_tx);
    // Wait for the updater to finish processing any buffered notifications.
    let _ = progress_updater.await;

    match result {
        // #6524: an operator pause stopped the pass. The embedded prefix is
        // already committed, so nothing is lost; what must NOT happen is
        // settling the stage. Leaving `semantic` `InProgress` and KEEPING the
        // durable pending marker is the same rule the `Failed` arm below
        // follows for the same reason — the chunks really are still
        // un-embedded, and the marker is the only thing that survives a restart
        // to re-arm the pass. Re-queueing puts the job back in front of the
        // queue's own pause gate, which is where it parks (holding no permits)
        // until the operator resumes.
        Ok(outcome) if outcome.paused => {
            // #10294: the pass checkpointed its waves before it returned.
            let embedded = outcome.embedded;
            {
                let mut stages = handle.stages.write().await;
                stages.semantic.embedded = Some(embedded);
            }
            tracing::info!(
                "deferred_embed[{}]: paused after {embedded} chunks — re-queued; \
                 semantic stays in_progress and the pending marker is kept",
                index_id.0,
            );
            progress
                .push(serde_json::json!({
                    "event": "embed_paused",
                    "index_id": index_id.0,
                    "embedded": embedded,
                }))
                .await;
            // #8600: a drain stops the pass the same way a pause does, but
            // nothing will resume it in this process. Re-queueing would hand the
            // queue a job that holds this handle — and its corpus — open through
            // shutdown; the kept marker re-arms it on the next boot instead.
            if handle.embedding_pause.is_drained() {
                return;
            }
            let pending = handle.indexer.read().await.pending_embed_count().await;
            spawn_deferred_embed_pass(handle, progress, pending);
        }
        Ok(outcome) => {
            // #10294: the pass wrote the HNSW snapshot before it returned, so
            // the vectors survive a restart even if no later reindex runs.
            let (embedded, total) = (outcome.embedded, outcome.total);
            // Mark the semantic stage Ready — the full HNSW lane is now
            // queryable. We write the stage directly (not via
            // `mark_semantic_ready_graph_in_progress`) because the graph
            // stage is already Ready from the fast-pass KG rebuild; we
            // must not flip it back to InProgress.
            //
            // Issue #2984 Phase 1 MEDIUM finding 4: a `PATCH { vector: false }`
            // that lands WHILE this pass is still in flight writes
            // `stages.semantic = Skipped` synchronously
            // (`components::apply_component_transition`). `IndexHandle` is
            // rebuilt-and-re-registered on every PATCH, so this task's own
            // `handle.skip_vector` is a stale per-`Arc`-snapshot bool that
            // can never observe that later toggle — but `stages` IS the one
            // piece of handle state preserved verbatim (`Arc::clone`, never
            // replaced) across every rebuild. Checking `stages.semantic.status`
            // under the SAME write lock the `Ready` write uses makes
            // disable-wins-over-a-racing-embed-pass airtight.
            // Issue #4707: same honesty gate the fast pass applies — a pass
            // that finishes with the live store still empty must publish
            // `Failed`, not `Ready`. Gathered before the stages write lock so
            // the indexer lock is never nested inside it.
            use crate::service::vector_gap::{gap_after_embed_pass, PassCoverage};
            let coverage = match super::stages::semantic_health_reason(&handle).await {
                Some(reason) => PassCoverage::Short(reason),
                // #8884: a pass that left corpus chunks without a vector is not `Ready`.
                None => gap_after_embed_pass(&handle, &outcome.rejected).await,
            };
            // #4390: clear the durable pending marker only when this pass
            // reached a state that owes no further work — `Ready` (the vectors
            // are committed and snapshotted) or `Skipped` (the vector lane was
            // disabled mid-pass, so the work is owed to nobody). A `Failed`
            // outcome deliberately KEEPS the marker: the chunks really are
            // still un-embedded, warm boot re-derives `semantic` from the
            // on-disk snapshot and would report `Ready` again on the next boot,
            // so the marker is the only thing that survives to re-arm the pass.
            let mut settled = false;
            {
                let mut stages = handle.stages.write().await;
                if stages.semantic.status == StageStatus::Skipped {
                    settled = true;
                    tracing::info!(
                        "deferred_embed[{}]: vector disabled mid-pass — leaving semantic \
                         Skipped ({embedded}/{total} chunks embedded but not published as \
                         Ready, issue #2984 Phase 1 finding 4)",
                        index_id.0,
                    );
                } else {
                    match coverage {
                        PassCoverage::Short(reason) => {
                            // #14094: this line names the final state; the Ready
                            // line below used to print before the check.
                            tracing::error!(
                                "deferred_embed[{}]: marking semantic Failed — {reason}",
                                index_id.0
                            );
                            stages.semantic = StageState::failed(&reason);
                        }
                        PassCoverage::Covered { rejected } => {
                            if rejected > 0 {
                                // #8884: named on the stage, never a gap (#764).
                                tracing::warn!(
                                    "deferred_embed[{}]: {rejected} chunk(s) have no vector: \
                                     the store refused their NaN or all-zero embedding",
                                    index_id.0,
                                );
                            }
                            stages.semantic.status = StageStatus::Ready;
                            stages.semantic.completed_at = Some(now_rfc3339());
                            stages.semantic.embedded = Some(embedded);
                            stages.semantic.total = Some(total);
                            stages.semantic.vectors_rejected = (rejected > 0).then_some(rejected);
                            settled = true;
                            // #14094: printed only once the stage is Ready.
                            tracing::info!(
                                "deferred_embed[{}]: embedded {}/{} chunks — marking semantic \
                                 Ready",
                                index_id.0,
                                embedded,
                                total,
                            );
                        }
                    }
                }
            }
            if settled {
                crate::service::boot_markers::persist_deferred_embed_pending(&index_id.0, false);
            }
            progress
                .push(serde_json::json!({
                    "event": "embed_complete",
                    "index_id": index_id.0,
                    "embedded": embedded,
                    "total": total,
                }))
                .await;
        }
        Err(e) => {
            let reason = format!("{e:#}");
            tracing::error!(
                "deferred_embed[{}]: embed pass failed — {reason}",
                index_id.0,
            );
            // Issue #928: mark semantic stage as Failed so the /status
            // endpoint exposes the failure. Without this, the stage stays
            // in whatever pre-Ready state it was in (Pending or InProgress)
            // and operators polling /indexes/:id/status cannot tell that
            // embedding failed — it silently looks like "still embedding".
            {
                let mut stages = handle.stages.write().await;
                stages.semantic = StageState::failed(reason.clone());
            }
            progress
                .push(serde_json::json!({
                    "event": "embed_error",
                    "index_id": index_id.0,
                    "message": reason,
                }))
                .await;
            // Issue #929: semantic.total was pre-seeded before embedding;
            // the Failed state replaces it (StageState::failed clears it).
            // #4390: the pending marker is deliberately left SET here — the
            // chunks are still un-embedded, and `Failed` does not survive a
            // restart (warm boot re-derives the stage from the on-disk HNSW
            // snapshot), so the marker is what re-arms the pass on the next
            // boot instead of leaving the index silently short its vectors.
            // #14094: a gap backfill (`vector_gap`) starts with no marker, so
            // vectors no snapshot holds set it here.
            if handle.indexer.read().await.embed_unsaved() {
                crate::service::boot_markers::persist_deferred_embed_pending(&index_id.0, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{indexer::CodeIndexer, registry::IndexId};
    use crate::service::reindex::{deferred_embed_queue_depth, ReindexProgress};
    use std::sync::Arc;

    /// Wait until the job this test enqueued has left the process-global queue.
    ///
    /// Why (#6574): `defer_embed_queue::enqueue` increments `QUEUE_DEPTH` inline
    /// and spawns `wait_for_turn` onto the CALLING runtime. Each test below
    /// returns as soon as a `stages` field flips, and `run_embed_catch_up`
    /// writes those fields before the decrement runs, so `#[tokio::test]` would
    /// drop the runtime with the task still in flight. Before #8770 that job's
    /// depth was never given back, which made
    /// `embed_pause_tests::shutdown_drain_releases_a_parked_embed_pass` fail its
    /// entry guard with "depth is 1". These tests are also `#[serial_test::serial]`
    /// so nothing else is adding while this waits.
    /// What: polls the shared depth to zero under a bounded deadline.
    /// Test: the three tests below that enqueue.
    async fn drain_the_queue(what: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while deferred_embed_queue_depth() > 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what}: the deferred-embed queue never emptied; depth is {}",
                deferred_embed_queue_depth()
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Issue #928: `spawn_deferred_embed_pass` with a BM25-only (no embedder)
    /// handle must mark semantic Ready after the pass completes. Without an
    /// embedder `embed_deferred_chunks` returns `Ok((0, 0))` — that is the
    /// expected no-op fast path.
    ///
    /// Why: confirms the success path of `spawn_deferred_embed_pass` marks the
    /// semantic stage Ready so that /indexes/:id/status reflects completion.
    /// What: constructs a bare handle with `defer_embed=true`, calls
    /// `spawn_deferred_embed_pass`, and polls until semantic.status == Ready.
    /// Test: this test.
    // #6574: joins the serial group and drains below — this test enqueues onto
    // the process-global deferred-embed queue.
    #[tokio::test]
    #[serial_test::serial]
    async fn deferred_embed_pass_marks_semantic_ready_and_is_idempotent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let indexer = CodeIndexer::new("defer-ready-test", root.clone());
        let handle = Arc::new(crate::core::registry::IndexHandle::bare(
            IndexId::new("defer-ready-test"),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            root,
        ));
        let progress = Arc::new(ReindexProgress::new());
        spawn_deferred_embed_pass(handle.clone(), progress.clone(), 0);

        // Poll until semantic stage transitions out of Pending.
        for _ in 0..100 {
            let stages = handle.stages.read().await;
            if stages.semantic.status != crate::core::registry::StageStatus::Pending {
                break;
            }
            drop(stages);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let stages = handle.stages.read().await;
        assert_eq!(
            stages.semantic.status,
            crate::core::registry::StageStatus::Ready,
            "deferred embed pass (no-embedder) must flip semantic to Ready"
        );
        drop(stages);
        drain_the_queue("this test's own job").await;
    }

    /// Issue #928: when the background embed pass fails, `spawn_deferred_embed_pass`
    /// must mark the semantic stage as `Failed` (not leave it in a stuck pre-Ready
    /// state). Operators polling /indexes/:id/status must see the failure.
    ///
    /// Why: before this fix, the Err branch only logged + pushed SSE — the stage
    /// was never updated, leaving it in Pending/InProgress indefinitely. This test
    /// locks in the fix by asserting the semantic stage is Failed on error.
    /// What: constructs a CodeIndexer with a FailingEmbedder and a live HNSW
    /// store, commits a chunk so `embed_deferred_chunks` has work to do, then
    /// calls `spawn_deferred_embed_pass` and asserts semantic.status == Failed.
    /// Test: this test.
    // #6574: joins the serial group and drains below — this test enqueues onto
    // the process-global deferred-embed queue.
    #[tokio::test]
    #[serial_test::serial]
    async fn failing_deferred_embed_pass_marks_semantic_failed() {
        use crate::core::{
            chunker::{ChunkType, RawChunk},
            embed::Embedder,
            indexer::ParsedBatch,
            store::{UsearchStore, VectorStore},
        };
        use anyhow::bail;
        use std::sync::Arc as StdArc;

        /// A test-only embedder that always returns an error.
        struct FailingEmbedder;

        #[async_trait::async_trait]
        impl Embedder for FailingEmbedder {
            async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
                bail!("injected embed failure for test")
            }

            async fn embed_batch(&self, _texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
                bail!("injected embed failure for test")
            }

            fn dimension(&self) -> usize {
                8
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let store: StdArc<dyn VectorStore> =
            StdArc::new(UsearchStore::new(8).expect("usearch new"));
        let indexer = CodeIndexer::new("defer-fail-test", root.clone())
            .with_components(StdArc::new(FailingEmbedder), store);
        // Commit a synthetic chunk so embed_deferred_chunks has work to do.
        let parsed = ParsedBatch {
            chunks: vec![RawChunk {
                id: "test:1:1".into(),
                file: "test.rs".into(),
                start_line: 1,
                end_line: 1,
                content: "fn test_fn() {}".into(),
                function_name: None,
                language: Some("rust".into()),
                chunk_type: ChunkType::Code,
                calls: vec![],
                inherits_from: vec![],
                chunk_depth: 0,
                parent_chunk_id: None,
                child_chunk_ids: vec![],
                nlp_keywords: vec![],
                nlp_code_refs: vec![],
                virtual_terms: vec![],
            }],
            embeddings: vec![None],
            entities_by_file: vec![],
            parse_ms: 0,
            embed_ms: 0,
            vector_count: 0,
        };
        indexer.commit_parsed_batch(parsed, false).await.ok();

        let handle = Arc::new(crate::core::registry::IndexHandle::bare(
            IndexId::new("defer-fail-test"),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            root,
        ));
        let progress = Arc::new(ReindexProgress::new());
        spawn_deferred_embed_pass(handle.clone(), progress.clone(), 1);

        // Poll until semantic stage transitions out of Pending.
        for _ in 0..100 {
            let stages = handle.stages.read().await;
            if stages.semantic.status != crate::core::registry::StageStatus::Pending {
                break;
            }
            drop(stages);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let stages = handle.stages.read().await;
        assert_eq!(
            stages.semantic.status,
            crate::core::registry::StageStatus::Failed,
            "failing deferred embed pass must flip semantic to Failed (issue #928)"
        );
        assert!(
            stages.semantic.failure.is_some(),
            "Failed stage must carry the failure reason"
        );
        drop(stages);
        drain_the_queue("this test's own job").await;
    }

    /// Issue #929: `spawn_deferred_embed_pass` must populate `stages.semantic.total`
    /// (and `embedded = 0`) BEFORE calling `embed_deferred_chunks` so that
    /// `GET /indexes/:id/status` returns a non-trivial `N / total` even if polling
    /// starts immediately after the fast pass completes.
    ///
    /// Why: without pre-seeding `total`, the `print_stage_row` and non-TTY watch
    /// loop both receive `total = 0`, rendering `0 / 0 (0%)` for the entire
    /// background embed pass. Pre-seeding lets operators see real progress.
    /// What: commits one chunk (so total_chunks = 1), calls `spawn_deferred_embed_pass`
    /// on a BM25-only handle, and asserts that `semantic.total == Some(1)` is
    /// visible BEFORE the pass completes (by racing a read against the spawn).
    /// Test: this test.
    // #6574: joins the serial group and drains below — this test enqueues onto
    // the process-global deferred-embed queue.
    #[tokio::test]
    #[serial_test::serial]
    async fn deferred_embed_pass_pre_seeds_total_before_embedding() {
        use crate::core::{
            chunker::{ChunkType, RawChunk},
            indexer::ParsedBatch,
        };

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let indexer = CodeIndexer::new("defer-total-test", root.clone());
        // Commit one synthetic chunk so total_chunks = 1.
        let parsed = ParsedBatch {
            chunks: vec![RawChunk {
                id: "test:1:1".into(),
                file: "test.rs".into(),
                start_line: 1,
                end_line: 1,
                content: "fn total_test() {}".into(),
                function_name: None,
                language: Some("rust".into()),
                chunk_type: ChunkType::Code,
                calls: vec![],
                inherits_from: vec![],
                chunk_depth: 0,
                parent_chunk_id: None,
                child_chunk_ids: vec![],
                nlp_keywords: vec![],
                nlp_code_refs: vec![],
                virtual_terms: vec![],
            }],
            embeddings: vec![None],
            entities_by_file: vec![],
            parse_ms: 0,
            embed_ms: 0,
            vector_count: 0,
        };
        indexer.commit_parsed_batch(parsed, false).await.ok();

        let handle = Arc::new(crate::core::registry::IndexHandle::bare(
            IndexId::new("defer-total-test"),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            root,
        ));
        let progress = Arc::new(ReindexProgress::new());
        spawn_deferred_embed_pass(handle.clone(), progress.clone(), 1);

        // Poll until total is populated (pre-seeded before embed starts).
        let mut total_seen: Option<usize> = None;
        for _ in 0..200 {
            let stages = handle.stages.read().await;
            if stages.semantic.total.is_some() {
                total_seen = stages.semantic.total;
                break;
            }
            drop(stages);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            total_seen,
            Some(1),
            "stages.semantic.total must be pre-seeded to 1 (the chunk count) \
             before embed_deferred_chunks runs — so /indexes/:id/status shows \
             real N/total progress even during embedding"
        );
        drain_the_queue("this test's own job").await;
    }

    /// Issue #2984 Phase 1 MEDIUM finding 4: if a component disable lands
    /// (synchronously writing `stages.semantic = Skipped`) WHILE a
    /// deferred-embed / vector catch-up pass is still in flight, the pass's
    /// own completion must never clobber that `Skipped` back to `Ready` —
    /// the disable must win.
    ///
    /// Why: `IndexHandle::skip_vector` is a plain per-handle-snapshot bool
    /// that a concurrently in-flight task can never observe a later toggle
    /// updating (every PATCH rebuilds and re-registers a brand-new
    /// `IndexHandle`, leaving any OLDER `Arc<IndexHandle>` a task is already
    /// holding permanently stale). `stages` is the one thing that IS
    /// reliably shared across every rebuild (`Arc::clone`, never replaced),
    /// so `run_embed_catch_up`'s completion branch must arbitrate off
    /// `stages.semantic.status`, not off `handle.skip_vector`. This test
    /// proves it deterministically by pre-seeding `stages.semantic =
    /// Skipped` (simulating "the disable already landed") before awaiting
    /// `run_embed_catch_up` directly.
    /// What: builds a BM25-only handle (no embedder — a fast, deterministic
    /// no-op embed pass), sets `stages.semantic = Skipped`, awaits
    /// `run_embed_catch_up`, and asserts the stage is STILL `Skipped` (not
    /// clobbered to `Ready`).
    /// Test: this IS the test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn embed_catch_up_completion_never_clobbers_a_disable_that_landed_first() {
        use crate::core::registry::StageState;

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let indexer = CodeIndexer::new("defer-disable-race-test", root.clone());
        let handle = Arc::new(crate::core::registry::IndexHandle::bare(
            IndexId::new("defer-disable-race-test"),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            root,
        ));

        // Simulate: a `PATCH { vector: false }` landed while this pass was
        // already running — `apply_component_transition`'s synchronous half
        // writes `stages.semantic = Skipped` immediately.
        {
            let mut stages = handle.stages.write().await;
            stages.semantic = StageState::skipped();
        }

        let progress = Arc::new(ReindexProgress::new());
        run_embed_catch_up(Arc::clone(&handle), progress).await;

        let stages = handle.stages.read().await;
        assert_eq!(
            stages.semantic.status,
            crate::core::registry::StageStatus::Skipped,
            "a disable that landed first must win — completion must never \
             clobber Skipped back to Ready (#2984 Phase 1 MEDIUM finding 4)"
        );
    }
}

// #8600: shutdown drain and no-progress abort of an in-flight pass.
#[cfg(test)]
#[path = "defer_embed_8600_tests.rs"]
mod tests_8600;

// #10294: per-wave commit and checkpoint, and a failed checkpoint fails the pass.
#[cfg(test)]
#[path = "defer_embed_10294_tests.rs"]
mod tests_10294;
