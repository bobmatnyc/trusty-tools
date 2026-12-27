//! HNSW/vector-store persistence helpers for [`CodeIndexer`].
//!
//! Why: extracted from `persist.rs` (issue #607) to keep both files under the
//! 500-SLOC hard cap. Groups the vector-store snapshot, key-rewrite, and
//! incremental background persist logic.
//! What: `save_vector_store`, `rewrite_vector_store_keys`, `set_store`,
//! `bm25_doc_text`, `force_incremental_persist`, and `spawn_incremental_persist`.
//! Test: covered by `test_save_chunks_roundtrip`, `test_persist_coalesces_concurrent_calls`,
//! and `test_incremental_persist_throttles_to_interval` in `indexer::tests`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::Result;

use crate::core::chunker::RawChunk;
use crate::core::entity::RawEntity;
use crate::core::store::VectorStore;

use super::{ChunkSnapshot, CodeIndexer};

/// How long after a refused save the next unload attempt saves again (#14094).
///
/// Why: a refusal rarely clears by itself, and each attempt logs an error and
/// holds the store's write lock. The sweeps run every 60 s and 120 s.
pub(crate) const UNLOAD_SAVE_RETRY: std::time::Duration = std::time::Duration::from_secs(3600);

/// What [`CodeIndexer::save_before_unload`] did (#14094).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UnloadSave {
    Written,
    /// No store, an empty store, or a write-refusing index with no unsaved write.
    NothingToSave,
    /// The save was refused over vectors held only in memory.
    Refused,
}

impl CodeIndexer {
    /// Save the vector store before an unload drops it (#14094).
    ///
    /// Why: [`Self::save_vector_store`] answers `Ok(true)` when a data-loss
    /// guard refuses the write, so an unload dropped the vectors.
    /// What: a refusal counts when the store held vectors before the save (an
    /// empty one may adopt the disk snapshot during it), whatever the store's
    /// dirty mark says: a save to a staging path clears that mark too. An index
    /// that refuses every durable write is not saved, so there the mark
    /// decides. A refusal starts the [`Self::unload_save_on_hold`] period.
    /// Test: `an_index_whose_save_is_refused_is_never_unloaded`.
    pub(crate) async fn save_before_unload(&self, path: &std::path::Path) -> Result<UnloadSave> {
        let Some(store) = &self.store else {
            return Ok(UnloadSave::NothingToSave);
        };
        // An unreadable count is taken as vectors to lose.
        let held = store.len().await.map_or(true, |n| n > 0);
        let at_risk = if self.refuse_durable_write("save_before_unload", &path.to_string_lossy()) {
            held && store.has_unsaved_writes()
        } else if store.save_to_checked(path).await? {
            return Ok(UnloadSave::Written);
        } else {
            held
        };
        if !at_risk {
            return Ok(UnloadSave::NothingToSave);
        }
        *self.unload_refused_at() = Some(std::time::Instant::now());
        Ok(UnloadSave::Refused)
    }

    /// Whether a refused save is recent enough at `now` that an unload must not
    /// try again (#14094). In memory only: it ends with this indexer.
    /// Test: `an_index_whose_save_is_refused_is_never_unloaded`.
    pub(crate) fn unload_save_on_hold(&self, now: std::time::Instant) -> bool {
        self.unload_refused_at()
            .is_some_and(|at| now.saturating_duration_since(at) < UNLOAD_SAVE_RETRY)
    }

    fn unload_refused_at(&self) -> std::sync::MutexGuard<'_, Option<std::time::Instant>> {
        let at = &self.persist_state.unload_refused_at;
        at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Snapshot the HNSW vector store, if one is wired. Best-effort: returns
    /// `Ok(false)` if no store is attached (BM25-only mode) or if the index is
    /// write-quarantined (issue #4226), so callers can chain without checking.
    ///
    /// Why the quarantine arm (issue #4226): a corpus-open failure does NOT
    /// stop the HNSW store from being wired — `build_store_for_entry` runs
    /// before the corpus open — so the shutdown flush kept saving the graph of
    /// a quarantined index. `UsearchStore::save`'s own guards do not cover
    /// this: the #1711 zero-vector guard only protects an EXISTING snapshot,
    /// and the #1717 shrink guard is inert below
    /// `SHRINK_GUARD_MIN_ON_DISK_VECTORS` (1 000) on-disk vectors and above a
    /// 50 % ratio, so a partially-repopulated quarantined index could still
    /// shrink its graph durably.
    /// Test: `quarantined_index_refuses_hnsw_snapshot_write` in
    /// `tests/quarantine_durable_writes_4226.rs`.
    pub async fn save_vector_store(&self, path: &std::path::Path) -> Result<bool> {
        // #4226: a quarantined index performs no durable write of any kind.
        if self.refuse_durable_write("save_vector_store", &path.display().to_string()) {
            return Ok(false);
        }
        let Some(store) = &self.store else {
            return Ok(false);
        };
        store.save_to(path).await?;
        Ok(true)
    }

