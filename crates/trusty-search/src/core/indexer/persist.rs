//! Persistence + snapshot helpers for [`CodeIndexer`].
//!
//! Why: snapshotting the chunk corpus and HNSW graph to disk is a self-contained
//! concern (issue #85). Lifting it out of the god `impl CodeIndexer` block keeps
//! the search/ingest paths focused on their own state mutation logic.
//! What: holds `save_chunks_to_disk`, `load_chunks_from_disk`, `load_chunks_from_redb`,
//! `load_or_rebuild_symbol_graph`, `refresh_live_indices_from_corpus`,
//! `migrate_corpus_to_redb`, and `flush_corpus_to_disk`.
//! The HNSW/vector-store persistence helpers (`save_vector_store`,
//! `rewrite_vector_store_keys`, `set_store`, `bm25_doc_text`,
//! `force_incremental_persist`, `spawn_incremental_persist`) live in
//! `persist_hnsw.rs`.
//! Test: covered by `test_save_chunks_roundtrip`, `test_load_chunks_missing_file_returns_zero`,
//! and `test_persist_coalesces_concurrent_calls` in `indexer::tests`.

use std::time::Instant;

use anyhow::{Context, Result};

use crate::core::chunker::RawChunk;
use crate::core::entity::RawEntity;
use crate::core::symbol_graph::SymbolGraph;

use super::{lap_ms, ChunkSnapshot, CodeIndexer};

/// Restored corpus payload: the full chunk list paired with the per-file
/// entity lists. Named so the `spawn_blocking` closure that produces it on the
/// redb warm-boot path (`load_chunks_from_redb`) has a readable signature.
type RestoredCorpus = (Vec<RawChunk>, Vec<(String, Vec<RawEntity>)>);

/// What a `chunks.json` restore produced (#7923).
///
/// Why: the legacy log reported snapshot entries as restored chunks; a caller
/// needs the distinct count and the number of entries folded by a repeated id.
/// What: `restored` distinct chunks now in memory; `duplicate_ids` snapshot
/// entries that repeated an earlier id.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotRestore {
    pub restored: usize,
    pub duplicate_ids: usize,
}

/// Fail a JSON → redb migration whose store holds fewer rows than it migrated.
///
/// Why (#7923): a short write that is only logged lets the runner stamp v1
/// over an incomplete corpus, and the snapshot is never read again.
/// What: `Err` naming the shortfall when `stored < total`, otherwise `Ok`.
/// Test: `migrations::tests::ensure_all_migrated_rejects_a_short_write`.
pub(super) fn ensure_all_migrated(index_id: &str, total: usize, stored: usize) -> Result<()> {
    anyhow::ensure!(
        stored >= total,
        "index '{index_id}': redb holds {stored} chunks after migrating {total} — \
         {} missing (#7923)",
        total - stored
    );
    Ok(())
}

