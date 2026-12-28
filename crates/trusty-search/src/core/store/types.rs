//! Core types and the abstract `VectorStore` trait.
//!
//! Why: decouples the indexer from any specific ANN backend so we can swap
//! implementations (mocks for tests, remote services for sharding) without
//! touching call sites.
//! What: defines `VectorHit`, the `VectorStore` async trait, and the private
//! `StoreKeyMap` sidecar type used for HNSW persistence.
//! Test: see `super::tests` — all `VectorStore` behaviour is exercised
//! through `UsearchStore`.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// What one successful write-cooldown demotion reclaimed (issue #6826).
///
/// Why: the caller that logs the demotion is the idle ticker, which knows the
/// index id but not the snapshot; the store knows the snapshot but not the id.
/// Handing these three readings back lets the ticker write one line naming
/// both.
/// What: `snapshot_bytes` is the on-disk snapshot's size — the serialized form
/// of exactly the heap arena that was released, and the only derivable proxy
/// for it, since usearch exposes no heap-usage reading. `elapsed_ms` covers
/// the save AND the re-view.
/// Test: `store::tests::test_demote_after_write_cooldown_persists_and_views`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DemoteStats {
    /// Vectors in the graph at the moment it was re-viewed.
    pub vectors: usize,
    /// Size of the on-disk snapshot the store was re-viewed from.
    pub snapshot_bytes: u64,
    /// Wall-clock cost of the save plus the re-view.
    pub elapsed_ms: u64,
}

/// Sidecar JSON written alongside the usearch binary snapshot, capturing the
/// `chunk_id → u64 key` mapping (and the `next_key` counter) so a restored
/// index can translate HNSW matches back into chunk ids.
///
/// Why: usearch persists vectors + graph + keys, but only as `u64`s. We
/// allocate string→u64 mappings ourselves in `UsearchStore::id_to_key`, so
/// without this sidecar the loaded index would have orphaned keys.
/// What: `id_to_key` is the authoritative mapping; `next_key` is the
/// monotonic counter so post-restore inserts never collide with restored
/// keys.
/// Test: `tests::test_save_load_roundtrip` exercises this.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StoreKeyMap {
    pub(super) id_to_key: HashMap<String, u64>,
    pub(super) next_key: u64,
    pub(super) dim: usize,
    /// #9450: removals plus replacements since the graph was last rebuilt.
    /// Absent in a pre-#9450 sidecar, which reads as 0.
    #[serde(default)]
    pub(super) churn: u64,
    /// #9450: the graph-heal generation this snapshot was rebuilt at. Absent
    /// (0) means the snapshot predates the heal and gets one compaction at
    /// load — see `usearch_compact::GRAPH_HEAL_EPOCH`.
    #[serde(default)]
    pub(super) heal_epoch: u32,
    /// #14095: this graph's full build is not finished; with `heal_epoch` 0
    /// its in-place repair is due. Absent reads as false. A release without
    /// this field ignores it and rebuilds the graph once on `heal_epoch` 0.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) build_open: bool,
    /// #9450: the graph file `heal_epoch` describes. A mismatch on load means
    /// the binary was not published with this sidecar, so the marker is void
    /// — see `usearch_compact::verified_heal_epoch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) graph: Option<GraphStamp>,
}

/// Identity of a published graph file: byte length and inode (#9450).
/// Test: `store::compact_9450_tests::a_crash_between_the_renames_heals_again`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct GraphStamp {
    pub(super) len: u64,
    pub(super) ino: u64,
}

#[derive(Debug, Clone)]
pub struct VectorHit {
    pub chunk_id: String,
    pub score: f32,
}

/// How a staged→live HNSW snapshot swap resolved (issue #6299).
///
/// Why: during a reindex every periodic checkpoint is written to a staging
/// file, and `UsearchStore::save` records the file it wrote as the store's
/// snapshot source. Resolving the swap makes that file vanish under the
/// store — renamed onto the live path, or deleted — so the store must be told
/// which of the two happened before it next tries to open the path it
/// recorded. The two outcomes need different repairs: after a commit the
/// bytes still exist under the live name, after an abort they are gone and
/// the live snapshot is the pre-reindex one.
/// What: the discriminator passed to [`VectorStore::resolve_staged_snapshot`].
/// Test: `service::reindex::hnsw_swap_tests::write_after_commit_swap_succeeds_when_store_was_demoted_to_staging_view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagedSwapOutcome {
    /// The staging file was renamed over the live path; the bytes the store
    /// may still be mapping are now the live snapshot.
    Committed,
    /// The staging file was deleted; the live snapshot is whatever it was
    /// before the reindex started.
    Aborted,
}