    /// Drop `ids` from the vector store, best effort (#6581).
    ///
    /// Why: after M005's re-chunk, an old chunk id that no new chunk inherited
    /// names a vector for text the corpus no longer holds. Left in the sidecar
    /// it ranks into results and then resolves to no corpus row — the
    /// `unresolved_corpus` drop `meta.dropped` reports as a fault.
    /// What: a per-id `remove` on the wired store; no-op without one. Store
    /// errors are logged, never propagated — a vector this index has already
    /// stopped referencing is not worth failing a migration over.
    /// Test: `core::migration::m005::tests::m005_reuses_the_existing_vectors`.
    pub(crate) async fn remove_vectors(&self, ids: &[String]) {
        let Some(store) = &self.store else {
            return;
        };
        for id in ids {
            if let Err(e) = store.remove(id).await {
                tracing::warn!(chunk_id = %id, "could not drop an orphaned vector ({e})");
            }
        }
    }

    /// Rebuild the wired vector store's graph now (#9450). M005 calls this
    /// after dropping orphans; the caller saves. `Ok(None)` without a store.
    /// Test: `core::migration::m005::tests::m005_compacts_the_graph_after_dropping_orphans`.
    pub(crate) async fn compact_vector_store(
        &self,
    ) -> Result<Option<crate::core::store::CompactReport>> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        store
            .compact_graph(crate::core::store::CompactMode::Always)
            .await
    }

    /// Which of `ids` the wired vector store holds a vector for (#9447).
    ///
    /// Why: M005 may only hand on a vector that exists, and reports its gap
    /// from the store rather than from its own bookkeeping.
    /// What: one bulk `contains_many`; all `false` when no store is wired.
    /// Test: `m005_keeps_a_vector_for_every_duplicate_text_chunk`.
    pub(crate) async fn vectors_present(&self, ids: &[String]) -> Vec<bool> {
        match &self.store {
            Some(store) => store.contains_many(ids).await,
            None => vec![false; ids.len()],
        }
    }

    /// Tell the wired vector store how a reindex's staged→live HNSW swap
    /// resolved, so it can repair a snapshot path the swap moved or deleted
    /// (issue #6299).
    ///
    /// Why: `service::reindex::hnsw_swap` renames or deletes the staging file
    /// the store's periodic checkpoints were written to, and the store has no
    /// other way to learn that the path it recorded is gone. Without this the
    /// store keeps that dangling path, and every write after it fails
    /// `No such file or directory` for the life of the daemon.
    /// What: forwards to [`crate::core::store::VectorStore::resolve_staged_snapshot`],
    /// which owns the repair. Returns `Ok(false)` when no store is wired
    /// (BM25-only index) so the caller can chain without checking.
    /// Test: `service::reindex::hnsw_swap_tests::write_after_commit_swap_succeeds_when_store_was_demoted_to_staging_view`.
    pub async fn resolve_staged_hnsw_swap(
        &self,
        staged: &std::path::Path,
        live: &std::path::Path,
        outcome: crate::core::store::StagedSwapOutcome,
    ) -> Result<bool> {
        let Some(store) = &self.store else {
            return Ok(false);
        };
        store.resolve_staged_snapshot(staged, live, outcome).await?;
        Ok(true)
    }

    /// Rewrite the HNSW key map from absolute to root-relative chunk IDs, and
    /// flush the updated sidecar to disk atomically.
    ///
    /// Why (M003 — issue #402 phase 2): M002 rewrites redb chunk IDs to
    /// relative paths but leaves the HNSW `hnsw.keys.json` sidecar with
    /// absolute keys. At query time vector search returns absolute chunk IDs
    /// that `fetch_chunks_for_ids` looks up in redb — which is now relative —
    /// producing 0 vector results. This method fixes both the in-memory maps
    /// and the on-disk sidecar atomically so subsequent restarts stay correct.
    /// What: calls `VectorStore::rewrite_keys_to_relative` to update the
    /// in-memory maps, then calls `save_to(hnsw_path)` to flush the updated
    /// sidecar alongside the (unchanged) `.usearch` binary. Returns the number
    /// of entries rewritten; returns 0 when no store is wired (BM25-only) or
    /// when all keys are already relative (idempotent no-op).
    /// Test: `tests::test_rewrite_vector_store_keys_no_store_is_noop` and the
    /// M003 migration tests in `core::migration::m003::tests`.
    pub async fn rewrite_vector_store_keys(
        &self,
        hnsw_path: &std::path::Path,
        root_path: &std::path::Path,
    ) -> Result<usize> {
        self.remap_vector_store_keys(hnsw_path, &|id| {
            crate::core::store::relative_key(id, root_path)
        })
        .await
    }

    /// Apply an arbitrary id mapping to the HNSW key map and flush the sidecar.
    ///
    /// Why (#6581): M003 relativizes ids and M005 re-points them at the ids its
    /// re-chunk produced. Both are the same two steps — rewrite the in-memory
    /// maps, then flush the JSON sidecar — so there is one implementation and
    /// the caller supplies the mapping. The `.usearch` binary needs no rewrite
    /// in either case: it is keyed by `u64` labels that never encode a chunk id,
    /// which is exactly why M005 can hand a stored vector to a re-chunked chunk
    /// without embedding anything.
    /// What: delegates the lock/swap to
    /// [`crate::core::store::VectorStore::rewrite_keys`], then
    /// `save_to(hnsw_path)` when anything changed. Returns 0 when no store is
    /// wired (BM25-only) or the mapping covered nothing, which makes a second
    /// pass a no-op.
    /// Test: `core::migration::m005::tests::m005_reuses_the_existing_vectors`.
    pub async fn remap_vector_store_keys(
        &self,
        hnsw_path: &std::path::Path,
        remap: &(dyn for<'a> Fn(&'a str) -> Option<String> + Sync),
    ) -> Result<usize> {
        let Some(store) = &self.store else {
            return Ok(0);
        };
        let count = store.rewrite_keys(remap).await?;
        if count > 0 {
            // Flush the updated sidecar. The `.usearch` binary is unchanged
            // (vectors are keyed by u64 labels that don't encode file paths);
            // only the JSON sidecar maps string IDs to those labels.
            store.save_to(hnsw_path).await?;
        }
        Ok(count)
    }

    /// Scalar-precision label the wired vector store actually holds, or `None`
    /// when no store is wired or the backend has no precision to report
    /// (issue #6822).
    ///
    /// Why: `GET /indexes/:id/status` reports what the LIVE index holds, which
    /// for every index built before the #6822 default flip differs from the
    /// daemon's current `TRUSTY_VECTOR_QUANT` value — reporting the env var
    /// would tell an operator the opposite of the truth on exactly the indexes
    /// the backfill exists for.
    /// What: forwards to [`crate::core::store::VectorStore::vector_quant_label`].
    /// Test: `status_reports_the_live_vector_quantization` in
    /// `service::server::tests_quantize_6822`.
    pub async fn vector_quant_label(&self) -> Option<&'static str> {
        self.store.as_ref()?.vector_quant_label().await
    }

    /// Re-encode the wired vector store at `target` precision (issue #6822).
    ///
    /// Why: the operator-run backfill for indexes built before the f16 default.
    /// It lives beside `save_vector_store` because it is the same kind of
    /// operation — a durable write of the vector arena — and shares its
    /// quarantine refusal.
    /// What: `Ok(None)` when no store is wired, when the index is
    /// write-quarantined (#4226 — a quarantined index performs no durable
    /// write of any kind), or when the backend has no precision to convert.
    /// Otherwise forwards to
    /// [`crate::core::store::VectorStore::requantize`], which reports without
    /// writing when `dry_run` is set.
    /// Test: `service::server::tests_quantize_6822::quantize_converts_the_live_index_and_reports_the_chunk_count`.
    pub async fn requantize_vectors(
        &self,
        target: crate::core::store_config::VectorQuant,
        dry_run: bool,
    ) -> Result<Option<crate::core::store::RequantizeReport>> {
        // #4226: a quarantined index performs no durable write of any kind. A
        // dry run writes nothing, so it stays readable.
        if !dry_run && self.refuse_durable_write("requantize_vectors", target.label()) {
            return Ok(None);
        }
        let Some(store) = &self.store else {
            return Ok(None);
        };
        store.requantize(target, dry_run).await
    }

    /// Install a pre-loaded `VectorStore` (typically a restored `UsearchStore`)
    /// onto this indexer. Used by the warm-boot path so the persisted HNSW
    /// graph is wired in before `load_chunks_from_disk` runs.
    pub fn set_store(&mut self, store: Arc<dyn VectorStore>) {
        self.store = Some(store);
    }

    /// Number of vectors the LIVE vector store currently holds, or `None` when
    /// no store is wired (BM25-only / test indexer).
    ///
    /// Why (issue #4707): every existing semantic-readiness signal is
    /// bookkeeping — a stage counter written at warm-boot or at the end of a
    /// reindex — and none of them is ever reconciled against the store that
    /// actually answers queries. An index whose warm-boot fell back to an
    /// empty store (`hnsw_load_failed`) and then saw an all-hash-skipped
    /// incremental reindex was marked `semantic: ready` while holding zero
    /// vectors. This accessor is the ground truth those markers must check.
    /// What: one read-lock + `Index::size()` on the wired store.
    /// Test: `semantic_stage_reports_failed_when_live_store_is_empty` and
    /// `semantic_stage_still_ready_when_store_is_populated` (in
    /// `service::reindex::stages::tests`) drive the gate this feeds; the
    /// accessor itself is exercised by every reindex integration test.
    pub async fn vector_count(&self) -> Option<usize> {
        let store = self.store.as_ref()?;
        store.len().await.ok()
    }

    /// Whether a vector store is wired at all.
    ///
    /// Why (#4787 review): `vector_count()` returns `None` for two unrelated
    /// states — no store wired (BM25-only / `skip_vector` / test indexer) and a
    /// store whose `len()` errored. Reporting a failed read as "not applicable"
    /// is the same conflation #4787 exists to remove, one level down. This
    /// predicate lets a caller separate them without changing
    /// `vector_count`'s signature, which the reindex readiness gate (#4707)
    /// also depends on.
    /// What: `true` iff a store is attached; says nothing about whether it can
    /// be read.
    /// Test: `status_semantic_coverage_distinguishes_absent_from_unreadable`.
    pub fn has_vector_store(&self) -> bool {
        self.store.is_some()
    }

    /// Compose the BM25 document text for a chunk: body + virtual_terms,
    /// matching the layout the per-query rebuild used to construct.
    pub(crate) fn bm25_doc_text(chunk: &RawChunk) -> String {
        if chunk.virtual_terms.is_empty() {
            chunk.content.clone()
        } else {
            let mut s = String::with_capacity(
                chunk.content.len()
                    + chunk
                        .virtual_terms
                        .iter()
                        .map(|t| t.len() + 1)
                        .sum::<usize>(),
            );
            s.push_str(&chunk.content);
            for t in &chunk.virtual_terms {
                s.push(' ');
                s.push_str(t);
            }
            s
        }
    }

    /// Begin staged HNSW persistence for a reindex (issue #3970).
    ///
    /// Why: flips `PersistState::reindexing` so every subsequent
    /// [`Self::spawn_incremental_persist`] checkpoint redirects to the
    /// staging path a caller resolves separately (see
    /// `service::reindex::hnsw_swap::begin_staged_hnsw_swap`) instead of the
    /// live snapshot, until [`Self::end_reindex_staging`] is called.
    /// What: sets the flag with `Release` ordering.
    /// Test: `tests::persistence_and_search::test_incremental_persist_redirects_to_staging_while_reindexing`.
    pub fn begin_reindex_staging(&self) {
        self.persist_state.reindexing.store(true, Ordering::Release);
    }

    /// A probe for "is a staged reindex running?" that outlives `&self`
    /// (#9450): the background load heal must not write the live snapshot
    /// while one is.
    /// Test: `service::persistence_loader::tests::build_indexer_from_entry_heals_a_legacy_snapshot_in_the_background`.
    pub fn reindex_staging_probe(&self) -> crate::core::store::ReindexProbe {
        let state = Arc::clone(&self.persist_state);
        Arc::new(move || state.reindexing.load(Ordering::Acquire))
    }

    /// End staged HNSW persistence (issue #3970).
    ///
    /// Why: counterpart of [`Self::begin_reindex_staging`] — called once the
    /// reindex orchestrator has resolved (committed or rolled back) the
    /// staged snapshot, so subsequent commits (outside this reindex) resume
    /// checkpointing straight to the live path as before.
    /// What: clears the flag with `Release` ordering, then starts the store's
    /// quiet compaction (#9478), which exits at once when nothing is due.
    /// Test: `tests::persistence_and_search::test_incremental_persist_redirects_to_staging_while_reindexing`,
    /// `tests::persist_compact_9450::a_reindex_with_no_checkpoint_compacts_once_writes_stop`.
    pub fn end_reindex_staging(&self) {
        self.persist_state
            .reindexing
            .store(false, Ordering::Release);
        // #9478: every persist during the reindex skipped compaction, and the
        // final staging save is not a persist; with the idle persist off,
        // nothing else compacts churn the reindex left due.
        if let (Some(store), Ok(_)) = (&self.store, tokio::runtime::Handle::try_current()) {
            Arc::clone(store)
                .spawn_compact_once_quiet(self.index_id.clone(), self.reindex_staging_probe());
        }
    }

    /// `true` while this indexer is in staged-reindex mode (issue #3970). See
    /// [`Self::begin_reindex_staging`].
    #[doc(hidden)]
    pub fn is_reindex_staging(&self) -> bool {
        self.persist_state.reindexing.load(Ordering::Acquire)
    }

    /// Wait for any in-flight/queued [`Self::spawn_incremental_persist`] task
    /// to fully quiesce (issue #3970 round-2 review, CRITICAL finding 2).
    ///
    /// Why: `spawn_incremental_persist` is a bare detached `tokio::spawn` —
    /// no `JoinHandle` is tracked or awaited anywhere in the reindex module.
    /// A periodic checkpoint that started during the tail of a reindex's
    /// batch loop (the last `HNSW_SNAPSHOT_BATCH_INTERVAL`-th batch) can
    /// still be mid-coalescing-loop when the batch loop ends and the reindex
    /// orchestrator (`service::reindex::hnsw_swap`) resolves the staged swap.
    /// If [`Self::end_reindex_staging`] cleared the flag while that task was
    /// still running, its NEXT loop iteration (re-reading `reindexing` fresh
    /// every iteration — see [`Self::spawn_incremental_persist`]) would
    /// observe `reindexing == false` and write the in-memory store — for an
    /// ABORTED reindex, by definition still partial — straight to the LIVE
    /// path, reproducing #3970 through a race the direct-write fix alone
    /// does not close. Callers must await this BEFORE clearing the flag.
    /// What: polls `PersistState::in_flight` / `PersistState::dirty`
    /// until both are `false` — `in_flight` is set exactly once before a
    /// task is spawned and cleared exactly once, at the very end of that
    /// task's coalescing loop, never mid-loop (see
    /// [`Self::spawn_incremental_persist`]'s protocol doc), so
    /// `!in_flight && !dirty` is an authoritative "no task is running and
    /// none is about to restart" signal — or until `timeout` elapses.
    /// Returns `true` once drained, `false` on timeout. A timeout does not
    /// block the caller forever, but the caller MUST still treat it as "not
    /// yet safe" and log loudly — see call sites.
    /// Test: `tests::persistence_and_search::wait_for_incremental_persist_drain_waits_for_in_flight_task`,
    /// `tests::persistence_and_search::wait_for_incremental_persist_drain_returns_immediately_when_idle`.
    pub async fn wait_for_incremental_persist_drain(&self, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let in_flight = self.persist_state.in_flight.load(Ordering::Acquire);
            let dirty = self.persist_state.dirty.load(Ordering::Acquire);
            if !in_flight && !dirty {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Test-only: directly set [`PersistState::in_flight`], simulating a
    /// still-running periodic persist task without needing to spawn and time
    /// a real one (issue #3970 round-2 regression coverage for CRITICAL 2 —
    /// mirrors the existing `UsearchStore::in_view_mode` test-accessor
    /// pattern). Never called from production code.
    #[doc(hidden)]
    pub fn simulate_persist_in_flight_for_tests(&self, in_flight: bool) {
        self.persist_state
            .in_flight
            .store(in_flight, Ordering::Release);
    }

    /// Test-only: `(in_flight, dirty)` of [`PersistState`].
    ///
    /// #8438: lets a test observe the detached persist task finish (and that a
    /// skipped persist left `dirty` set) instead of sleeping.
    #[cfg(test)]
    pub(crate) fn persist_flags_for_tests(&self) -> (bool, bool) {
        (
            self.persist_state.in_flight.load(Ordering::Acquire),
            self.persist_state.dirty.load(Ordering::Acquire),
        )
    }

    /// Force an HNSW snapshot now, bypassing the per-batch throttle
    /// ([`crate::core::indexer::HNSW_SNAPSHOT_BATCH_INTERVAL`], issue #29).
    ///
    /// Why: `commit_parsed_batch` only triggers the (expensive) background
    /// HNSW snapshot every 16 batches. After the reindex orchestrator's batch
    /// loop ends, the most recent ≤15 batches' vectors may not yet be on disk.
    /// Calling this once after the loop guarantees the final HNSW state is
    /// persisted so a crash before the next reindex doesn't lose those
    /// vectors. (The chunk corpus is already durable per-batch via redb.)
    /// What: delegates to `spawn_incremental_persist(true)`, which always
    /// spawns the persist task regardless of the batch counter.
    /// Test: `tests::test_incremental_persist_throttles_to_interval` asserts a
    /// forced call persists even when the throttle would otherwise skip.
    pub fn force_incremental_persist(&self) {
        self.spawn_incremental_persist(true);
    }

    /// Spawn a background task that snapshots the HNSW graph + chunk corpus
    /// for this index to disk. Best-effort: a failure is logged but never
    /// returned to the caller — persistence is a "backup", not the source of
    /// truth, so a partial save can't corrupt live state.
    ///
    /// Why: called from `commit_parsed_batch` so incremental progress is
    /// preserved across crashes. The actual save runs on a detached task so
    /// the commit path returns immediately. Issue #29: a full `Index::save`
    /// costs hundreds of ms on a large HNSW graph and the chunk corpus is
    /// already persisted transactionally per batch by `commit_corpus_to_redb`,
    /// so a non-`force` call only proceeds once every
    /// [`crate::core::indexer::HNSW_SNAPSHOT_BATCH_INTERVAL`] batches. The
    /// reindex orchestrator calls [`Self::force_incremental_persist`] after
    /// its batch loop so the final state is always durable.
    /// What: when `force` is false, increments the per-index batch counter and
    /// returns early unless the counter is a multiple of the snapshot interval.
    /// Then refuses outright when the index is write-quarantined (issue #4226).
    /// Otherwise skips when the daemon's data dir is unresolvable (tests,
    /// broken HOME env), then snapshots HNSW (via `VectorStore::save_to`) and
    /// chunks (via `save_chunks_to_disk`) concurrently with regular search
    /// traffic — both snapshot under read locks before doing I/O.
    /// Test: `tests::test_incremental_persist_throttles_to_interval` plus the
    /// integration tests that mutate an index then assert the on-disk file
    /// appears within a short timeout.
    pub(super) fn spawn_incremental_persist(&self, force: bool) {
        // Issue #29: throttle the per-batch HNSW snapshot. A non-forced caller
        // (every committed batch) bumps the counter; only every Nth batch
        // actually spawns the save. `fetch_add` returns the *previous* value,
        // so the first batch is index 1 — the modulo is checked against that
        // post-increment value so batch 16, 32, … trigger a snapshot.
        if !force {
            let n = self
                .persist_state
                .batch_counter
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            if !n.is_multiple_of(crate::core::indexer::HNSW_SNAPSHOT_BATCH_INTERVAL) {
                return;
            }
        }
        // #4226: a write-quarantined index performs no durable write. Placed
        // after the throttle so the refusal count tracks would-be snapshots
        // rather than every committed batch, and before the `dirty`/`in_flight`
        // protocol so no state is published for a task that never runs. The
        // spawned task below writes BOTH the HNSW graph and — because
        // `persist_chunks_json` is `self.corpus.is_none()`, which quarantine
        // makes `true` — the legacy `chunks.json` snapshot; gating here covers
        // both effects at once rather than one call site at a time.
        if self.refuse_durable_write("spawn_incremental_persist", &self.index_id) {
            return;
        }
        // Memory-explosion fix: coalesce concurrent calls so at most ONE
        // persist task is alive per index. Each task allocates ~1× the corpus
        // footprint (clone all RawChunks + serialize to JSON bytes); without
        // this guard, a 600-batch reindex stacked 600 such tasks and the
        // daemon was OOM-killed at 46–174 GB RSS.
        //
        // Protocol:
        //   1. Every caller sets `dirty = true` (publishes "there is new
        //      state worth persisting").
        //   2. Every caller try-acquires `in_flight` via CAS false→true.
        //      On failure (a task is already running), the caller returns
        //      immediately — the in-flight task will see `dirty` when it
        //      finishes its current snapshot and loop once more.
        //   3. The winning caller spawns the persist task, which loops:
        //      clear `dirty`, snapshot+save, then check `dirty` again.
        //      When `dirty` is still false after a snapshot, release
        //      `in_flight` and exit.
        self.persist_state.dirty.store(true, Ordering::Release);
        if self
            .persist_state
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            // Another task is already running and will pick up the new state
            // via the `dirty` flag we just set.
            return;
        }

        let index_id = self.index_id.clone();
        let root_path = self.root_path.clone();
        // #8438: the registry-named layout, never a probe of the root.
        let layout = self.storage_layout;
        let store = self.store.clone();
        let chunks = self.chunks.clone();
        let entities = self.entities.clone();
        let persist_state = self.persist_state.clone();
        let reindex_probe = self.reindex_staging_probe();
        // Issue #28: when a redb `CorpusStore` is wired, the chunk corpus is
        // already persisted transactionally per-batch by `commit_corpus_to_redb`.
        // Skipping the full-rewrite `chunks.json` snapshot here eliminates the
        // memory-explosion path entirely (the ~1× corpus clone + JSON encode
        // documented in `PersistState`). Only the HNSW snapshot still needs the
        // background task. `false` (no corpus store) keeps the legacy JSON
        // behaviour for test / BM25-only indexers.
        let persist_chunks_json = self.corpus.is_none();
        let snapshot_guard = self.snapshot_guard.clone();
        // #7980: seed the guard's published shape beside the
        // `refuse_durable_write` gate above that evaluated the same flags. The
        // task re-READS it from the guard inside the blocking closure below, so
        // a quarantine landing mid-loop is seen rather than masked by a value
        // captured once at spawn.
        self.snapshot_writer_shape();
        tokio::spawn(async move {
            use crate::service::storage_layout::{is_write_refusal, StorageLayout};

            // Coalescing loop: snapshot+save while `dirty` keeps being set.
            // Bound the loop so a pathological caller can't pin us forever
            // (each iteration is bounded by I/O latency, but we also cap at
            // a small constant to ensure forward progress on the reindex
            // hot loop's behalf).
            const MAX_COALESCED_ITERATIONS: u32 = 8;
            for _ in 0..MAX_COALESCED_ITERATIONS {
                // #8438: every target is resolved on EVERY iteration, before
                // `dirty` is cleared — a path resolved once and reused let a
                // later `UsearchStore::save` (`create_dir_all(parent)`)
                // recreate a colocated root deleted mid-loop. A refusal skips
                // the checkpoint and leaves `dirty` set: nothing was written.
                // Issue #3970: `reindexing` is re-read here too, so a reindex
                // that completes mid-loop is picked up on the next iteration.
                let reindexing = persist_state.reindexing.load(Ordering::Acquire);
                let Some(hnsw_target) =
                    checkpoint_hnsw_target(layout, &index_id, &root_path, reindexing)
                else {
                    persist_state.in_flight.store(false, Ordering::Release);
                    return;
                };
                // The chunks JSON path is only needed in the legacy (no redb)
                // mode. #8438: `chunks.json` is a data-dir-only legacy
                // artifact (the read side looks nowhere else).
                let chunks_path = if persist_chunks_json {
                    match StorageLayout::DataDir.file(
                        &index_id,
                        &root_path,
                        crate::service::storage_layout::CHUNKS_JSON_FILE,
                    ) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            if is_write_refusal(&e) {
                                tracing::error!("incremental persist: {e:#} — checkpoint skipped");
                            } else {
                                tracing::debug!(
                                    "incremental persist: cannot resolve chunks path for \
                                     '{index_id}': {e}"
                                );
                            }
                            persist_state.in_flight.store(false, Ordering::Release);
                            return;
                        }
                    }
                } else {
                    None
                };

                // Clear `dirty` *before* snapshotting so any commit that
                // races in after we start reading is guaranteed to set it
                // again — ensuring we don't miss it.
                persist_state.dirty.store(false, Ordering::Release);

                // Save HNSW first (large, parallel-friendly).
                if let Some(store) = &store {
                    // #9450: rebuild a churned graph before it is saved. Not
                    // during a reindex, which replaces most vectors anyway —
                    // `end_reindex_staging` starts a quiet compaction (#9478).
                    if !reindexing {
                        let compacted = match store
                            .compact_graph(crate::core::store::CompactMode::IfDue)
                            .await
                        {
                            Ok(report) => report.is_some(),
                            Err(e) => {
                                tracing::warn!(
                                    "incremental persist: compaction for '{index_id}' failed \
                                     ({e:#}) — saving the current graph (#9450)"
                                );
                                false
                            }
                        };
                        // #9450: writes are rarely quiet this soon after a
                        // commit; compact once they are.
                        if !compacted {
                            Arc::clone(store)
                                .spawn_compact_once_quiet(index_id.clone(), reindex_probe.clone());
                        }
                    }
                    if let Err(e) = store.save_to(&hnsw_target).await {
                        tracing::warn!(
                            "incremental persist: failed to save HNSW for '{index_id}' \
                             (target={}, reindexing={reindexing}): {e}",
                            hnsw_target.display()
                        );
                    }
                }

                // Legacy chunks.json snapshot — only when no redb corpus
                // store is wired (issue #28). Snapshot chunks + entities under
                // read locks, scoped tightly so the `Vec<RawChunk>` is dropped
                // before the next loop iteration; `serde_json::to_vec` runs
                // inside a `spawn_blocking` so the hundreds-of-MB JSON build
                // doesn't block a runtime worker thread.
                if let Some(chunks_path) = &chunks_path {
                    let chunks_vec: Vec<RawChunk> = {
                        let g = chunks.read().await;
                        g.values().cloned().collect()
                    };
                    let entities_vec: Vec<(String, Vec<RawEntity>)> = {
                        let g = entities.read().await;
                        g.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                    };
                    let snapshot = ChunkSnapshot {
                        version: 1,
                        chunks: chunks_vec,
                        entities: entities_vec,
                    };
                    if let Some(parent) = chunks_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let tmp = chunks_path.with_extension("json.tmp");
                    let chunks_path_inner = chunks_path.clone();
                    let index_id_inner = index_id.clone();
                    let guard = snapshot_guard.clone();
                    // Serialize + write on a blocking worker so we don't pin a
                    // runtime worker for hundreds of ms on large corpora.
                    let join = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                        // #7920: the same refusal the shutdown flush applies —
                        // never replace a populated snapshot with an empty or
                        // foreign corpus.
                        guard
                            .check_overwrite(
                                &index_id_inner,
                                &chunks_path_inner,
                                snapshot.chunks.len(),
                                // #7980: read now, not at spawn.
                                guard.shape(),
                            )
                            .map_err(std::io::Error::other)?;
                        let bytes = match serde_json::to_vec(&snapshot) {
                            Ok(b) => b,
                            Err(e) => {
                                tracing::warn!(
                                    "incremental persist: serialize chunks failed for \
                                     '{index_id_inner}': {e}"
                                );
                                return Ok(()); // non-fatal
                            }
                        };
                        std::fs::write(&tmp, &bytes)?;
                        std::fs::rename(&tmp, &chunks_path_inner)?;
                        guard.mark_owned(&chunks_path_inner);
                        Ok(())
                    })
                    .await;
                    match join {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!("incremental persist: I/O failed for '{index_id}': {e}")
                        }
                        Err(e) => tracing::warn!(
                            "incremental persist: blocking task panicked for '{index_id}': {e}"
                        ),
                    }
                }

                // If no new commits arrived during the snapshot, we're
                // done. Release in_flight under Release ordering so the
                // next caller's CAS sees the cleared state.
                if !persist_state.dirty.load(Ordering::Acquire) {
                    persist_state.in_flight.store(false, Ordering::Release);
                    return;
                }
                // Otherwise loop: another commit landed while we were
                // saving, so its state needs flushing too.
            }
            // Hit the iteration cap. Drop in_flight so future commits can
            // start a fresh persist; we logged a debug above per iteration.
            tracing::debug!(
                "incremental persist: coalesce cap reached for '{index_id}' \
                 (more commits arriving than we can flush)"
            );
            persist_state.in_flight.store(false, Ordering::Release);
        });
    }
}