impl CodeIndexer {
    /// Snapshot the in-memory chunk corpus + entities to disk as JSON.
    ///
    /// Why (issue #85): on graceful shutdown (and incrementally after each
    /// committed batch) we persist the corpus so a restart can rebuild BM25
    /// and the symbol graph without re-parsing the source tree. Pairs with
    /// [`VectorStore::save_to`](crate::core::store::VectorStore::save_to) which
    /// persists the HNSW vectors.
    /// What: copies chunks + entities under read locks (releasing them before
    /// the I/O), then writes JSON atomically via tmp + rename. An empty corpus
    /// is still written so the on-disk file accurately reflects state — EXCEPT
    /// on a write-quarantined index, where "empty" means "the corpus never
    /// opened", not "the corpus is empty" (issue #4226; see the guard below).
    /// #7920: a populated file is replaced only when this indexer loaded or
    /// wrote it and holds at least one chunk; otherwise the write returns
    /// [`super::SnapshotOverwriteRefused`] and the file is left untouched.
    /// Test: see `tests::test_save_chunks_roundtrip`, and
    /// `quarantined_shutdown_flush_does_not_destroy_chunks_json` in
    /// `tests/quarantine_durable_writes_4226.rs` for the quarantine guard;
    /// `tests::snapshot_guard_7920` for the overwrite guard.
    pub async fn save_chunks_to_disk(&self, path: &std::path::Path) -> Result<()> {
        // #4226: a write-quarantined index's in-memory corpus is empty because
        // the durable corpus never opened — writing it out would replace the
        // legacy chunks.json snapshot with nothing. The guard sits on the
        // primitive, not only on `flush_corpus_to_disk`, so no future caller
        // can reopen the hole.
        if self.refuse_durable_write("save_chunks_to_disk", &path.display().to_string()) {
            return Ok(());
        }
        // Snapshot under read locks, then drop them before doing I/O so
        // concurrent searches never block on the JSON serialize.
        let chunks_vec: Vec<RawChunk> = {
            let chunks = self.chunks.read().await;
            chunks.values().cloned().collect()
        };
        let entities_vec: Vec<(String, Vec<RawEntity>)> = {
            let entities = self.entities.read().await;
            entities
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        let snapshot = ChunkSnapshot {
            version: 1,
            chunks: chunks_vec,
            entities: entities_vec,
        };
        // #7920: refuse an empty or foreign corpus over a populated snapshot —
        // the shutdown flush resolves `path` at shutdown, not at load.
        // #7980: the writer shape decides whether an UNREADABLE file may be
        // moved aside — a legacy index's own corpus may self-heal one, a
        // stand-in's may not.
        self.snapshot_guard.check_overwrite(
            &self.index_id,
            path,
            snapshot.chunks.len(),
            self.snapshot_writer_shape(),
        )?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create parent of {}", path.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec(&snapshot).context("serialize chunk corpus snapshot")?;
        std::fs::write(&tmp, &bytes).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
        self.snapshot_guard.mark_owned(path);
        Ok(())
    }

    /// Restore the chunk corpus + entities from a previous snapshot. After
    /// load, rebuilds BM25 + the symbol graph so the search pipeline is
    /// immediately usable. The HNSW vectors must be restored separately via
    /// `UsearchStore::load_from` before this is called.
    ///
    /// Why (issue #85): the daemon's `restore_indexes` startup hook calls
    /// this so registered indexes come back warm without re-embedding.
    /// What: thin wrapper over [`Self::restore_chunk_snapshot`] returning the
    /// number of distinct chunks restored.
    /// Test: see `tests::test_save_chunks_roundtrip`.
    pub async fn load_chunks_from_disk(&self, path: &std::path::Path) -> Result<usize> {
        self.restore_chunk_snapshot(path).await.map(|r| r.restored)
    }

    /// Restore a `chunks.json` snapshot and report what was restored.
    ///
    /// Why (#7923): the chunks.json → redb migration logged the snapshot's
    /// entry count as "restored", while the corpus keeps one row per id, and a
    /// corrupt snapshot returned `Ok(0)` — which let the migration stamp
    /// schema v1 and never read the file again.
    /// What: reads the JSON snapshot, repopulates `chunks` + `entities`,
    /// refills BM25, then rebuilds the symbol graph. A missing file is
    /// `Ok(SnapshotRestore::default())`; an unreadable or corrupt file is
    /// `Err`. Entries repeating an earlier id are counted in `duplicate_ids`
    /// and logged with a reason; the last one wins, as before.
    /// Test: `migrations::tests::json_migration_seeds_every_unique_chunk_and_reports_duplicate_ids`,
    /// `json_migration_fails_on_corrupt_snapshot_and_keeps_it`.
    pub async fn restore_chunk_snapshot(&self, path: &std::path::Path) -> Result<SnapshotRestore> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SnapshotRestore::default());
            }
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        // #7923: a corrupt snapshot is a failure, never an empty corpus.
        let snapshot: ChunkSnapshot = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "chunk snapshot at {} is corrupt — refusing to treat it as empty (#7923)",
                path.display()
            )
        })?;
        // #7923: the corpus is keyed by id, so repeated ids collapse to one row.
        let duplicate_ids = {
            let mut seen = std::collections::HashSet::with_capacity(snapshot.chunks.len());
            let dups: Vec<&str> = snapshot
                .chunks
                .iter()
                .filter(|c| !seen.insert(c.id.as_str()))
                .map(|c| c.id.as_str())
                .collect();
            if !dups.is_empty() {
                tracing::warn!(
                    index_id = %self.index_id,
                    count = dups.len(),
                    sample = ?dups.iter().take(5).collect::<Vec<_>>(),
                    "chunk snapshot {} repeats chunk ids; the corpus holds one row per \
                     id, so the later entry replaces the earlier one (#7923)",
                    path.display()
                );
            }
            dups.len()
        };

        // #7920: this in-memory corpus now describes `path`, so a later write
        // back to it is a legitimate update rather than a foreign overwrite.
        // The mark precedes the publish phases below and stays correct there:
        // it is process-local (never durable), nothing after it can fail, and a
        // writer racing the publish reads a chunk count that only ever moves
        // from the pre-restore value to the full restored one — each phase
        // publishes under one write lock — so it is refused on the empty-corpus
        // arm rather than writing a partial snapshot.
        self.snapshot_guard.mark_owned(path);
        let total = snapshot.chunks.len() - duplicate_ids;
        // Phase 1: refill BM25 from the restored corpus before publishing the
        // chunks map so concurrent reads can't observe a half-state.
        let dropped = self.refill_bm25(&snapshot.chunks).await;
        // #12809: one warning per load, not one per process.
        crate::core::bm25::warn_load_truncation(&self.index_id, "snapshot restore", total, dropped);
        // Phase 2: publish chunks under a single write lock.
        {
            let mut corpus = self.chunks.write().await;
            for chunk in snapshot.chunks {
                corpus.insert(chunk.id.clone(), chunk);
            }
        }
        // Phase 3: publish entities.
        {
            let mut emap = self.entities.write().await;
            for (file, ents) in snapshot.entities {
                emap.insert(file, ents);
            }
        }
        // Phase 4: rebuild the symbol graph so KG expansion works on the
        // restored corpus immediately. Cheap relative to re-embedding.
        // Issue #313 / #2984 (Phase 0): a skip_kg index must never pay the
        // rebuild cost here either — this is the legacy JSON-snapshot warm-
        // boot fallback, the sibling of `load_or_rebuild_symbol_graph`'s redb
        // path below, and must honor the same flag.
        if self.skip_kg {
            tracing::info!(
                "index '{}': skip_kg=true — skipping symbol graph rebuild after \
                 chunks.json restore (refs #2984)",
                self.index_id
            );
        } else {
            self.rebuild_symbol_graph().await;
        }
        tracing::info!(
            "restored {} chunks for index '{}' from {}",
            total,
            self.index_id,
            path.display()
        );
        Ok(SnapshotRestore {
            restored: total,
            duplicate_ids,
        })
    }

    /// Restore the chunk corpus + entities from the durable redb store
    /// (issue #28). Counterpart of [`Self::load_chunks_from_disk`], which read
    /// the legacy `chunks.json` snapshot.
    ///
    /// Why: redb replaces the full-rewrite JSON snapshot. The warm-boot path
    /// calls this first; only when the redb corpus is empty (a fresh install,
    /// or the first boot after upgrading from a JSON-snapshot build) does the
    /// caller fall back to [`Self::load_chunks_from_disk`] for a one-time
    /// migration read.
    /// What: reads every chunk + entity row from `CorpusStore` on a blocking
    /// worker (redb's API is sync), refills BM25, publishes `chunks` +
    /// `entities`, and rebuilds the symbol graph — mirroring the JSON path's
    /// four-phase publish. Returns the number of chunks restored. A `None`
    /// corpus store (test indexer) or an empty store yields `Ok(0)` so the
    /// caller cleanly falls through to the JSON migration branch.
    ///
    /// Issue #3684: chunks are sorted by their stable `id` before the
    /// cap-truncated BM25 upsert loop below, identically to
    /// `idle_evict::spawn_detached_rehydrate`'s post-eviction rehydrate — so
    /// warm boot and a post-eviction rehydrate agree on the same surviving
    /// BM25 subset for an over-cap corpus, instead of each depending on
    /// redb's (unrelated, cycle-dependent) B-tree iteration order.
    /// #14256: logs the time of each stage.
    /// Test: `tests::test_corpus_store_roundtrip`,
    /// `a_cold_load_logs_the_time_of_each_stage`.
    pub async fn load_chunks_from_redb(&self) -> Result<usize> {
        let Some(corpus) = self.corpus.clone() else {
            return Ok(0);
        };
        #[cfg(test)]
        {
            let mut armed = super::corpus_fault::TEST_FAIL_NEXT_LOAD
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(i) = armed.iter().position(|id| *id == self.index_id) {
                armed.swap_remove(i);
                anyhow::bail!("test: armed corpus load failure");
            }
        }
        // #10209: no write may land between this scan and its publish.
        let scan_gate = self.corpus_scan_gate.write().await;
        // redb's transaction API is synchronous; do the (potentially large)
        // deserialize on a blocking worker so we don't pin a runtime thread.
        let ((chunks, entities), stage_ms) =
            tokio::task::spawn_blocking(move || -> Result<(RestoredCorpus, [u64; 3])> {
                let mut lap = Instant::now();
                let mut chunks = corpus.load_all_chunks()?;
                let scan_ms = lap_ms(&mut lap);
                // Issue #3684: see the doc comment above — stable id order makes
                // the BM25 cap truncation deterministic across warm boot,
                // ingest, and post-eviction rehydrate.
                chunks.sort_by(|a, b| a.id.cmp(&b.id));
                let sort_ms = lap_ms(&mut lap);
                let entities = corpus.load_all_entities()?;
                let entities_ms = lap_ms(&mut lap);
                Ok(((chunks, entities), [scan_ms, sort_ms, entities_ms]))
            })
            .await
            .context("redb corpus load task panicked")??;

        let total = chunks.len();
        if total == 0 {
            return Ok(0);
        }
        // Phase 1: refill BM25 before publishing chunks so concurrent reads
        // can't observe a half-state (mirrors `load_chunks_from_disk`).
        let mut lap = Instant::now();
        let dropped = self.refill_bm25(&chunks).await;
        let bm25_ms = lap_ms(&mut lap);
        // #12809: one warning per load, not one per process.
        crate::core::bm25::warn_load_truncation(&self.index_id, "warm boot", total, dropped);
        // Phase 2: publish chunks.
        {
            let mut corpus_map = self.chunks.write().await;
            for chunk in chunks {
                corpus_map.insert(chunk.id.clone(), chunk);
            }
        }
        // Phase 3: publish entities.
        {
            let mut emap = self.entities.write().await;
            for (file, ents) in entities {
                emap.insert(file, ents);
            }
        }
        drop(scan_gate);
        let publish_ms = lap_ms(&mut lap);
        // Phase 4: bring the symbol graph back online. Issue #41 phase 2:
        // prefer the persisted graph (O(nodes + edges) load) over a full
        // `build_from_chunks` rebuild (O(N chunks)). A `None`/empty persisted
        // graph (fresh redb, never-saved) falls through to the rebuild path
        // so first-boot still produces a working KG.
        self.load_or_rebuild_symbol_graph().await;
        let [scan_ms, sort_ms, entities_ms] = stage_ms;
        // #14256: where a cold load spent its time.
        tracing::info!(
            index_id = %self.index_id,
            scan_ms,
            sort_ms,
            entities_ms,
            bm25_build_ms = bm25_ms,
            publish_ms,
            graph_ms = lap_ms(&mut lap),
            chunks = total,
            "corpus load stages"
        );
        tracing::info!(
            "restored {} chunks for index '{}' from redb corpus",
            total,
            self.index_id
        );
        Ok(total)
    }

    /// Upsert `chunks` into BM25 under one write guard; returns how many the
    /// corpus cap refused.
    ///
    /// Why: #12809 — the plain upsert counted nothing, so a warm boot over the
    /// cap could not report its own drop.
    /// What: `upsert_document_reporting` per chunk, in the given order.
    /// Test: `warm_boot_and_rehydrate_each_warn_on_bm25_truncation`.
    async fn refill_bm25(&self, chunks: &[RawChunk]) -> usize {
        let mut bm25 = self.bm25.write().await;
        chunks
            .iter()
            .filter(|c| !bm25.upsert_document_reporting(&c.id, &Self::bm25_doc_text(c)))
            .count()
    }

    /// Warm-boot helper: load the persisted KG when present, otherwise fall
    /// back to a full `rebuild_symbol_graph` (issue #41 phase 2).
    ///
    /// Why: cold-start cost of `build_from_chunks` on a 100k-chunk corpus is
    /// the dominant non-embedding cost of a warm-boot. Loading the persisted
    /// graph collapses that to a redb read; the rebuild is only paid on the
    /// genuine first-boot (when nothing has been saved yet) or after a schema
    /// migration that clears `KG_NODES_TABLE`.
    ///
    /// Issue #313 / #2984 (Phase 0): `skip_kg` is checked FIRST, before
    /// touching the corpus at all. Previously this method ran unconditionally
    /// at warm-boot, so a `skip_kg=true` index whose graph was persisted
    /// before the flag was set (or whose corpus had grown chunks since)
    /// still paid the full load — or the even more expensive
    /// `rebuild_symbol_graph` — on every daemon restart, silently defeating
    /// the flag's entire purpose (avoid the ~50-100 MB/index petgraph heap
    /// cost). The flag previously only gated reindex Phase-3
    /// (`service/reindex/finish.rs`) and stage reporting
    /// (`service/warm_boot/stages.rs`); this is the third and final gate.
    /// This is a pure soft-off per the locked #2984 design: on-disk KG
    /// tables in the corpus redb are never touched here — only the in-memory
    /// load/rebuild is skipped. `self.symbol_graph` is left at the empty
    /// `SymbolGraph::new()` installed by `CodeIndexer::new`.
    /// What: if `self.skip_kg`, logs and returns immediately — neither the
    /// persisted-graph load nor the from-chunks rebuild runs. Otherwise, if a
    /// `CorpusStore` is wired, calls `SymbolGraph::load_from_corpus` on a
    /// blocking worker. On `Ok(Some)` installs that graph directly; on
    /// `Ok(None)` or `Err` (logged at `warn`) falls back to
    /// `rebuild_symbol_graph`. #8959: a durable dirty mark (deferred writes
    /// the persisted graph misses) installs the loaded graph AND marks it
    /// stale, so the graph-refresh ticker rebuilds it
    /// (`a_deferred_rebuild_survives_a_reopen`).
    /// Test: `core::indexer::tests::branch_and_corpus::skip_kg_true_warm_boot_never_loads_persisted_graph`
    /// and `skip_kg_true_skips_rebuild_fallback_when_no_corpus_wired` cover
    /// the new guard; `skip_kg_false_warm_boot_still_loads_persisted_graph`
    /// covers the unchanged `skip_kg=false` behaviour; the symbol-graph
    /// round-trip itself is unit-tested in `core::symbol_graph::tests`.
    pub(super) async fn load_or_rebuild_symbol_graph(&self) {
        if self.skip_kg {
            tracing::info!(
                "warm-boot: skip_kg=true for '{}' — skipping symbol graph load/rebuild \
                 (refs #2984)",
                self.index_id
            );
            return;
        }
        let Some(corpus) = self.corpus.clone() else {
            self.rebuild_symbol_graph().await;
            return;
        };
        let index_id = self.index_id.clone();
        let join = tokio::task::spawn_blocking(move || {
            // #8959: read the durable stale mark in the same worker.
            let dirty = corpus.kg_graph_dirty();
            (
                dirty,
                crate::core::symbol_graph::SymbolGraph::load_from_corpus(&corpus),
            )
        })
        .await;
        // #8959: seed the write generation before any rebuild below can run,
        // so that rebuild (or the scheduled one) clears the stored mark.
        let join = join.map(|(dirty, load)| (self.adopt_graph_dirty_mark(&dirty), load));
        match join {
            Ok((stale, Ok(Some(graph)))) => {
                tracing::info!(
                    "warm-boot: loaded persisted symbol graph for '{index_id}' \
                     ({} nodes / {} edges, stale={stale})",
                    graph.node_count(),
                    graph.edge_count()
                );
                *self.symbol_graph.write().await = std::sync::Arc::new(graph);
                if stale {
                    // #8959: deferred writes the persisted graph misses; the
                    // graph-refresh ticker rebuilds it like any other.
                    self.mark_symbol_graph_stale();
                }
            }
            Ok((_, Ok(None))) => {
                tracing::info!(
                    "warm-boot: no persisted KG for '{index_id}' — \
                     rebuilding from chunk corpus"
                );
                self.rebuild_symbol_graph().await;
            }
            Ok((_, Err(e))) => {
                tracing::warn!(
                    "warm-boot: KG load for '{index_id}' failed ({e}) — \
                     falling back to rebuild_symbol_graph"
                );
                self.rebuild_symbol_graph().await;
            }
            Err(e) => {
                tracing::warn!(
                    "warm-boot: KG load task panicked for '{index_id}' ({e}) — \
                     falling back to rebuild_symbol_graph"
                );
                self.rebuild_symbol_graph().await;
            }
        }
    }

    /// Soft-disable the in-memory symbol graph (issue #2984 Phase 1: runtime
    /// KG component toggle).
    ///
    /// Why: `PATCH /indexes/:id/config { kg: false }` must release the KG's
    /// in-memory heap cost (petgraph `DiGraph`, ~50–100 MB/index) immediately
    /// — matching the locked design's soft-disable contract (D2): on-disk KG
    /// tables in the corpus redb are never touched, only the in-memory graph
    /// is dropped. Re-enabling later calls [`Self::catch_up_symbol_graph`] to
    /// reload it.
    /// What: replaces `self.symbol_graph` with a fresh, empty `SymbolGraph`.
    /// Test: `core::indexer::tests::branch_and_corpus::runtime_kg_disable_clears_symbol_graph_in_memory`.
    pub async fn clear_symbol_graph_in_memory(&self) {
        *self.symbol_graph.write().await = std::sync::Arc::new(SymbolGraph::new());
    }

    /// Public entry point for the runtime KG re-enable catch-up path (issue
    /// #2984 Phase 1): reuses the exact "cheap load, fallback rebuild" logic
    /// warm-boot already uses via [`Self::load_or_rebuild_symbol_graph`].
    ///
    /// Why: `load_or_rebuild_symbol_graph` is `pub(super)`-scoped to
    /// `core::indexer` (it also gates on `self.skip_kg`, which is only
    /// meaningful at warm-boot); the `PATCH /indexes/:id/config` handler lives
    /// in `service::server` and needs the identical "try the cheap persisted
    /// load, fall back to a full rebuild" behaviour without duplicating it.
    /// Callers MUST have already flipped `self.skip_kg` to `false` (or be
    /// calling in a context where the flag doesn't apply) before invoking
    /// this — the delegate's `skip_kg` guard would otherwise no-op.
    /// What: delegates to `load_or_rebuild_symbol_graph`.
    /// Test: `core::indexer::tests::branch_and_corpus::runtime_kg_catch_up_prefers_load_from_corpus`
    /// and `runtime_kg_catch_up_falls_back_to_rebuild_without_corpus`.
    pub async fn catch_up_symbol_graph(&self) {
        self.load_or_rebuild_symbol_graph().await;
    }

    /// Rebuild the in-memory BM25 index and `chunks` HashMap from scratch using
    /// the durable redb corpus as the authoritative source.
    ///
    /// Why (issue #402 / M002): after M002 rewrites chunk IDs and file paths in
    /// redb from absolute to root-relative, the live BM25 index and in-memory
    /// `chunks` map still hold the stale absolute-path keys. Any search that
    /// runs after M002 completes calls `fetch_chunks_for_ids` with the old
    /// absolute IDs, which are no longer present in redb — producing 0 results.
    /// Calling this method immediately after M002's redb write resolves the
    /// mismatch by atomically replacing both structures with the relative-path
    /// corpus.
    ///
    /// What: clears BM25 and the in-memory `chunks` map under their write locks,
    /// then replays every row from the durable corpus (same four-phase sequence
    /// as `load_chunks_from_redb`). On an empty or absent corpus the method is a
    /// safe no-op.
    ///
    /// Test: covered by `test_m002_refresh_live_indices_after_path_rewrite` in
    /// `indexer::tests`.
    pub async fn refresh_live_indices_from_corpus(&self) -> Result<usize> {
        let Some(corpus) = self.corpus.clone() else {
            return Ok(0);
        };
        // #10209: no write may land between this scan and its publish.
        let _scan_gate = self.corpus_scan_gate.write().await;
        // Load the updated corpus on a blocking worker.
        let (chunks, entities) = tokio::task::spawn_blocking(move || -> Result<RestoredCorpus> {
            let chunks = corpus.load_all_chunks()?;
            let entities = corpus.load_all_entities()?;
            Ok((chunks, entities))
        })
        .await
        .context("refresh_live_indices: load task panicked")??;

        let total = chunks.len();
        if total == 0 {
            return Ok(0);
        }

        // Phase 1: atomically replace BM25. Clear first so stale absolute-path
        // postings cannot linger alongside the new relative-path ones.
        {
            let mut bm25 = self.bm25.write().await;
            // #5828: reconstruct the trusty-search wrapper, not the shared scorer.
            *bm25 = crate::core::bm25::CodeBm25Index::new();
            for chunk in &chunks {
                let text = Self::bm25_doc_text(chunk);
                bm25.upsert_document(&chunk.id, &text);
            }
        }
        // Phase 2: atomically replace the in-memory chunks map. Draining and
        // re-inserting under a single write lock keeps concurrent readers from
        // observing a half-replaced map.
        {
            let mut corpus_map = self.chunks.write().await;
            corpus_map.clear();
            for chunk in chunks {
                corpus_map.insert(chunk.id.clone(), chunk);
            }
        }
        // Phase 3: replace entities.
        {
            let mut emap = self.entities.write().await;
            emap.clear();
            for (file, ents) in entities {
                emap.insert(file, ents);
            }
        }
        // Phase 4: the chunk map was just repopulated (not evicted), so clear
        // the eviction flag so ensure_chunks_loaded doesn't overwrite our work
        // with a stale redb read on the next query.
        self.chunks_evicted
            .store(false, std::sync::atomic::Ordering::Release);
        tracing::info!(
            "index '{}': refreshed live BM25 + chunks from corpus ({total} chunks, \
             post-M002 relative-path sync)",
            self.index_id
        );
        Ok(total)
    }

    /// One-time migration: copy a legacy `chunks.json` snapshot into the redb
    /// corpus store (issue #28).
    ///
    /// Why: daemons upgraded from a JSON-snapshot build have a populated
    /// `chunks.json` but an empty `index.redb`. After the warm-boot path reads
    /// the JSON snapshot into memory it calls this to seed redb so every
    /// subsequent restart uses the fast redb path and the JSON file becomes
    /// inert. #7923: a failure is returned, not only logged — a swallowed
    /// failure let the migration runner stamp schema v1 over an empty redb, so
    /// the snapshot was never read again.
    /// What: snapshots the current in-memory `chunks` + `entities` under read
    /// locks, writes them to the `CorpusStore` in one transaction on a blocking
    /// worker, and returns the migrated count. `Err` when no store is wired,
    /// the store already holds rows (#8134), the write fails, or redb then
    /// holds fewer rows than were migrated.
    /// Test: `tests::branch_and_corpus::test_corpus_store_migrates_from_json`,
    /// `migrations::tests::migrate_corpus_to_redb_without_a_store_is_an_error`,
    /// `migrations::tests::migrate_corpus_to_redb_never_overwrites_a_populated_store`,
    /// `migrations::tests::ensure_all_migrated_rejects_a_short_write`.
    pub async fn migrate_corpus_to_redb(&self) -> Result<usize> {
        let corpus = self.corpus.clone().with_context(|| {
            format!(
                "index '{}': no durable corpus store is wired — nothing to migrate into (#7923)",
                self.index_id
            )
        })?;
        let chunks: Vec<RawChunk> = {
            let g = self.chunks.read().await;
            g.values().cloned().collect()
        };
        let entities: Vec<(String, Vec<RawEntity>)> = {
            let g = self.entities.read().await;
            g.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        if chunks.is_empty() {
            return Ok(0);
        }
        let total = chunks.len();
        let index_id = self.index_id.clone();
        // Issue #29: write chunks + entities in one atomic redb transaction so
        // a crash mid-migration never leaves the two tables inconsistent.
        let stored = tokio::task::spawn_blocking(move || -> Result<usize> {
            // #8134: a migration seeds an empty store. Re-read the durable
            // count at the write itself, so no id can overwrite a live row.
            let existing = corpus.chunk_count()?;
            anyhow::ensure!(
                existing == 0,
                "the durable corpus already holds {existing} chunk rows — refusing to \
                 overwrite them from a legacy snapshot (#8134)"
            );
            corpus.upsert_batch(&chunks, &entities)?;
            corpus.chunk_count()
        })
        .await
        .context("redb corpus migration task panicked")?
        .with_context(|| format!("index '{index_id}': redb corpus migration failed"))?;
        // #7923: the migrated count must be what redb now serves.
        ensure_all_migrated(&index_id, total, stored)?;
        tracing::info!("index '{index_id}': migrated {total} chunks from chunks.json to redb");
        Ok(total)
    }

    /// Flush the chunk corpus durably on shutdown, picking the right backend.
    ///
    /// Why (issue #28): the shutdown hook must persist the corpus, but the
    /// path differs by backend. A redb-backed index has already committed
    /// every batch transactionally, so shutdown only needs a final consistency
    /// sweep (re-upserting the in-memory map covers the rare case of an
    /// in-flight batch whose redb write lost a race with SIGTERM) — crucially
    /// **without** the full-rewrite JSON encode that triggered the
    /// memory-explosion. A legacy index (no `CorpusStore`) still needs the
    /// JSON snapshot at `path`.
    /// What: when a `CorpusStore` is wired, snapshots the in-memory corpus and
    /// upserts it into redb in a single atomic transaction (issue #29);
    /// otherwise delegates to `save_chunks_to_disk`.
    ///
    /// Issue #4226: the `None` arm below is not only the legacy-index case —
    /// it is also the write-quarantine case, because
    /// `corpus_open_failed ⇒ corpus == None`. Before the guard, the shutdown
    /// flush of a quarantined index landed here and wrote its empty in-memory
    /// corpus over `chunks.json`, which the warm-boot
    /// `chunks.json → index.redb` migration still reads.
    /// Test: covered by the corpus roundtrip integration test plus the
    /// existing shutdown integration test;
    /// `quarantined_shutdown_flush_does_not_destroy_chunks_json` covers the
    /// quarantine guard.
    pub async fn flush_corpus_to_disk(&self, path: &std::path::Path) -> Result<()> {
        // #4226: refuse the whole flush, not just its JSON arm — a quarantined
        // index performs no durable write of any kind.
        if self.refuse_durable_write("flush_corpus_to_disk", &path.display().to_string()) {
            return Ok(());
        }
        let Some(corpus) = self.corpus.clone() else {
            // Legacy path: no redb store wired — write the JSON snapshot.
            return self.save_chunks_to_disk(path).await;
        };
        let chunks: Vec<RawChunk> = {
            let g = self.chunks.read().await;
            g.values().cloned().collect()
        };
        let entities: Vec<(String, Vec<RawEntity>)> = {
            let g = self.entities.read().await;
            g.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        // Issue #29: one atomic transaction covering both tables so a crash
        // during the shutdown flush never leaves chunks and entities torn.
        tokio::task::spawn_blocking(move || -> Result<()> {
            corpus.upsert_batch(&chunks, &entities)
        })
        .await
        .context("redb corpus shutdown-flush task panicked")?
    }
}