/// What one scalar-precision backfill run did, or would do (issue #6822).
///
/// Why: the backfill is a durable, one-way re-encode of an index's whole vector
/// arena, so an operator has to be able to see what it will touch BEFORE it
/// runs — which index precision is current, how many vectors, how many bytes.
/// The same record serves the dry run and the applied run, so the confirmation
/// an operator reads is literally the report of the work.
/// What: a plain serialisable record. `current` is `None` only for a scalar
/// kind [`crate::core::store_config::VectorQuant`] cannot express. `applied` is
/// `false` for a dry run AND for a no-op (already at the target precision), so
/// callers distinguish the two by `dry_run`.
/// Test: `tests/vector_quant_default_6822.rs::backfill_dry_run_reports_without_writing`.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct RequantizeReport {
    /// Precision the index holds right now, e.g. `"f32 (none)"`.
    pub current: Option<&'static str>,
    /// Precision requested, e.g. `"f16"`.
    pub target: &'static str,
    /// Vectors the live index holds.
    pub vectors: usize,
    /// Keys the key map named that the graph could not return; skipped.
    pub missing: usize,
    /// On-disk snapshot bytes before the run; `None` when no snapshot exists.
    pub bytes_before: Option<u64>,
    /// On-disk snapshot bytes after the run; equals `bytes_before` when nothing
    /// was written.
    pub bytes_after: Option<u64>,
    /// `true` only when the index was actually converted and published.
    pub applied: bool,
    /// `true` when this run was a report-only dry run.
    pub dry_run: bool,
}

/// Answers "is a staged reindex running for this index?" (issue #9450). The
/// load heal consults it so it never writes the live snapshot mid-reindex.
pub type ReindexProbe = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// When a graph compaction runs (issue #9450).
///
/// Why: M005 compacts after dropping orphans whatever the churn count says;
/// the periodic persist and the idle sweep compact only once churn crosses
/// the threshold. One entry point serves both.
/// What: `Always` rebuilds now; `IfDue` rebuilds only when the persisted churn
/// counter has crossed `usearch_compact::compact_threshold`.
/// Test: `store::tests_9450::churn_past_the_threshold_compacts_at_the_next_persist`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    Always,
    IfDue,
    /// #14095: a full build is complete; repair the graph if it is due.
    BuildEnd,
}

/// What one graph compaction did (issue #9450).
///
/// Why: a compaction rebuilds the whole HNSW graph, so the caller logs what
/// it touched and how long writers were held off.
/// What: vector counts before and after, the churn the rebuild cleared, keys
/// the key map named that the graph could not return (skipped, as in
/// `requantize`), and the rebuild's wall time.
/// Test: `store::tests_9450::compaction_keeps_every_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompactReport {
    pub vectors_before: usize,
    pub vectors_after: usize,
    pub churn_cleared: u64,
    pub missing: usize,
    /// Keys that still miss their own query (#14095); 0 = healed.
    pub stranded: usize,
    pub elapsed_ms: u64,
}

/// Abstract vector store interface. Concrete impls (in-process HNSW today,
/// possibly remote tomorrow) plug in here so the rest of the indexer never
/// imports `usearch` directly.
///
/// Why: Decouples the indexer from any specific ANN backend so we can swap
/// implementations (mocks for tests, remote services for sharding) without
/// touching call sites.
/// What: Async upsert/search/remove/len over `(String chunk_id, Vec<f32>)`.
/// Test: See `UsearchStore` tests below — exercise upsert, search ordering,
/// remove, and len through this trait.
#[async_trait]
#[allow(clippy::len_without_is_empty)]
pub trait VectorStore: Send + Sync {
    async fn upsert(&self, id: &str, embedding: Vec<f32>) -> Result<()>;
    async fn search(&self, query: &[f32], top_k: usize) -> Result<Vec<VectorHit>>;
    async fn remove(&self, id: &str) -> Result<()>;
    async fn len(&self) -> Result<usize>;