/// Resolve one incremental checkpoint's HNSW target (#8438, #3970).
///
/// Why: the staging path must never fall back to the live one when the
/// resolver refused it — a refusal means the storage directory must not be
/// written at all (a missing colocated root, or a data dir under the root).
/// What: [`checkpoint_hnsw_target_checked`], with a refusal logged at error
/// and returned as `None` (the caller skips the checkpoint).
/// Test: `persist_loop_never_recreates_a_root_deleted_between_iterations`.
fn checkpoint_hnsw_target(
    layout: crate::service::storage_layout::StorageLayout,
    index_id: &str,
    root_path: &std::path::Path,
    reindexing: bool,
) -> Option<std::path::PathBuf> {
    checkpoint_hnsw_target_checked(layout, index_id, root_path, reindexing).unwrap_or_else(|e| {
        tracing::error!("incremental persist: {e:#} — checkpoint skipped");
        None
    })
}

/// [`checkpoint_hnsw_target`] with a refusal returned as the `Err` (#10294).
///
/// Why: the deferred-embed pass must fail on a refused checkpoint rather than
/// skip it while it keeps embedding.
/// What: `reindexing` → the staging path, falling back to the live path on a
/// failure that is not a refusal. Otherwise the live path. `Ok(None)` when no
/// path resolves and nothing refused; `Err` on a write refusal.
/// Test: `persist_loop_never_recreates_a_root_deleted_between_iterations`,
/// `a_failed_checkpoint_fails_the_pass_instead_of_settling_ready`.
pub(super) fn checkpoint_hnsw_target_checked(
    layout: crate::service::storage_layout::StorageLayout,
    index_id: &str,
    root_path: &std::path::Path,
    reindexing: bool,
) -> Result<Option<std::path::PathBuf>> {
    use crate::service::storage_layout::{is_write_refusal, HNSW_FILE, HNSW_STAGING_FILE};
    if reindexing {
        match layout.file(index_id, root_path, HNSW_STAGING_FILE) {
            Ok(p) => return Ok(Some(p)),
            // #8438: a refused staging path skips; it never becomes a live write.
            Err(e) if is_write_refusal(&e) => return Err(e),
            Err(e) => tracing::debug!(
                "incremental persist: cannot resolve hnsw staging path for '{index_id}' \
                 ({e}) — falling back to the live path for this checkpoint"
            ),
        }
    }
    match layout.file(index_id, root_path, HNSW_FILE) {
        Ok(p) => Ok(Some(p)),
        Err(e) if is_write_refusal(&e) => Err(e),
        Err(e) => {
            tracing::debug!("incremental persist: cannot resolve hnsw path for '{index_id}': {e}");
            Ok(None)
        }
    }
}