    /// How many times this store promoted an mmap view to a heap copy (#10195).
    ///
    /// Why: a search that ran while a write promoted the graph paid for it,
    /// and the search log reports that. What: a monotonic count; `0` for a
    /// store with no view mode. Test: `search_reports_per_stage_timings_in_log_and_meta`.
    fn promotions(&self) -> u64 {
        0
    }

    /// The snapshot file this store serves its graph from as an mmap view,
    /// or `None` when the graph is on the heap or the store has no file
    /// (#10193).
    ///
    /// Why: the query path reads an idle view's file ahead of its traversal,
    /// so the traversal does not take one random page fault per graph node.
    /// What: `None` by default; `UsearchStore` answers its `hnsw_path` while
    /// it is a view. Test: `an_idle_view_store_prefaults_once_per_idle_query`.
    async fn view_snapshot_path(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Predicate-scoped nearest-neighbour search (issue #3401).
    ///
    /// Why: a caller-supplied path/repo filter must not lose recall to
    /// `top_k` truncation. For an approximate index that means the predicate
    /// has to be evaluated DURING traversal, not after — a chunk id ranked
    /// far outside a raw-similarity `top_k` window by cosine distance alone
    /// can still be the closest (or only) match once scoped to a repo, and no
    /// over-fetch factor can guarantee catching it in general.
    ///
    /// Takes the filter as plain data (`path_prefix` / `repos`) rather than a
    /// `dyn Fn` closure: `UsearchStore`'s override needs to call
    /// `usearch::Index::filtered_search`'s synchronous `Fn(Key) -> bool`
    /// callback from inside an `#[async_trait]` method, and a `&dyn Fn(&str)
    /// -> bool` parameter threaded through `async_trait`'s generated
    /// lifetime elision ties the callback's `&str` argument lifetime to the
    /// parameter's own — plain borrowed data sidesteps that entirely, and it
    /// is all either side actually needs (see `path_match::matches_chunk_id`).
    /// What: default implementation is a best-effort fallback for backends
    /// that cannot push a predicate into traversal — it over-fetches
    /// (`top_k * 50`, capped) via plain [`Self::search`] and filters
    /// client-side. This CAN still miss a match ranked beyond the over-fetch
    /// window; it exists only so the trait stays total for mock/test stores
    /// that never carry a real path filter. [`super::usearch_impl`]'s
    /// `UsearchStore` overrides this with genuine predicate-pushed traversal
    /// via `usearch::Index::filtered_search`, which is the only
    /// implementation this crate actually relies on for correctness.
    /// Test: `UsearchStore` — `test_filtered_search_finds_match_ranked_below_top_k`.
    ///
    /// `shapes` (#6581) is the caller index's chunk-id policy — see
    /// [`crate::core::chunk_id::ChunkIdShapes`]. It reaches the predicate so a
    /// pre-M005 index still matches its own legacy named ids and a migrated one
    /// does not.
    async fn search_filtered(
        &self,
        query: &[f32],
        top_k: usize,
        path_prefix: Option<&str>,
        repos: &[String],
        shapes: crate::core::chunk_id::ChunkIdShapes,
    ) -> Result<Vec<VectorHit>> {
        let overfetch = top_k.saturating_mul(50).max(top_k).min(100_000);
        let hits = self.search(query, overfetch).await?;
        let mut out = Vec::with_capacity(top_k.min(hits.len()));
        for hit in hits {
            if super::path_match::matches_chunk_id(
                hit.chunk_id.as_str(),
                path_prefix,
                repos,
                shapes,
            ) {
                out.push(hit);
                if out.len() >= top_k {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Bulk-upsert many `(chunk_id, embedding)` pairs.
    ///
    /// Why: per-chunk `upsert` acquires three write locks (`id_to_key`,
    /// `key_to_id`, `index`) for each call. On a 115k-chunk index that's
    /// ~345k lock round-trips and serializes the entire embed pipeline behind
    /// the HNSW write lock. Concrete impls should override to do all key
    /// allocation and all HNSW writes under a single lock acquisition each.
    /// What: default implementation loops over `upsert` so non-Usearch backends
    /// keep working; `UsearchStore` overrides for the fast path.
    /// Test: see `test_upsert_batch_inserts_all` in this module.
    async fn upsert_batch(&self, items: &[(String, Vec<f32>)]) -> Result<()> {
        for (id, vec) in items {
            self.upsert(id, vec.clone()).await?;
        }
        Ok(())
    }

    /// Remove every id in `ids`; every id is tried (#10303).
    ///
    /// Why: `UsearchStore` writes one tombstone file per call in view mode
    /// instead of one per id. What: the default loops over `remove` and
    /// returns the first failure with the count that failed.
    /// Test: `store::tombstones_10303_tests::remove_many_writes_one_tombstone_file_for_the_batch`.
    async fn remove_many(&self, ids: &[String]) -> Result<()> {
        let mut failed = 0usize;
        let mut first: Option<anyhow::Error> = None;
        for id in ids {
            if let Err(e) = self.remove(id).await {
                failed += 1;
                first.get_or_insert(e);
            }
        }
        match first {
            None => Ok(()),
            Some(e) => Err(e.context(format!("{failed} of {} vector deletes failed", ids.len()))),
        }
    }

    /// Persist this store to disk. Default = no-op (in-memory backends).
    ///
    /// Why: lets `CodeIndexer::save_to_disk` call through a `dyn VectorStore`
    /// without downcasting. `UsearchStore` overrides; mock test stores keep
    /// the no-op so they round-trip without filesystem access.
    /// What: persist whatever state is needed to restore via `load_from`.
    /// Test: covered by `UsearchStore::test_save_load_roundtrip`.
    async fn save_to(&self, _path: &Path) -> Result<()> {
        Ok(())
    }

    /// [`Self::save_to`] that reports whether the snapshot was written (#14269).
    ///
    /// Why: `save_to` answers `Ok` when a data-loss guard refuses the write.
    /// What: `Ok(true)` when the file holds this store, `Ok(false)` on a refusal.
    /// Test: `a_refused_snapshot_save_stores_no_hash`.
    async fn save_to_checked(&self, path: &Path) -> Result<bool> {
        self.save_to(path).await.map(|()| true)
    }

    /// Rewrite the in-memory chunk-ID → u64 key mapping from absolute to
    /// root-relative paths, returning the number of keys rewritten.
    ///
    /// Why (M003 — issue #402 phase 2): M002 rewrites the redb corpus to
    /// relative paths but leaves `hnsw.keys.json` untouched. At query time
    /// vector search returns absolute HNSW chunk IDs, which are no longer
    /// present in redb (now relative), producing 0 vector results on every
    /// migrated legacy index. This method rewrites the in-memory `id_to_key`
    /// and `key_to_id` maps so subsequent searches emit relative IDs that
    /// match the redb corpus. Callers are responsible for persisting the
    /// updated sidecar via `save_to`. Default = no-op (mock / BM25-only stores).
    /// What: for each absolute ID that shares `root_path` as a prefix, strips
    /// the prefix to produce a relative ID, swaps the maps, and returns the
    /// count of rewritten entries. Already-relative IDs are left unchanged
    /// (idempotency). IDs that are absolute but outside `root_path` are left
    /// unchanged and logged at warn.
    /// Test: `test_rewrite_keys_to_relative` in `store::tests`.
    ///
    /// Why this is a thin wrapper (#6581): M005 rewrites the same two maps with
    /// a different mapping, and a second lock/swap implementation is exactly the
    /// kind of duplication that lets two of them drift. Both routes go through
    /// [`Self::rewrite_keys`]; only the mapping differs.
    async fn rewrite_keys_to_relative(&self, root_path: &Path) -> Result<usize> {
        self.rewrite_keys(&|id| relative_key(id, root_path)).await
    }

    /// Rewrite the in-memory chunk-ID to u64 key maps under one lock pair,
    /// returning the number of entries rewritten.
    ///
    /// Why (#6581): the `.usearch` binary is keyed by `u64` and never encodes a
    /// chunk id, so any id change — M002/M003's relativization, M005's
    /// re-chunk — is a rewrite of the JSON sidecar alone. One implementation of
    /// that lock/swap serves every such migration, and it is what lets M005 hand
    /// an existing vector to a re-chunked chunk whose text is unchanged instead
    /// of paying to embed it again.
    /// What: `remap` is called once per stored id; `Some(new_id)` replaces the
    /// entry in both maps, `None` leaves it alone (so a mapping that covers
    /// nothing is a no-op and a second pass over already-rewritten keys returns
    /// `0`). Callers persist the result with [`Self::save_to`]. Default = no-op
    /// for mock / BM25-only stores.
    /// Test: `test_rewrite_keys_applies_an_arbitrary_mapping` in `store::tests`.
    async fn rewrite_keys(
        &self,
        _remap: &(dyn for<'a> Fn(&'a str) -> Option<String> + Sync),
    ) -> Result<usize> {
        Ok(0)
    }

    /// Release every file handle and memory mapping this store holds, and
    /// refuse all later use (#8167, #8232).
    ///
    /// Why: the store is shared by `Arc`, and a clone can outlive the index's
    /// deletion (a queued deferred-embed job, an in-flight request). Dropping
    /// the registry's reference therefore does not unmap `hnsw.usearch`: the
    /// root stays busy for `umount`, and a file truncated under the mapping
    /// turns the next search into a SIGBUS that kills the daemon.
    /// What: irreversible. `UsearchStore` resets its graph (unmapping the
    /// snapshot and closing its descriptor) and answers every later search,
    /// write or save with an error rather than an empty result. Default =
    /// no-op for in-memory / mock backends, which hold no file.
    /// Test: `close_unmaps_the_view_and_refuses_every_later_use`.
    async fn close(&self) -> Result<()> {
        Ok(())
    }

    /// Demote a promoted-but-idle store back to mmap-view mode, reclaiming
    /// its heap-resident copy. Default = no-op (in-memory / mock backends
    /// have no view-vs-mutable distinction to demote between).
    ///
    /// Why (issue #2164): `UsearchStore` promotes its HNSW index to a heap
    /// copy on the first write (#709's `ensure_mutable`), and until this
    /// method existed there was no path back — every index ever written even
    /// once stayed heap-resident for the rest of the process lifetime. This
    /// is the counterpart demotion path, called from the same idle sweep
    /// that already evicts chunks/BM25/entities
    /// (`server::tickers::spawn_idle_chunk_eviction_ticker`).
    /// What: `UsearchStore` overrides to re-open its HNSW via `Index::view`
    /// when idle and clean (no unpersisted writes); mock/BM25-only stores
    /// keep this no-op. Returns `Ok(true)` when an actual demotion happened.
    /// Test: `UsearchStore` tests — `test_demote_to_view_full_cycle` et al.
    /// in `store::tests`.
    async fn demote_to_view(&self) -> Result<bool> {
        Ok(false)
    }

    /// Persist a store that HAS been written and has since been write-idle for
    /// `cooldown`, then demote it back to an mmap view (issue #6826).
    ///
    /// Why: [`Self::demote_to_view`] refuses on any store with unpersisted
    /// writes, so it never fires for an index that was actually edited — which
    /// on a developer machine is nearly all of them. This is the path that
    /// saves first and demotes second.
    /// What: default = no-op (mock / BM25-only stores hold no heap graph).
    /// `UsearchStore` overrides; see
    /// `UsearchStore::try_demote_after_write_cooldown` for the locking
    /// argument. Returns `Ok(Some(stats))` only when the store became a view.
    /// Test: `store::tests::test_demote_after_write_cooldown_*`.
    async fn persist_and_demote_after_write_cooldown(
        &self,
        _cooldown: Duration,
    ) -> Result<Option<DemoteStats>> {
        Ok(None)
    }

    /// [`Self::persist_and_demote_after_write_cooldown`] that skips the
    /// #9450 graph compaction before the save when `compact` is false.
    /// What: default delegates to the method above, ignoring `compact`.
    /// Test: `core::indexer::tests::persist_compact_9450::the_idle_persist_never_compacts_during_a_reindex`.
    async fn persist_and_demote_after_write_cooldown_with_compaction(
        &self,
        cooldown: Duration,
        _compact: bool,
    ) -> Result<Option<DemoteStats>> {
        self.persist_and_demote_after_write_cooldown(cooldown).await
    }

    /// Rebuild the vector graph so heavy remove churn cannot strand survivors
    /// (issue #9450). Writes nothing to disk; the caller's next save does.
    /// What: default = no-op (`Ok(None)`) for stores with no graph.
    /// `UsearchStore` overrides; see `UsearchStore::compact_graph_now`.
    /// Test: `store::tests_9450::churn_past_the_threshold_compacts_at_the_next_persist`.
    async fn compact_graph(&self, _mode: CompactMode) -> Result<Option<CompactReport>> {
        Ok(None)
    }

    /// Compact in the background once writes go quiet (issue #9450).
    /// Default no-op; `UsearchStore` overrides with
    /// `UsearchStore::spawn_compact_once_quiet`.
    /// Test: `core::indexer::tests::persist_compact_9450::a_commit_spawned_persist_compacts_once_writes_stop_with_the_idle_persist_off`.
    fn spawn_compact_once_quiet(
        self: std::sync::Arc<Self>,
        _index_id: String,
        _reindexing: ReindexProbe,
    ) {
    }

    /// Start the one-time background heal of a freshly loaded snapshot
    /// (issue #9450). Default no-op; `UsearchStore` overrides with
    /// `UsearchStore::spawn_heal_on_load`.
    /// Test: `service::persistence_loader::tests::build_indexer_from_entry_heals_a_legacy_snapshot_in_the_background`.
    fn spawn_heal_on_load(
        self: std::sync::Arc<Self>,
        _index_id: String,
        _reindexing: ReindexProbe,
    ) {
    }

    /// Re-point a store that recorded `staged` as its snapshot source at
    /// `live`, once a staged→live swap has resolved (issue #6299).
    ///
    /// Why: `UsearchStore::save` records the path it wrote, so every reindex
    /// checkpoint retargets the store at the staging file; an idle or
    /// memory-pressure demotion then re-views the store FROM that staging
    /// file. `service::reindex::hnsw_swap` renames or deletes it moments
    /// later, leaving the store holding a path that no longer exists — and
    /// the next write's `promote_view_to_mutable` failed `No such file or
    /// directory` on every attempt, permanently, because a failed promote
    /// never clears `is_view`. Three production indexes wedged this way.
    /// Telling the store how the swap resolved is what keeps `hnsw_path` and
    /// `is_view` truthful across it.
    /// What: default = no-op (mock / BM25-only stores record no path).
    /// `UsearchStore` overrides: a store that recorded some OTHER path is
    /// left alone; one that recorded `staged` is re-pointed at `live` after a
    /// commit, and restored from the live snapshot after an abort.
    /// Test: `UsearchStore` — `store::tests::test_resolve_staged_snapshot_*`.
    async fn resolve_staged_snapshot(
        &self,
        _staged: &Path,
        _live: &Path,
        _outcome: StagedSwapOutcome,
    ) -> Result<()> {
        Ok(())
    }

    /// Returns `true` when `id` already has a stored vector.
    ///
    /// Why (issue #2984 Phase 1 HIGH finding 3): the runtime vector-component
    /// re-enable catch-up must be genuinely incremental — the locked design
    /// decision is "incremental catch-up, never a forced full rebuild" — so
    /// `CodeIndexer::embed_deferred_chunks` needs a cheap "is this chunk
    /// already embedded?" membership test to skip content that was embedded
    /// before the vector component was disabled.
    /// What: default `false` (safe but non-incremental fallback for stores
    /// that can't answer cheaply); `UsearchStore` overrides via `id_to_key`.
    /// Prefer [`Self::contains_many`] for bulk membership checks — the
    /// default here is a single-id convenience wrapper.
    /// Test: `UsearchStore` tests — `test_contains_reports_membership`.
    async fn contains(&self, _id: &str) -> bool {
        false
    }

    /// Bulk membership check: returns which of `ids` already have a stored
    /// vector, same length/order as `ids` (issue #2984 Phase 1 HIGH finding 3).
    ///
    /// Why: a per-id `contains` call on a 100k-chunk corpus is 100k lock
    /// acquisitions; a single bulk pass avoids that.
    /// What: default implementation loops over [`Self::contains`] (correct
    /// but O(n) lock acquisitions); `UsearchStore` overrides with a single
    /// read-lock pass over `id_to_key`.
    /// Test: `UsearchStore` tests — `test_contains_many_reports_membership`.
    async fn contains_many(&self, ids: &[String]) -> Vec<bool> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.contains(id).await);
        }
        out
    }

    /// Ids this store holds that `keep` accepts (#10110).
    ///
    /// Why: a batch removal whose vector delete failed after its redb rows
    /// went has no row left to name those ids; the retry finds them here.
    /// What: default `Ok(vec![])` for a store that cannot list its ids;
    /// `UsearchStore` overrides with one read-lock pass over `id_to_key`.
    /// Test: `a_failed_vector_removal_is_an_error_and_a_retry_removes_the_orphans`.
    async fn ids_where(
        &self,
        _keep: &(dyn for<'a> Fn(&'a str) -> bool + Send + Sync),
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Scalar-precision label the LIVE store actually holds (issue #6822).
    ///
    /// Why: `GET /indexes/:id/status` must report the precision of the index
    /// that answers queries, not the `TRUSTY_VECTOR_QUANT` value the daemon
    /// happens to be running with — those differ for every index built before
    /// the #6822 default flip, which is the whole point of reporting it.
    /// What: default `None` (mock / BM25-only stores have no scalar precision);
    /// `UsearchStore` overrides by reading `Index::scalar_kind()`.
    /// Test: `tests/vector_quant_default_6822.rs::opening_an_existing_f32_snapshot_keeps_it_f32`.
    async fn vector_quant_label(&self) -> Option<&'static str> {
        None
    }

    /// Re-encode this store's vectors at `target` precision, in place
    /// (issue #6822).
    ///
    /// Why: the #6822 default flip applies at index CREATION only, so it saves
    /// nothing on an index that already exists — and a forced reindex does not
    /// help, because it upserts into the store object built at warm-boot. This
    /// is the explicit, operator-run backfill that closes that gap.
    /// What: default `Ok(None)` — "this backend has no scalar precision to
    /// convert", which a caller reports rather than treating as success.
    /// `UsearchStore` overrides via [`super::UsearchStore::requantize`]. With
    /// `dry_run` the report describes what WOULD happen and nothing is written.
    /// Test: `tests/vector_quant_default_6822.rs::backfill_converts_an_f32_index_to_f16_and_keeps_recall`.
    async fn requantize(
        &self,
        _target: crate::core::store_config::VectorQuant,
        _dry_run: bool,
    ) -> Result<Option<RequantizeReport>> {
        Ok(None)
    }
}

/// Map one absolute chunk id onto its root-relative form, or `None` to leave it.
///
/// Why (#6581): this was inlined in `UsearchStore::rewrite_keys_to_relative`
/// alongside the lock/swap it now shares with M005. Lifting it out leaves one
/// lock/swap ([`VectorStore::rewrite_keys`]) and one mapping per migration.
/// What: an already-relative id returns `None` (idempotency); an absolute id
/// under `root_path` loses that prefix as a raw string swap, preserving the
/// exact suffix bytes; an absolute id outside `root_path` returns `None` and is
/// logged at warn.
/// Test: `test_rewrite_keys_to_relative` and
/// `test_m003_skips_out_of_root_absolute_ids`.
pub fn relative_key(id: &str, root_path: &Path) -> Option<String> {
    if !Path::new(id).is_absolute() {
        return None;
    }
    // Chunk IDs are `{file_path}{suffix}`. On POSIX `:` is a valid path
    // character, so `Path::strip_prefix` treats the whole id as one path and
    // strips the root correctly; the raw string swap below then preserves the
    // suffix bytes without re-encoding them through `to_string_lossy`.
    if Path::new(id).strip_prefix(root_path).is_err() {
        tracing::warn!(
            %id,
            root = %root_path.display(),
            "HNSW key is absolute but not under root_path; skipping"
        );
        return None;
    }
    let stripped = id.strip_prefix(root_path.to_string_lossy().as_ref())?;
    Some(stripped.trim_start_matches('/').to_string())
}
