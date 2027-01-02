//! `CodeIndexer`: hybrid HNSW + BM25 + RRF search pipeline.
//!
//! Why: this is the central orchestrator that ties embeddings, vector search,
//! lexical search, and intent-based weight routing into a single `search()` call.
//! What: holds an `Embedder`, a `VectorStore`, and an in-memory chunk corpus;
//! `search()` runs both lanes in parallel, fuses with RRF, and returns the
//! top-k chunks with their fused score and per-result `match_reason`.
//! Test: see the `tests` submodule — RRF unit coverage lives in `search::rrf`,
//! and the integration test `test_search_integration` indexes 3 chunks and
//! verifies the most-relevant one ranks first.
//!
//! Module layout (issue #96 — god-object split):
//!   * `mod.rs` (this file): types, free helpers, struct definition, constructors.
//!   * `helpers`: env readers, codec helpers, and score-adjustment free functions.
//!   * `ingest`: add/index/batch parse+embed/commit pipeline.
//!   * `persist`: snapshot/restore + background incremental persist.
//!   * `files`: remove + lookup + entity-exact-match helpers.
//!   * `search`: hybrid query pipeline (HNSW + BM25 + RRF + KG + MMR).
//!   * `tests`: every test in one place so private fields stay accessible.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lru::LruCache;
use tokio::sync::RwLock;

use crate::core::bm25::CodeBm25Index;
use crate::core::chunker::RawChunk;
use crate::core::embed::Embedder;
use crate::core::entity::RawEntity;
use crate::core::store::VectorStore;
use crate::core::symbol_graph::SymbolGraph;

pub(crate) mod archive;
// #10110: batch removal by path prefix or file list.
mod batch_remove;
pub(crate) mod corpus_fault;
// #8167/#8232: closing an index's files when it is deleted.
mod delete_close;
// #10664: the embedder-identity stamp, compared at load and in status.
pub(crate) mod docs_penalty;
mod embedder_identity;
// #10664 D3b: the vector-lane block for an embedder mismatch.
pub mod vector_gate;
// #6581: the migration-in-progress window and the error a query lands on there.
mod files;
// #8266: grep's file set, read without rehydrating an evicted corpus.
mod file_set;
pub(crate) mod helpers;
// #8959/#9179: single-file writes mark the symbol graph stale; a ticker rebuilds.
pub(crate) mod graph_refresh;
mod idle_evict;
// #9450: the idle persist, detached from the indexer lock.
pub(crate) use idle_evict::lap_ms;
pub use idle_evict::WriteCooldownPersist;
mod ingest;
// #9284: named in `embed_window_stats`, read by the status report.
pub(crate) use ingest::truncation::EmbedWindowStats;
pub use ingest::window_split::deferred_split_enabled;
pub(crate) mod migration_state;
pub(crate) mod migrations;
mod persist;
pub use persist::SnapshotRestore;
// #7991: why the last staged promotion was refused rather than attempted.
pub(crate) mod promotion_state;
pub use promotion_state::PromotionDeferred;
mod persist_hnsw;
mod quarantine;
// #10209: writes and a rehydrate's scan-then-publish never interleave.
mod rehydrate_fence;
mod search;
// #12809: dated test reports count half for conceptual queries.
pub(crate) mod test_report;
// #9459: a corpus closed for a normal stop refuses later writes.
mod shutdown_detach;
// #7920: chunks.json empty/foreign-over-populated overwrite guard.
pub(crate) mod snapshot_guard;
pub use snapshot_guard::SnapshotOverwriteRefused;
pub mod typeahead;
mod types;
// #9027: warm-all rehydrates a corpus to completion.
mod warm;
// #14194: which word index is used; Tantivy only when the setting asks for it.
mod word_engine;
pub(crate) use warm::{warm_corpus, warm_corpus_untraced};
pub(crate) use word_engine::warm_words;

pub(crate) use ingest::deferred::VectorCoverage;
/// #10294: the per-wave deferred-embed driver `service::reindex` runs.
pub(crate) use ingest::deferred_stream::{finish_vector_build, run_deferred_embed};
/// Re-export for `EmbedPool::with_autotune`'s inflight-aware worker floor
/// (issue #3748 PR #3784 review finding 3) — see
/// `ingest::embed::resolve_embed_inflight`'s doc comment.
pub(crate) use ingest::embed::resolve_embed_inflight;
/// #8959: how a file removal treats a failed redb chunk delete.
pub(crate) use ingest::supersede::RedbChunkDelete;
/// Re-export for the reindex orchestrator's progress-interval gate.
pub(crate) use ingest::PROGRESS_CHUNK_INTERVAL;
#[cfg(test)]
pub(crate) use search::KG_REFINE_THRESHOLD;
#[cfg(test)]
mod bm25_truncation_tests;
// #13894: no cache outlives the corpus it was built from.
mod corpus_caches;
#[cfg(test)]
mod cost_scaled_threshold_tests;
#[cfg(test)]
mod rehydrate_tests;
#[cfg(test)]
mod rehydrate_writes_tests;
// #14194: name the word engine of a test's index, or run a test on both.
#[cfg(test)]
pub(crate) mod test_engines;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cursor;
#[cfg(test)]
mod tests_idle_evict;
#[cfg(test)]
mod tests_unknown_intent;
// #6826: the write-cooldown demote's indexer-level tests. Their own file so
// `tests_idle_evict.rs` stays under the 500-SLOC cap it is counted against.
#[cfg(test)]
mod tests_word_engine;
#[cfg(test)]
mod tests_write_cooldown;

// Re-export helpers so sibling modules can use the crate-internal API.
pub(crate) use helpers::{
    build_compact_snippet, definition_boost_query_tokens, embed_batch_size, embedding_cache_cap,
    file_type_score_multiplier, hash_query, idle_evict_secs, is_function_definition_chunk_type,
    is_struct_definition_chunk_type, max_chunks_per_index, populate_virtual_terms,
    raw_to_code_chunk, watch_idle_suspend_secs, STRUCT_DEFINITION_BOOST,
};
// Exposed for unit tests in `tests.rs`.
#[cfg(test)]
pub(crate) use helpers::{
    compute_match_reason, resolve_chunk_file, DEFAULT_CHUNKS_IDLE_EVICT_SECS,
};

// Re-export types so callers outside this module see the same paths.
pub use corpus_fault::CorpusReadUnavailable;
pub use delete_close::IndexDeleted;
// #8976: what one `index_file` write did, reported by `POST /index-file`.
pub(crate) use ingest::outcome::ChunkCapRefusal;
pub use ingest::outcome::IndexFileOutcome;
// #8976: the failed-remove fault seam for `service::reindex::hash_withhold_tests`.
#[cfg(test)]
pub(crate) use files::TEST_FAIL_REMOVE;
// #10110: batch removal by path prefix or file list.
#[cfg(test)]
pub(crate) use batch_remove::TEST_FAIL_SLICE_FROM;
#[cfg(test)]
pub(crate) use batch_remove::TEST_VANISH_ROW;
pub(crate) use batch_remove::{BatchRemoveCounts, BatchRemoveError};
// #8959: the failed-redb-delete fault seam for `tests::file_lifecycle_8959`.
#[cfg(test)]
pub(crate) use ingest::supersede::TEST_FAIL_CHUNK_DELETE;
// #14269: the failed-batch-commit seam for `watch_rescan_14269_tests`.
#[cfg(test)]
pub(crate) use ingest::batch_write::TEST_FAIL_BATCH_COMMIT;
// #9230: a real redb chunk-write failure for `service::reindex::hash_withhold_tests`.
// #13896: and one a test can undo.
#[cfg(test)]
pub(crate) use tests::incremental_stamp_9230::{break_chunk_writes, set_batch_writes_fail};
// #8167: the delete-vs-rehydrate tests in `service::server::tests_8167`.
#[cfg(test)]
pub(crate) use idle_evict::TEST_REHYDRATE_DELAY_MS;
// #10110: the batch-removal race test in `service::server::remove_files_tests`.
#[cfg(test)]
pub(crate) use idle_evict::{RehydrateScanCounter, RehydrateScanPause};
pub use migration_state::{IndexMigrationInProgress, MigrationWindow};
// #8348: the typed error a pinned semantic query raises when its embed fails.
pub use search::embed_degrade::{EmbedderUnavailable, PrecomputedQueryVector};
// #13406: the search handler maps these to `503 vector_lane_blocked` and
// `503 vector_unavailable`.
pub(crate) use search::vector_only::{VectorLaneBlocked, VectorLaneUnavailable};
// #8600: test-only no-progress deadline override for the embed wave loop.
#[cfg(test)]
pub(crate) use ingest::embed::WAVE_DEADLINE_OVERRIDE;
// #7979: the failed-migration record `GET /indexes/:id/status` reports.
pub use migration_state::{
    MigrationFault, MIGRATION_STAGE_JSON_TO_REDB, MIGRATION_STAGE_SCHEMA_CHAIN,
};
pub use search::drops::SearchDrops;
pub use search::exact::ExactMatchReport;
pub use search::lexical_lane::{
    check_lexical_limit, LexicalLaneDefaults, LexicalLimitError, MAX_LEXICAL_LIMIT, ORIGIN_CONFIG,
};
// #10195: per-stage search timings and the query phase.
pub(crate) use search::timings as query_timings;
pub use search::timings::{QueryPhase, SearchTimings};
pub use search::SearchOutcome;
pub use typeahead::{TypeaheadHit, TypeaheadMode, TypeaheadResponse};
pub(crate) use types::ChunkSnapshot;
// #14269: the rescan's hashes that wait for a vector snapshot.
pub(crate) use ingest::pending_hashes::PendingHashes;
pub use types::{CodeChunk, CommitTimings, ParsedBatch, SearchMode, SearchQuery, SearchStage};

/// Record "now" on an index's idle clock ([`CodeIndexer::touch_activity`]).
///
/// #8761: a free function so the deferred-embed loop, which holds no indexer
/// lock, can stamp the clock through its own clones of the two fields.
fn stamp_activity(created_at: Instant, last_activity_ms: &AtomicU64) {
    let ms = created_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
    last_activity_ms.store(ms, Ordering::Relaxed);
}

/// LRU capacity (entries) for the per-indexer query embedding cache.
const QUERY_CACHE_CAPACITY: usize = 256;
/// Oversample factor for the HNSW lane before RRF fusion.
pub(crate) const HNSW_OVERSAMPLE: usize = 4;

/// Legacy KG-expand score multiplier (doc only — pipeline now uses `EdgeKind::score_multiplier`).
/// Tests still reference this when validating the `CallsFunction` baseline (issue #18).
#[allow(dead_code)]
pub(crate) const KG_EXPAND_SCORE_FACTOR: f32 = 0.7;
/// Default BFS depth for KG expansion (1 hop = direct callers/callees only).
pub(crate) const KG_EXPAND_HOPS: usize = 1;

/// How many committed batches must elapse between background HNSW snapshots
/// (issue #29).
///
/// Why: `spawn_incremental_persist` used to fire after *every* committed
/// batch. The chunk corpus is already persisted transactionally per batch by
/// `commit_corpus_to_redb`, so the per-batch work that actually mattered for
/// crash-safety was the redb write — the HNSW `Index::save` is a pure backup
/// that takes hundreds of ms on a large graph. On a 14k-file reindex (128
/// files/batch → ~110 batches) that was ~110 full graph saves; throttling to
/// one every 16 batches cuts that to ~7 (plus one forced save at reindex
/// completion), reclaiming ~15+ seconds of redundant I/O without weakening
/// durability.
/// What: the batch-count modulus used by `spawn_incremental_persist`.
/// Test: `tests::test_incremental_persist_throttles_to_interval`.
pub(crate) const HNSW_SNAPSHOT_BATCH_INTERVAL: u32 = 16;

/// `CodeIndexer`: hybrid search engine for one named index.
///
/// Why: central orchestrator for the hybrid HNSW + BM25 + RRF pipeline.
/// Fields are crate-visible so the submodule `impl` blocks (`ingest`,
/// `persist`, `files`, `search`) can mutate state without going through
/// accessors.
/// What: holds all shared state (embedder, vector store, BM25, symbol graph,
/// corpus) and delegates to focused submodules for each concern.
/// Test: see `tests` submodule; integration tests in `tests/integration_tests.rs`.
pub struct CodeIndexer {
    pub index_id: String,
    pub root_path: std::path::PathBuf,
    /// #7434: mirror of `IndexHandle::additional_roots`, so a stored
    /// `@root<n>/…` chunk path resolves to its own root at materialisation.
    /// Kept in sync by [`CodeIndexer::set_additional_roots`] wherever a handle
    /// is built or its root table changes; empty for single-root indexes.
    pub additional_roots: Vec<std::path::PathBuf>,

    pub(super) embedder: Option<Arc<dyn Embedder>>,
    pub(super) store: Option<Arc<dyn VectorStore>>,

    /// Priority-lane embed worker pool (issue #3748 slice B), fast-path
    /// cache. Empty when no pool has been resolved yet (tests, CLI paths, a
    /// daemon still warming up, or — the boot-race window this field's
    /// `ArcSwapOption` type closes (critic review, PR #3784) — an index
    /// constructed between `install_embedder` unblocking request handlers
    /// and `install_embed_pool` completing). `embed_interactive` /
    /// `embed_chunks_in_batches` both fall back to calling `embedder`
    /// directly when this is empty AND [`Self::embed_pool_source`] has
    /// nothing installed yet either.
    ///
    /// Why `ArcSwapOption` and not `Option<Arc<..>>`: reads are lock-free
    /// (`.load()`/`.load_full()`) so the query hot path pays no lock cost,
    /// AND — the load-bearing reason — it gives `&self` methods a way to
    /// WRITE the self-healed value (see [`Self::resolve_embed_pool`])
    /// without `&mut self`, which none of the async embed call sites have
    /// (mirrors `SearchAppState::switchable_embedder`'s identical
    /// lock-free-read-plus-self-heal shape).
    pub(super) embed_pool: arc_swap::ArcSwapOption<crate::service::embed_pool::EmbedPool>,

    /// Clone of the daemon-wide pool slot (`SearchAppState::embed_pool`),
    /// used ONLY to lazily re-resolve [`Self::embed_pool`] when the fast
    /// path is empty (issue #3748 boot-race fix, PR #3784 review). `None`
    /// for every non-production construction path (tests, CLI) — those
    /// never call [`Self::set_embed_pool_source`], so they fall back to the
    /// direct embedder exactly as before this fix.
    /// What: a small dedicated `Arc<RwLock<..>>` — NOT the whole
    /// `SearchAppState` — so holding it creates no `Arc` cycle with the
    /// index registry that owns this `CodeIndexer`.
    pub(super) embed_pool_source:
        Option<Arc<RwLock<Option<Arc<crate::service::embed_pool::EmbedPool>>>>>,

    /// In-memory chunk corpus. Write-through cache of the redb `CHUNKS_TABLE`.
    pub(super) chunks: Arc<RwLock<HashMap<String, RawChunk>>>,

    /// Durable redb-backed chunk corpus (issue #28). `None` for BM25-only or
    /// test indexers built without a data dir.
    pub(super) corpus: Option<Arc<crate::core::corpus::CorpusStore>>,

    /// Per-file entities extracted by `chunk_ast`.
    pub(super) entities: Arc<RwLock<HashMap<String, Vec<RawEntity>>>>,

    /// Cached chunk embeddings, keyed by `chunk_id`. Bounded by
    /// `embedding_cache_cap()`.
    pub(super) chunk_embeddings: Arc<RwLock<LruCache<String, Vec<f32>>>>,

    /// Persistent BM25 index kept hot alongside the HNSW index.
    ///
    /// #5828: a trusty-search domain type, not the shared scorer directly.
    ///
    /// #14194: stays empty while [`Self::lexical`] is set.
    pub(super) bm25: Arc<RwLock<CodeBm25Index>>,

    /// #14194: the Tantivy word index; `None` with the in-memory engine.
    pub(super) lexical: Option<Arc<crate::core::lexical::LexicalLane>>,

    /// LRU cache of query → embedding, keyed by `hash_query`.
    pub(super) query_cache: Arc<Mutex<LruCache<u64, Vec<f32>>>>,

    /// #10194: query embeds that missed their deadline and still run.
    pub(super) query_embed_gate: Arc<search::embed_deadline::QueryEmbedGate>,

    /// Call graph derived from the chunk corpus.
    pub(super) symbol_graph: Arc<RwLock<Arc<SymbolGraph>>>,

    /// #8959/#9179: which writes `symbol_graph` misses, for the deferred rebuild.
    pub(super) graph_refresh: graph_refresh::GraphRefresh,

    /// #8959: serializes `index_file` writes to one path.
    pub(super) path_write_locks: ingest::supersede::PathWriteLocks,

    /// Optional ONNX NER for `NaturalLanguagePhrase` extraction.
    pub(super) ner: crate::core::ner::NerExtractor,

    /// Coalescing state for `spawn_incremental_persist`.
    pub(super) persist_state: Arc<PersistState>,

    /// Per-index domain vocabulary used by `QueryClassifier::classify_with_domain`.
    pub(super) domain_terms: Vec<String>,

    /// Process-relative clock base for [`Self::last_activity_ms`].
    pub(super) created_at: Instant,

    /// Milliseconds (relative to [`Self::created_at`]) of the most recent
    /// query or ingest activity.
    pub(super) last_activity_ms: Arc<AtomicU64>,

    /// `true` once the in-memory `chunks` map has been evicted.
    pub(super) chunks_evicted: Arc<AtomicBool>,

    /// `true` once the in-memory BM25 corpus and per-file entity map have
    /// been evicted (issue #2162). See [`Self::evict_bm25_entities_if_idle`]
    /// / [`Self::ensure_bm25_entities_loaded`] in `idle_evict.rs`.
    pub(super) bm25_entities_evicted: Arc<AtomicBool>,

    /// Dedup guard for the detached corpus-rehydrate task (issue #3683 slice
    /// 1). `Some(notify)` while a rehydrate is in flight for this index;
    /// `None` otherwise. See `idle_evict::ensure_corpus_rehydrated` for the
    /// full design — this field only needs to exist once per indexer, unlike
    /// `open_guard`'s path-keyed global registry, because a `CodeIndexer` is
    /// already one-per-index.
    ///
    /// A `std::sync::Mutex`, not `tokio::sync::Mutex` (code-critic review
    /// finding 1, issue #3683): the detached task's gate-clear must run from
    /// inside a synchronous `Drop` impl so it fires even when a PANIC unwinds
    /// through the commit phase, and `Drop::drop` cannot `.await` an async
    /// mutex. Every lock/unlock of this field is a short, non-blocking,
    /// never-awaited-while-held critical section, so a std mutex is safe here.
    pub(super) rehydrate_inflight: Arc<std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>>,

    /// Monotonic counter bumped every time `clear_bm25_entities` /
    /// `clear_in_memory_chunks` actually clears a non-empty structure (issue
    /// #3683 code-critic review finding 2), now a `std::sync::Mutex<u64>`
    /// rather than a bare atomic (round-3 review — the remaining HIGH).
    ///
    /// Why: a detached rehydrate's commit (clearing `*_evicted` back to
    /// `false`) is NOT synchronized with a concurrent idle-evict or
    /// memory-pressure `reclaim_memory_now` (which can fire mid-rehydrate,
    /// under active load, unlike idle-evict). Without this counter, a
    /// rehydrate that started BEFORE such an evict/reclaim would
    /// unconditionally overwrite `*_evicted` back to `false` after the evict
    /// already set it `true` — silently un-doing a legitimate, newer
    /// eviction and breaking the `evicted == false` implies "maps are
    /// populated" invariant, with no self-healing path (the next evict tick
    /// sees non-empty maps and evicts again, but a query landing in between
    /// sees a false "warm" signal over data that may already be stale/gone).
    ///
    /// Round-3 finding (HIGH): an `AtomicU64` only made the counter ITSELF
    /// atomic — it did nothing to stop a concurrent evict's bump-generation-
    /// then-set-flag-true pair from landing strictly BETWEEN the commit's own
    /// `load(generation)` and its subsequent `store(false)` calls, since
    /// those were three independent atomic operations, not one critical
    /// section. That interleaving reproduces the exact finding-2 bug through
    /// a narrower window: the commit reads a still-matching generation, the
    /// evict then bumps it and sets the flag `true` on (now-genuinely-empty)
    /// data, and the commit's `store(false)` — still in flight — silently
    /// clobbers that `true` back to `false` over empty maps. Wrapping the
    /// counter in a `Mutex` and holding its guard across both the generation
    /// compare/bump and the flag store on either side (see
    /// [`Self::clear_bm25_entities`] / [`Self::clear_in_memory_chunks`] for
    /// the evict side, `idle_evict::spawn_detached_rehydrate`'s commit branch
    /// for the other) makes the two sequences mutually exclusive — there is
    /// no window left for the interleaving to land in.
    /// What: `ensure_corpus_rehydrated` snapshots this value (under the lock)
    /// before spawning the detached task; the task's commit locks the same
    /// mutex, compares, and — while STILL holding it — either clears the
    /// `*_evicted` flags (generation unchanged) or leaves them alone
    /// (generation bumped by a racing evict), so a concurrent evict can never
    /// observe or produce a torn intermediate state.
    /// Test: `rehydrate_commit_skips_flag_clear_when_evict_races_it` (race
    /// landing BEFORE the generation read) and
    /// `rehydrate_commit_survives_evict_racing_the_generation_critical_section`
    /// (round-3: race landing INSIDE the compare-then-clear critical section
    /// itself) in `indexer::rehydrate_tests`.
    pub(super) rehydrate_generation: Arc<Mutex<u64>>,

    /// #10110: a batch removal holds the write side, so a scan never reads
    /// rows a batch is deleting. See `batch_remove` for the 503 it answers.
    /// #10209: every scan-then-publish (the detached rehydrate, the redb
    /// loaders) also holds the write side, and every other write holds the
    /// read side via `rehydrate_write_fence`, so no write lands between a
    /// scan and its publish.
    pub(super) corpus_scan_gate: Arc<tokio::sync::RwLock<()>>,

    /// `true` when the most recent `bm25_search` / `grep_fallback_search`
    /// call degraded to an empty lane because the detached rehydrate
    /// (`idle_evict::ensure_corpus_rehydrated`) had not yet converged after
    /// [`super::search::lanes::REHYDRATE_RACE_RETRIES`] bounded waits
    /// (code-critic review finding 3, issue #3683, HIGH).
    ///
    /// Why: an `Ok(vec![])` lexical lane is bit-for-bit indistinguishable
    /// from a genuinely empty corpus at the HTTP layer — exactly the "quiet
    /// wrong answer" the reviewer flagged as worse than the pre-fix loud
    /// 408. This flag (plus the `trusty_bm25_lane_degraded` gauge it drives —
    /// see `search::lanes::bm25_search` / `grep_fallback_search`) is the
    /// machine-readable signal that closes that gap, surfaced in the search
    /// HTTP response's `meta.bm25_lane_degraded` field
    /// (`service::server::search::search_report`) mirroring how
    /// `WarmBootSummary.warm_boot_degraded` is surfaced on `/health`.
    /// What: set `true` by either lane's retry-exhausted tail; reset to
    /// `false` by `idle_evict::spawn_detached_rehydrate`'s commit-success
    /// branch (finding 5: this is the "recovery" instant, so the flag never
    /// reports a stale degraded state once the corpus is actually warm
    /// again — a later query doesn't need to run first to clear it).
    /// Test: `lane_degraded_flag_sets_on_exhausted_retries_and_clears_on_rehydrate`
    /// in `indexer::rehydrate_tests`.
    pub(super) lane_degraded: Arc<AtomicBool>,

    /// `true` while this index may still hold pre-#6581 named chunk ids —
    /// i.e. until its own M005 marker is set (#6581).
    ///
    /// Why: the owner ruling of 2026-09-05 makes legacy chunk-id acceptance
    /// per-index and temporary. An index that has not run M005 still holds ids
    /// of the form `{file}::{type}::{name}::{start}`, and the path filter must
    /// match them or every named chunk in it silently leaves the candidate pool.
    /// One that HAS run M005 holds none, so accepting the wider grammar there
    /// only widens the #3401 lookalike-path surface for no recall.
    /// What: starts `true` (fail-open on recall) and is set `false` by
    /// [`Self::set_chunk_ids_migrated`]. `M005ChunkIdEndLine::apply` is the
    /// first caller, at the end of a successful pass;
    /// `crate::core::migration::run_migrations` calls it again through
    /// `narrow_chunk_id_shapes` for an index already at or above the M005
    /// target at boot, which is idempotent. Read through
    /// [`Self::chunk_id_shapes`]; `Arc` because the migration runner holds the
    /// handle, not `&mut self`.
    /// Test: `core::migration::m005::tests::the_suffix_policy_narrows_per_index`.
    pub(super) legacy_chunk_ids_possible: Arc<AtomicBool>,

    /// `true` while a schema migration is rebuilding this index's corpus
    /// (#6581).
    ///
    /// Why: M005 clears the corpus and re-chunks it in batches, so for the
    /// length of that pass the corpus is empty or partial while still reading
    /// cleanly. A concurrent query would answer `results: []` at HTTP 200 —
    /// indistinguishable from a genuine miss — because the migration runs under
    /// the SHARED teardown lock, which blocks a delete and not a search. This
    /// flag is what lets the search path refuse instead.
    /// What: raised and lowered by [`MigrationWindow`], read through
    /// [`Self::is_migrating`]. `Arc` because the migration is a detached task
    /// holding clones of the index's state.
    /// Test: `a_search_during_the_migration_window_is_refused_not_empty`.
    pub(super) migration_in_progress: Arc<AtomicBool>,

    /// `true` while a commit must NOT evict a stored vector for a chunk it
    /// commits without an embedding (#6581).
    ///
    /// Why: `ingest::commit::commit_vectors_batch` evicts such a vector because
    /// a positional chunk id is not content-addressed, so a stored vector for an
    /// id being recommitted may describe pre-edit text. M005 recommits every
    /// chunk from UNCHANGED text with no embedding, on purpose — the ruling's
    /// re-embed budget is zero — so that eviction would destroy exactly the
    /// vectors the migration exists to reuse, for every positional chunk (whose
    /// id this fix does not change at all).
    /// What: set only by `migration::m005` for the span of its re-chunk, and
    /// cleared on both the success and the failure path. Nothing else sets it.
    /// Test: `core::migration::m005::tests::m005_reuses_the_existing_vectors`.
    pub(super) suppress_vector_eviction: Arc<AtomicBool>,

    /// The last durable-corpus READ failure for this index, or `None` when the
    /// corpus last read cleanly (#5917).
    ///
    /// Why: [`Self::lane_degraded`] above says "the rehydrate has not converged
    /// yet", which a caller correctly reads as "retry in a moment". A corpus in
    /// redb's "Previous I/O error occurred" state produces the identical
    /// signal and never converges, so a search over an index holding 85,269
    /// chunks returned `results: []` at HTTP 200 for as long as the daemon ran.
    /// Separating the two is what lets the search path refuse the second case
    /// instead of publishing its empty lanes as a result set.
    /// What: recorded by `idle_evict::spawn_detached_rehydrate`'s failure arms
    /// and by `search::lanes::fetch_chunks_for_ids`; cleared by any successful
    /// durable read, so a transient failure never wedges the index; consumed by
    /// the tail of `search::search_with_drops`. `Arc` because the detached
    /// rehydrate task holds clones of this index's state, not `&self`.
    /// Test: `core::indexer::tests::corpus_fault`.
    pub(super) corpus_read_fault: Arc<corpus_fault::CorpusReadFault>,

    /// Most recently MEASURED wall-clock cost (milliseconds) of this index's
    /// whole corpus rehydrate — scan through commit, #10192 (issue #3683
    /// slice 2 — cost-scaled idle-eviction window). `0` until the first rehydrate completes in this process's
    /// lifetime; [`Self::rehydrate_cost_estimate_ms`] in `idle_evict.rs` falls
    /// back to an ESTIMATE from the durable corpus's on-disk chunk count
    /// until then.
    ///
    /// Why: production RCA (#3683) found a flat 60s idle-eviction window
    /// treated a 315K-chunk NFS-backed index (27-40s rehydrate) identically
    /// to a handful-of-chunks index (sub-millisecond rehydrate), thrash-
    /// evicting the expensive one on every idle tick. Recording the actual
    /// measured cost lets the idle-eviction window scale to how expensive
    /// THIS index really is to rehydrate, rather than a fixed guess.
    /// What: set by `idle_evict::spawn_detached_rehydrate` once, at the end of
    /// a successful rehydrate; a failed or panicked one leaves it unchanged.
    /// Test: `rehydrate_cost_estimate_ms_prefers_measured_over_estimated`,
    /// `rehydrate_cost_covers_post_scan_phases_and_raises_threshold` in
    /// `indexer::cost_scaled_threshold_tests`.
    pub(super) last_rehydrate_cost_ms: Arc<AtomicU64>,

    /// Issue #1158: `true` when the redb corpus file existed but could NOT be
    /// opened on this boot (e.g. incompatible page format, corruption).
    ///
    /// Why: the persistence loader logs an ERROR and continues without wiring a
    /// corpus store when `CorpusStore::open` fails. Without this flag the
    /// warm-boot stage-classifier only sees `corpus_store() == None` →
    /// `chunk_count = 0` → `lexical = InProgress`, which is indistinguishable
    /// from a legitimately empty, freshly-created index.  This flag lets the
    /// classifier emit `StageStatus::Failed` with an actionable message instead
    /// of the misleading `InProgress` / "walking" state (closes #1158).
    ///
    /// Issue #4122: this flag is ALSO the write-quarantine predicate. While it
    /// is `true` the index refuses every incremental/watcher write (see
    /// `indexer::quarantine`), because building a fresh corpus on top of an
    /// unopened one permanently destroys the original. Cleared by
    /// [`Self::set_corpus_store`] when a corpus open finally succeeds, so the
    /// quarantine is recoverable rather than terminal.
    pub corpus_open_failed: bool,

    /// #4333: *why* [`Self::corpus_open_failed`] is set — `None` iff the flag
    /// is `false`.
    ///
    /// Why: the bool alone cannot distinguish a 30 s open timeout under
    /// warm-boot contention (transient, corpus intact, must NOT be rebuilt)
    /// from a genuine format incompatibility (permanent, rebuild required).
    /// Both reported the same "incompatible or corrupted format … run
    /// `--force`" string, and that conflation destroyed a healthy index on
    /// 2026-07-27. This field carries the classification through to
    /// `/health`, `GET /indexes/:id/status`, and the warm-boot stage reason.
    /// What: set alongside `corpus_open_failed` by
    /// `service::persistence_loader::build_indexer_from_entry`; cleared by
    /// [`Self::clear_corpus_open_failure`] in the same call that clears the
    /// bool, so the two can never drift.
    /// Test: `corpus_open_failure_kind_tracks_the_flag` in
    /// `service::server::tests_4087`.
    pub corpus_open_failure: Option<crate::core::corpus::CorpusOpenFailure>,

    /// #9284: chunks this indexer's embed passes sent past the embedder's
    /// input window. In memory only; `GET /indexes/:id/status` reports it.
    /// `Arc` because an embed pass runs on a detached [`ingest::embed::EmbedContext`].
    pub(super) embed_window: Arc<EmbedWindowStats>,

    /// #7920: `true` once any durable corpus has been wired on this indexer.
    ///
    /// Why: a staged swap takes the corpus out (`take_corpus_store`) and a
    /// failed re-open leaves `corpus == None`, the state in which the snapshot
    /// writers fall back to `chunks.json`. This flag separates "never had a
    /// corpus" (a legacy JSON-only indexer) from "had one, now detached".
    /// What: set by [`Self::set_corpus_store`] and [`Self::swap_corpus_store`];
    /// never cleared. Read by `refuse_durable_write`.
    /// Test: `shutdown_flush_after_failed_reattach_leaves_chunks_json_byte_identical`.
    pub(super) corpus_ever_wired: bool,

    /// #8167/#8232: `true` once `DELETE /indexes/{id}` has closed this
    /// indexer's files. Set and cleared only by `delete_close`; while set,
    /// search and `index_file` refuse with [`IndexDeleted`].
    pub(super) deleted: bool,

    /// #9459: `true` once the shutdown close took this indexer's corpus. Set
    /// only by `take_corpus_for_shutdown`; while set, `index_file` and
    /// `purge_file_committed` refuse.
    pub(super) closed_for_shutdown: bool,

    /// #10738: set while a staged reindex that died mid-run is rolled back.
    /// Shared with the run's termination guard, which sets it from `Drop`
    /// with no indexer lock; read by `refuse_if_corpus_detached`.
    pub(super) swap_abandoned: Arc<AtomicBool>,

    /// Issue #4122: monotonic count of writes refused because
    /// [`Self::corpus_open_failed`] was set. Issue #4226 widened it from
    /// incremental writes alone to every refused durable write.
    ///
    /// Why: the refusal needs an observable surface that is not a log line —
    /// tests need a deterministic condition to await instead of a sleep, and
    /// operators need "how many saves were dropped?" answered numerically.
    /// What: bumped by `refuse_incremental_write` (ingest family) and
    /// `refuse_durable_write` (snapshot family: `chunks.json`, HNSW),
    /// reset to 0 by `clear_corpus_open_failure`. Read via
    /// [`Self::refused_incremental_writes`]. Atomic because `index_file`
    /// takes `&self`.
    /// Test: `quarantined_index_refuses_watcher_write_and_chunk_count_stays_zero`
    /// in `tests/corpus_open_quarantine_4122.rs`.
    pub(super) incremental_writes_refused: AtomicU64,

    /// Issue #2922: `true` when a persisted HNSW snapshot existed on disk at
    /// warm-boot/lazy-load time but could NOT be restored (missing/corrupt
    /// sidecar, `Index::view` failure, dim mismatch, or the #2922 zero-vector-
    /// vs-populated-sidecar corruption guard in `UsearchStore::load_from`) —
    /// so `self.store` was wired to a *fresh empty* store instead of the
    /// restored one.
    ///
    /// Why: before this flag, warm-boot's `hnsw_snapshot_ready` signal (fed
    /// into `derive_warm_boot_stages`) was computed purely from
    /// `has_persisted_hnsw(path)` — a `path.exists()` check — entirely
    /// independent of whether the load actually succeeded. A truncated/
    /// corrupt `.usearch` file (e.g. left behind by a timed-out shutdown
    /// flush before atomic-write hardening) still exists on disk, so
    /// `semantic` was classified `Ready` and `/health` reported semantic
    /// search ready while the wired store silently held 0 vectors — exactly
    /// the "health reports ready while silently BM25-only" failure mode this
    /// issue describes. `build_store_for_entry` now sets this flag whenever
    /// it falls back to a fresh store despite the file existing, and the
    /// warm-boot / lazy-load call sites fold it into `hnsw_snapshot_ready` so
    /// the stage classifier only reports `Ready` for a load that actually
    /// succeeded.
    /// What: read by `commands/start_restore.rs` and `service/lazy_restore.rs`
    /// immediately after `build_indexer_from_entry` returns.
    /// Test: `service::persistence_loader::tests::build_store_for_entry_flags_load_failure_on_corrupt_snapshot`.
    pub hnsw_load_failed: bool,

    /// Issue #313 / #2984 (Phase 0): mirrors `IndexHandle::skip_kg` — `true`
    /// when this index was created/persisted with KG construction disabled.
    ///
    /// Why: `IndexHandle::skip_kg` (the registry-level flag operators set via
    /// `--no-kg` / YAML / `POST /indexes`) never reached `CodeIndexer` itself,
    /// so the warm-boot path (`load_or_rebuild_symbol_graph`) had no way to
    /// know the flag was set and unconditionally loaded — or worse, fully
    /// rebuilt — the symbol graph into memory on every daemon restart. That
    /// defeated the entire point of `skip_kg` (avoid the ~50-100 MB/index
    /// petgraph heap cost) the moment the daemon restarted. Mirroring the
    /// flag onto the indexer at construction time (`persistence_loader::
    /// build_indexer_from_entry`) gives the warm-boot path a value to consult.
    /// What: defaults to `false`; set by `build_indexer_from_entry` from
    /// `PersistedIndex::skip_kg` immediately after construction. Consulted by
    /// `load_or_rebuild_symbol_graph` and `load_chunks_from_disk` to skip
    /// both the persisted-graph load AND the from-chunks rebuild — the graph
    /// stays the empty `SymbolGraph::new()` installed by `Self::new`. Purely
    /// in-memory/soft-off: on-disk KG tables are never touched by this flag.
    /// Test: `core::indexer::tests::branch_and_corpus::skip_kg_true_warm_boot_never_loads_persisted_graph`,
    /// `skip_kg_false_warm_boot_still_loads_persisted_graph`, and
    /// `skip_kg_true_skips_rebuild_fallback_when_no_corpus_wired`.
    pub skip_kg: bool,

    /// #3048: mirrors `IndexHandle::skip_vector` — `true` when this index's
    /// vector lane is disabled.
    ///
    /// Why: the batch reindex dispatch (`service::reindex::batch`) reads
    /// `skip_vector` off the reindex context and routes through
    /// `parse_files_only`, so a full reindex of a vector-disabled index never
    /// embeds. [`CodeIndexer::index_file`] — the choke point for the file
    /// watcher, the boot-time reconciler, and `POST /indexes/:id/index-file` —
    /// had no such value to consult and embedded every incremental write
    /// regardless, so an index configured BM25-only kept paying the embedder
    /// on every save and kept growing an HNSW graph its own `/health` reports
    /// as `Skipped`. Mirroring the flag onto the indexer is what
    /// `skip_kg` above already does, for the same reason.
    ///
    /// Why an indexer field rather than reading `IndexHandle::skip_vector` at
    /// the call site: the watch loop holds only an `Arc<RwLock<CodeIndexer>>`
    /// and never sees a handle, and `IndexHandle` is rebuilt-and-re-registered
    /// on every `PATCH /indexes/:id/config` — so any snapshot a long-lived
    /// task took is permanently stale (see
    /// `service::reindex::defer_embed`'s finding-4 note). The `indexer` `Arc`
    /// IS preserved verbatim across every rebuild, which makes this field the
    /// one place all three incremental callers can read a current value.
    /// What: defaults to `false`; set by
    /// `service::persistence_loader::build_indexer_from_entry` from
    /// `PersistedIndex::skip_vector`, and kept in sync with runtime toggles by
    /// [`Self::set_skip_vector`], which
    /// `service::server::components::apply_component_transition` calls on
    /// every vector turn-on/turn-off.
    /// Test: `core::indexer::tests::branch_and_corpus::skip_vector_index_file_never_embeds`,
    /// `skip_vector_false_index_file_still_embeds`.
    pub skip_vector: bool,

    /// #10664 D3b: set while this index's vectors came from another model or
    /// dimension; queries then skip the vector lane until a rebuild matches.
    pub vector_gate: Arc<vector_gate::VectorGate>,

    /// This index's hard chunk cap, resolved once at construction.
    ///
    /// Why (#6369): the cap is a per-index quantity but its only source was
    /// `max_chunks_per_index()`, an env read performed on every insert. A test
    /// that needed a small cap had to pin `TRUSTY_MAX_CHUNKS` process-wide,
    /// which silently truncated every OTHER index alive at that moment — the
    /// leak behind the rotating parallel-run failures in
    /// `tests_cursor` and `eviction_kg_paths`. Holding the value per instance
    /// makes the cap what it claims to be and removes the env read from the
    /// insert path.
    /// What: defaults to `max_chunks_per_index()` in [`Self::new`]; overridden
    /// per instance by [`Self::with_chunk_cap`].
    /// Test: `core::indexer::tests::chunk_cap` (every test in that module).
    chunk_cap: usize,

    /// #7920: which `chunks.json` paths this indexer loaded or wrote, and how
    /// many snapshot overwrites it refused. `Arc` so the detached incremental
    /// persister applies the same guard as the shutdown flush.
    pub(super) snapshot_guard: Arc<snapshot_guard::SnapshotGuard>,

    /// #7979: the last migration that failed on this index, reported by
    /// `GET /indexes/:id/status` as `migration_error`. `Arc` because the
    /// schema-chain runner records it while holding only a read lock.
    pub(super) migration_fault: Arc<migration_state::MigrationFaultRecord>,

    /// #7991: why the last staged reindex promotion was refused, reported by
    /// `GET /indexes/:id/status` as `promotion_deferred`.
    pub(super) promotion_deferral: Arc<promotion_state::PromotionDeferralRecord>,

    /// #8438: where this index's storage lives, as its registry entry names
    /// it. Set once by `persistence_loader::build_indexer_from_entry`; every
    /// write path resolves its target through it, never through a probe of
    /// `<root>/.trusty-search/`.
    storage_layout: crate::service::storage_layout::StorageLayout,
}

/// Coalescing state for `spawn_incremental_persist`.
///
/// Why: prior to this guard, every call to `commit_parsed_batch` spawned a
/// fire-and-forget tokio task that cloned the **entire** chunk corpus into a
/// `Vec<RawChunk>` and serialized it to JSON. On a 200k-chunk corpus that's
/// ~400 MB of `Vec<RawChunk>` plus another ~800 MB of serialized `Vec<u8>`
/// per task. A reindex emits one commit per 128 files, so a 76 800-file repo
/// would stack ~600 of these tasks.
/// What: `in_flight` guarantees only one persist task is alive at a time;
/// `dirty` lets later commits coalesce.
/// Test: `tests::test_persist_coalesces_concurrent_calls`.
#[derive(Debug, Default)]
pub(crate) struct PersistState {
    pub(crate) in_flight: AtomicBool,
    pub(crate) dirty: AtomicBool,
    /// Monotonic count of committed batches that have requested a persist
    /// (issue #29). Only every [`HNSW_SNAPSHOT_BATCH_INTERVAL`] batches is
    /// the HNSW snapshot actually spawned.
    pub(crate) batch_counter: AtomicU32,
    /// `true` while a reindex batch loop is actively populating this indexer
    /// (issue #3970 — staged-write-then-swap for the HNSW snapshot).
    ///
    /// Why: `spawn_incremental_persist`'s periodic checkpoint used to publish
    /// straight to the LIVE HNSW snapshot on every call, including mid-reindex
    /// ones where the in-memory graph is, by construction, not yet the
    /// reindex's final output. Reindex progress is monotonic, so any
    /// reasonably large reindex crossed the `save()` shrink guard's 50%
    /// threshold as ordinary healthy progress — from that checkpoint on, the
    /// complete pre-reindex snapshot was already gone, and an ungraceful
    /// termination (SIGKILL/OOM-kill/abort/power loss) permanently stranded
    /// the index. This flag lets the periodic persister redirect its
    /// checkpoints to a staging path instead while it's set, so the live
    /// snapshot is only ever replaced by one atomic rename, at the moment the
    /// reindex orchestrator (`service::reindex::hnsw_swap`) commits.
    /// What: set by `CodeIndexer::begin_reindex_staging` (called from
    /// `service::reindex::hnsw_swap::begin_staged_hnsw_swap` at the start of
    /// a reindex, alongside the existing redb corpus staging) and cleared by
    /// `CodeIndexer::end_reindex_staging` once the reindex orchestrator has
    /// resolved (committed or rolled back) the staged snapshot. Read by
    /// `persist_hnsw::spawn_incremental_persist` to choose between the live
    /// and staging destination path on every periodic checkpoint — it never
    /// skips the checkpoint, only redirects it, so incremental crash-safety
    /// checkpointing during the reindex is fully preserved (the explicitly
    /// rejected alternative was a skip-while-`Running` gate, which would have
    /// disabled that checkpointing entirely).
    /// Test: `tests::persistence_and_search::test_incremental_persist_redirects_to_staging_while_reindexing`.
    pub(crate) reindexing: AtomicBool,
}

impl CodeIndexer {
    /// Construct a bare indexer without an embedder/store. Call
    /// [`Self::with_components`] before invoking [`Self::search`] — otherwise
    /// search returns `Ok(vec![])` (BM25-only fallback uses the same path).
    ///
    /// Why: many call sites (tests, warm-boot, staging) build an indexer
    /// incrementally before attaching all components.
    /// What: initialises all fields to their zero/empty states.
    /// Test: every test that constructs a `CodeIndexer` exercises this.
    /// Re-point this indexer at the root its stored chunk paths are relative to.
    ///
    /// Why (#4951): `root_path` here is the base every stored (root-relative)
    /// chunk path is joined against to produce the absolute `CodeChunk::file`
    /// callers see, and the search handler then post-filters those absolute
    /// paths against `IndexHandle::root_path`. The two are separate copies of
    /// the same fact, so any path that moves one must move the other or every
    /// result is silently discarded — `POST /indexes/:id/reindex { root_path }`
    /// rebuilt the handle around the SAME indexer `Arc` and left this field on
    /// the old root, which dropped 100% of matches behind
    /// `stale_index_root: true` while every status field still read `ready`.
    /// What: overwrites the field. Callers must hold the indexer write lock (the
    /// `&mut self` receiver enforces that) and must pass the same canonical root
    /// the handle carries.
    /// Test: `reindex_root_override_syncs_indexer_root_path`,
    /// `stale_indexer_root_makes_every_chunk_fail_the_search_post_filter`.
    pub fn set_root_path(&mut self, root_path: impl Into<std::path::PathBuf>) {
        self.root_path = root_path.into();
    }

    /// #7434: replace the additional-root table stored `@root<n>/…` paths
    /// resolve against — the multi-root twin of [`Self::set_root_path`].
    pub fn set_additional_roots(&mut self, roots: Vec<std::path::PathBuf>) {
        self.additional_roots = roots;
    }

    /// #7434: this indexer's root table, used to resolve stored chunk paths.
    pub(crate) fn chunk_roots(&self) -> crate::core::index_roots::IndexRoots {
        crate::core::index_roots::IndexRoots::new(
            self.root_path.clone(),
            self.additional_roots.clone(),
        )
    }

    pub fn new(index_id: impl Into<String>, root_path: impl Into<std::path::PathBuf>) -> Self {
        let cap =
            NonZeroUsize::new(QUERY_CACHE_CAPACITY).expect("QUERY_CACHE_CAPACITY must be non-zero");
        let emb_cap = NonZeroUsize::new(embedding_cache_cap())
            .expect("embedding_cache_cap must be non-zero (env var filtered)");
        let index_id = index_id.into();
        Self {
            lexical: crate::core::lexical::LexicalLane::from_setting(&index_id),
            index_id,
            root_path: root_path.into(),
            additional_roots: Vec::new(),
            embedder: None,
            store: None,
            embed_pool: arc_swap::ArcSwapOption::empty(),
            embed_pool_source: None,
            corpus: None,
            chunks: Arc::new(RwLock::new(HashMap::new())),
            entities: Arc::new(RwLock::new(HashMap::new())),
            chunk_embeddings: Arc::new(RwLock::new(LruCache::new(emb_cap))),
            bm25: Arc::new(RwLock::new(CodeBm25Index::new())),
            query_cache: Arc::new(Mutex::new(LruCache::new(cap))),
            query_embed_gate: Arc::default(),
            symbol_graph: Arc::new(RwLock::new(Arc::new(SymbolGraph::new()))),
            graph_refresh: graph_refresh::GraphRefresh::default(),
            path_write_locks: ingest::supersede::PathWriteLocks::default(),
            ner: crate::core::ner::NerExtractor::try_load(),
            persist_state: Arc::new(PersistState::default()),
            domain_terms: Vec::new(),
            created_at: Instant::now(),
            last_activity_ms: Arc::new(AtomicU64::new(0)),
            chunks_evicted: Arc::new(AtomicBool::new(false)),
            bm25_entities_evicted: Arc::new(AtomicBool::new(false)),
            rehydrate_inflight: Arc::new(std::sync::Mutex::new(None)),
            rehydrate_generation: Arc::new(Mutex::new(0)),
            corpus_scan_gate: Arc::new(tokio::sync::RwLock::new(())),
            lane_degraded: Arc::new(AtomicBool::new(false)),
            legacy_chunk_ids_possible: Arc::new(AtomicBool::new(true)),
            migration_in_progress: Arc::new(AtomicBool::new(false)),
            suppress_vector_eviction: Arc::new(AtomicBool::new(false)),
            corpus_read_fault: Arc::new(corpus_fault::CorpusReadFault::default()),
            last_rehydrate_cost_ms: Arc::new(AtomicU64::new(0)),
            corpus_open_failed: false,
            corpus_open_failure: None,
            embed_window: Arc::default(),
            corpus_ever_wired: false,
            deleted: false,
            closed_for_shutdown: false,
            swap_abandoned: Arc::new(AtomicBool::new(false)),
            incremental_writes_refused: AtomicU64::new(0),
            hnsw_load_failed: false,
            skip_kg: false,
            skip_vector: false,
            vector_gate: Arc::default(),
            // #6369: resolve the cap once here, not on every insert.
            chunk_cap: max_chunks_per_index(),
            snapshot_guard: Arc::new(snapshot_guard::SnapshotGuard::default()),
            migration_fault: Arc::new(migration_state::MigrationFaultRecord::default()),
            promotion_deferral: Arc::new(promotion_state::PromotionDeferralRecord::default()),
            storage_layout: Default::default(),
        }
    }

    /// Pin this index's chunk cap, ignoring `TRUSTY_MAX_CHUNKS`.
    ///
    /// Why (#6369): the cap is per-index, so setting one must not reach any
    /// other index. Before this, the only way to choose a cap was to write the
    /// process-global env var, which corrupted every concurrently-running
    /// test that indexed more chunks than the pinned value.
    /// What: overwrites [`Self::chunk_cap`] and returns `self`. A `cap` of `0`
    /// is raised to `1` — a zero cap accepts nothing and is never intended.
    /// Test: `core::indexer::tests::chunk_cap`.
    #[must_use]
    pub fn with_chunk_cap(mut self, cap: usize) -> Self {
        self.chunk_cap = cap.max(1);
        self
    }

    /// This index's chunk cap. See [`Self::chunk_cap`].
    pub(crate) fn chunk_cap(&self) -> usize {
        self.chunk_cap
    }

    /// #9284: this index's embed-window truncation counters.
    /// Test: `a_chunk_over_the_window_counts_exactly_once`.
    pub(crate) fn embed_window_stats(&self) -> &EmbedWindowStats {
        &self.embed_window
    }

    /// Record that this index was just queried or ingested.
    ///
    /// Why: the idle-eviction ticker needs a cheap, lock-free "when was this
    /// index last touched?" signal.
    /// What: stores the milliseconds elapsed since [`Self::created_at`] into
    /// [`Self::last_activity_ms`] with `Relaxed` ordering.
    /// Test: `idle_eviction_drops_and_lazily_rehydrates_chunks` touches then
    /// asserts eviction is skipped within the window;
    /// `grep_and_list_chunks_keep_a_non_member_resident_within_grace` covers
    /// the server read paths.
    // #10533: `pub(crate)` so grep and list_chunks stamp it too; the residency
    // grace period reads this clock.
    pub(crate) fn touch_activity(&self) {
        stamp_activity(self.created_at, &self.last_activity_ms);
    }

    /// Test seam: make the idle clock read `idle` from now (#10533).
    #[cfg(test)]
    pub(crate) fn backdate_activity_for_test(&mut self, idle: std::time::Duration) {
        self.created_at = Instant::now()
            .checked_sub(idle)
            .unwrap_or_else(Instant::now);
        self.last_activity_ms.store(0, Ordering::Relaxed);
    }

    /// Milliseconds since the last recorded activity (query/ingest).
    ///
    /// Why: lets the eviction logic compare elapsed idle time against the
    /// configured window without exposing the raw atomic. Also read by the
    /// watcher idle-suspend ticker (`server::tickers`) to decide when to release
    /// an idle index's FSEvents watch, hence `pub(crate)`.
    /// What: `created_at.elapsed() - last_activity_ms`, floored at 0.
    /// Test: covered via `evict_chunks_if_idle`'s behaviour tests and the
    /// watcher idle-suspend ticker.
    pub(crate) fn idle_duration(&self) -> std::time::Duration {
        let now_ms = self.created_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        std::time::Duration::from_millis(now_ms.saturating_sub(last))
    }

    /// Number of chunks currently resident in the in-memory `chunks` map.
    ///
    /// Why: tests and the eviction ticker want a direct read of the in-memory
    /// footprint.
    /// What: returns `self.chunks.read().len()`.
    /// Test: `idle_eviction_drops_and_lazily_rehydrates_chunks`.
    pub async fn in_memory_chunk_count(&self) -> usize {
        self.chunks.read().await.len()
    }

    /// Whether this index's most recent lexical query degraded because the
    /// detached corpus rehydrate hadn't converged yet (code-critic review
    /// finding 3, issue #3683). See [`Self::lane_degraded`]'s doc comment.
    /// Test: `lane_degraded_flag_sets_on_exhausted_retries_and_clears_on_rehydrate`
    /// in `indexer::rehydrate_tests`.
    pub fn lane_degraded(&self) -> bool {
        self.lane_degraded.load(Ordering::Relaxed)
    }

    /// Which chunk-id shapes the path filter accepts for THIS index (#6581).
    ///
    /// Why: see [`Self::legacy_chunk_ids_possible`]. Every path-filter call site
    /// reads the policy from here rather than assuming one globally.
    /// What: `NewAndLegacy` until M005 has run on this index, `NewOnly` after.
    /// Test: `core::migration::m005::tests::the_suffix_policy_narrows_per_index`.
    pub fn chunk_id_shapes(&self) -> crate::core::chunk_id::ChunkIdShapes {
        if self.legacy_chunk_ids_possible.load(Ordering::Relaxed) {
            crate::core::chunk_id::ChunkIdShapes::NewAndLegacy
        } else {
            crate::core::chunk_id::ChunkIdShapes::NewOnly
        }
    }

    /// Suppress (or restore) the commit-time eviction of a stored vector for a
    /// chunk committed without an embedding (#6581).
    ///
    /// Why/What/Test: see [`Self::suppress_vector_eviction`]. M005 is the only
    /// caller.
    pub(crate) fn set_suppress_vector_eviction(&self, on: bool) {
        self.suppress_vector_eviction.store(on, Ordering::Relaxed);
    }

    /// Record that this index's M005 marker is set, so the path filter stops
    /// accepting the pre-#6581 named shape (#6581).
    ///
    /// Why/What/Test: see [`Self::legacy_chunk_ids_possible`].
    /// Two callers, both idempotent: `M005ChunkIdEndLine::apply` calls it first
    /// at the end of a successful pass, and
    /// `core::migration::run_migrations`'s `narrow_chunk_id_shapes` calls it at
    /// boot for an index whose stored `schema_version` already reaches the M005
    /// target.
    pub fn set_chunk_ids_migrated(&self) {
        self.legacy_chunk_ids_possible
            .store(false, Ordering::Relaxed);
    }

    /// The shared migration-in-progress flag for this index (#6581).
    ///
    /// Why: M005 runs in a detached boot task that holds `Arc` clones of the
    /// index's state, not `&mut self`, so the flag it raises must be reachable
    /// as an `Arc` rather than through a method on a borrowed indexer.
    /// What: hands out a clone for [`MigrationWindow::open`] to hold.
    /// Test: `a_search_during_the_migration_window_is_refused_not_empty`.
    pub fn migration_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.migration_in_progress)
    }

    /// `true` while a schema migration is rebuilding this index's corpus.
    ///
    /// Why/What/Test: see [`Self::migration_in_progress`].
    pub fn is_migrating(&self) -> bool {
        self.migration_in_progress.load(Ordering::Relaxed)
    }

    /// Drop the in-memory `chunks` map when the index has been idle longer
    /// than `idle_threshold` and a durable corpus can repopulate it.
    ///
    /// Why: see `DEFAULT_CHUNKS_IDLE_EVICT_SECS` — the raw chunk-text map is
    /// the single largest idle-heap contributor per index and is unused on the
    /// query hot path once a redb corpus is wired.
    /// What: a no-op when idle_threshold is zero, no durable corpus is wired,
    /// the map is already empty, or the index was recently active. Otherwise
    /// clears the map, marks `chunks_evicted`, and logs an `info` with the
    /// reclaimed count. The symbol graph is intentionally left hot (rebuilding
    /// it is far more expensive than a redb read). The BM25 corpus and
    /// per-file entities have their own idle-eviction path (issue #2162) —
    /// see [`Self::evict_bm25_entities_if_idle`] in `idle_evict.rs`.
    /// Returns the number of chunks evicted (0 when skipped).
    /// Test: `idle_eviction_drops_and_lazily_rehydrates_chunks`.
    pub async fn evict_chunks_if_idle(&self, idle_threshold: std::time::Duration) -> usize {
        if idle_threshold.is_zero() {
            return 0;
        }
        if self.idle_duration() < idle_threshold {
            return 0;
        }
        let evicted = self.clear_in_memory_chunks().await;
        if evicted > 0 {
            tracing::info!(
                "index '{}': evicted {} in-memory chunks after {}s idle \
                 (durable corpus retained; lazily rehydrates on next access)",
                self.index_id,
                evicted,
                idle_threshold.as_secs(),
            );
        }
        evicted
    }

    /// Unconditionally drop the in-memory `chunks` map (no idle guard, no
    /// logging). Shared by the idle-evict path ([`Self::evict_chunks_if_idle`])
    /// and the memory-pressure reclaim path ([`Self::reclaim_memory_now`],
    /// issue #2846).
    ///
    /// Why: both callers need the identical clear-and-mark logic but differ on
    /// *when* to run it — idle-evict gates on the idle window, pressure reclaim
    /// runs immediately regardless. Factoring the mechanics here keeps them in
    /// exactly one place so the two paths can never drift.
    /// What: a no-op returning 0 when no durable corpus is wired (nothing to
    /// rehydrate from) or the map is already empty. Otherwise clears + shrinks
    /// the map, then — under `rehydrate_generation`'s lock (round-3 review;
    /// see that field's doc comment) — marks `chunks_evicted` and bumps the
    /// generation counter TOGETHER as one critical section, so a concurrent
    /// rehydrate commit can never read the pre-bump generation and then clear
    /// this flag back to `false` after the fact. #8761: all of it happens
    /// under the map's write guard, so a reader that sees an empty map also
    /// sees the flag. Returns the reclaimed chunk count. Callers own any
    /// logging.
    /// Test: exercised by `idle_eviction_drops_and_lazily_rehydrates_chunks`
    /// (idle path) and `memory_pressure_reclaim_now_clears_caches` (pressure
    /// path); `rehydrate_commit_skips_flag_clear_when_evict_races_it` and
    /// `rehydrate_commit_survives_evict_racing_the_generation_critical_section`
    /// in `indexer::rehydrate_tests` pin the race itself;
    /// `a_reclaim_between_the_wait_and_the_pre_upsert_read_is_waited_out`
    /// pins the flag-before-release order.
    async fn clear_in_memory_chunks(&self) -> usize {
        if self.corpus.is_none() {
            return 0;
        }
        let mut chunks = self.chunks.write().await;
        if chunks.is_empty() {
            return 0;
        }
        let evicted = chunks.len();
        chunks.clear();
        chunks.shrink_to_fit();
        // Issue #3683 round-3 review (remaining HIGH): the flag-set and the
        // generation bump MUST happen under the same lock acquisition as a
        // single critical section — see `rehydrate_generation`'s doc comment.
        // A short, never-awaited-while-held std Mutex critical section (no
        // I/O, no `.await` inside it).
        // #8761: both land before the write guard drops, so no reader sees the
        // emptied map with the flag still clear. Lock order is chunks, then
        // generation; nothing takes `chunks` while holding the generation lock.
        {
            let mut generation = self
                .rehydrate_generation
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.chunks_evicted.store(true, Ordering::Relaxed);
            *generation += 1;
        }
        drop(chunks);
        evicted
    }

    /// Repopulate the in-memory `chunks` map from the durable corpus if it was
    /// previously evicted while idle.
    ///
    /// Why (issue #3683 slice 1): this used to run the redb scan + map
    /// publish inline, awaited directly by the caller — including interactive
    /// query handlers wrapped in `with_query_deadline`'s
    /// `tokio::time::timeout`. On a query-deadline cancellation the whole
    /// awaited future (scan + publish) was dropped mid-flight, discarding
    /// completed work and leaving the index cold for the next query
    /// (livelock under repeated timeouts on a large corpus — see
    /// `idle_evict::ensure_corpus_rehydrated`). It's also the exact same
    /// `load_all_chunks()` scan `ensure_bm25_entities_loaded` independently
    /// re-ran, doubling the O(corpus) cost for a query that touches both
    /// lanes.
    /// What: thin wrapper delegating to `idle_evict::ensure_corpus_rehydrated`,
    /// the single consolidated rehydrate path shared with
    /// `ensure_bm25_entities_loaded` — one detached, deduplicated scan
    /// populates chunks + BM25 + entities and survives this caller's own
    /// cancellation.
    /// Test: `idle_eviction_drops_and_lazily_rehydrates_chunks`;
    /// `detached_rehydrate_survives_caller_cancellation` (issue #3683).
    pub(super) async fn ensure_chunks_loaded(&self) {
        self.ensure_corpus_rehydrated().await;
    }

    /// Builder-style setter for the per-index domain vocabulary.
    ///
    /// Why: lets the daemon attach `trusty-search.yaml`'s `domain_terms:`
    /// without leaking the field into every constructor call site.
    /// What: stores the vector verbatim.
    /// Test: see `tests::search_uses_domain_terms_when_provided`.
    pub fn with_domain_terms(mut self, terms: Vec<String>) -> Self {
        self.domain_terms = terms;
        self
    }

    /// Replace the per-index domain vocabulary in place.
    pub fn set_domain_terms(&mut self, terms: Vec<String>) {
        self.domain_terms = terms;
    }

    /// Synchronize `self.skip_kg` with a runtime component-toggle transition
    /// (issue #2984 Phase 1 CRITICAL finding 1).
    ///
    /// Why: `IndexHandle::skip_kg` (the registry-level flag flipped by
    /// `PATCH /indexes/:id/config`) and this field are two independent
    /// copies of the same logical flag — this one is set once at
    /// construction (`persistence_loader::build_indexer_from_entry`) and is
    /// the ONLY copy `load_or_rebuild_symbol_graph` consults. Before this
    /// setter existed, nothing ever flipped it after construction: re-enabling
    /// KG at runtime updated the handle's copy but `catch_up_symbol_graph` ->
    /// `load_or_rebuild_symbol_graph` re-read `self.skip_kg` (still `true`)
    /// and silently no-op'd — `/status` reported `kg: true` + graph stage
    /// `Ready`, but the in-memory graph stayed empty until the next daemon
    /// restart. Callers MUST call this (in both directions — also `true` on
    /// disable, so a later warm-boot-style check never sees a stale `false`)
    /// before triggering a catch-up.
    /// What: assigns `self.skip_kg = skip_kg` directly.
    /// Test: `service::server::tests_components::patch_kg_on_reloads_persisted_graph_for_indexer_built_with_skip_kg_true`.
    pub fn set_skip_kg(&mut self, skip_kg: bool) {
        self.skip_kg = skip_kg;
    }

    /// Synchronize [`Self::skip_vector`] with a runtime component toggle (#3048).
    ///
    /// Why: `PATCH /indexes/:id/config { "vector": … }` rebuilds the
    /// `IndexHandle` but reuses the same `indexer` `Arc`, so without this the
    /// indexer's own copy would keep whatever value construction gave it and a
    /// turn-off would never reach [`Self::index_file`] — the watcher would go
    /// on embedding an index the operator just disabled. The `skip_kg`
    /// counterpart above exists for the identical reason.
    /// What: assigns `self.skip_vector = skip_vector` directly. Callers must
    /// call it in BOTH directions.
    /// Test: `service::server::tests_components::patch_vector_off_stops_index_file_from_embedding`.
    pub fn set_skip_vector(&mut self, skip_vector: bool) {
        self.skip_vector = skip_vector;
    }

    /// The registry-named storage layout (#8438); see `service::storage_layout`.
    pub(crate) fn storage_layout(&self) -> crate::service::storage_layout::StorageLayout {
        self.storage_layout
    }

    /// Record the storage layout the registry entry names (#8438).
    ///
    /// Why: the layout is decided once, from `PersistedIndex::colocated`, and
    /// never re-derived from what exists on disk.
    /// What: overwrites the field and returns `self`.
    /// Test: `service::storage_layout::storage_layout_8438_tests`.
    #[must_use]
    pub(crate) fn with_storage_layout(
        mut self,
        layout: crate::service::storage_layout::StorageLayout,
    ) -> Self {
        self.storage_layout = layout;
        self
    }

    /// Returns a cheap `Arc` snapshot of the current symbol graph.
    ///
    /// Why: the `GET /indexes/{id}/graph` endpoint needs to read the whole
    /// symbol graph without holding a lock.
    /// What: clones the inner `Arc<SymbolGraph>` while holding the read lock.
    /// Test: `graph_report_exports_nodes_and_edges`.
    pub async fn snapshot_symbol_graph(&self) -> Arc<SymbolGraph> {
        Arc::clone(&*self.symbol_graph.read().await)
    }

    /// Borrow the (optional) durable corpus store.
    ///
    /// Why: the reindex orchestrator and symbol-graph paths need the
    /// `CorpusStore` without exposing every internal field.
    /// What: returns `Some(Arc::clone)` when the corpus is wired, `None` for
    /// BM25-only / test indexers.
    /// Test: indirectly via `service::reindex` graph rebuild trigger.
    pub fn corpus_store(&self) -> Option<Arc<crate::core::corpus::CorpusStore>> {
        self.corpus.as_ref().map(Arc::clone)
    }

    /// Attach the embedder and vector store so the full hybrid pipeline can run.
    /// Builder-style; returns `self` for chaining.
    pub fn with_components(
        mut self,
        embedder: Arc<dyn Embedder>,
        store: Arc<dyn VectorStore>,
    ) -> Self {
        self.embedder = Some(embedder);
        self.store = Some(store);
        self
    }

    /// Attach a durable redb-backed [`crate::core::corpus::CorpusStore`]
    /// (issue #28).
    ///
    /// Why: the daemon resolves one `index.redb` per index and wires it in
    /// before warm-boot.
    /// What: stores the `Arc` so both the ingest commit path and the
    /// fire-and-forget persist task can reach it. Issue #4122: a successful
    /// open is exactly the event that makes writes safe again, so this also
    /// lifts any active write quarantine via `clear_corpus_open_failure`
    /// (a no-op on the healthy-boot path, where the flag is already `false`).
    /// #10738: a corpus created empty, or one whose `_meta` stamp does not
    /// match the stored identity, raises the index generation first.
    /// Test: `tests::test_corpus_store_roundtrip`;
    /// `identity_changes_when_the_corpus_is_recreated_empty`;
    /// `successful_reopen_lifts_quarantine_and_leaves_corpus_intact` in
    /// `tests/corpus_open_quarantine_4122.rs` covers the recovery transition.
    pub fn set_corpus_store(&mut self, corpus: Arc<crate::core::corpus::CorpusStore>) {
        // #10738: bump unless the corpus carries the stored identity, so a
        // failed bump is retried at the next attach, across a restart.
        crate::service::index_identity::reconcile_on_attach(&self.index_id, &corpus);
        self.install_corpus(Some(corpus));
        // #7920: from here on, `corpus == None` means detached, not legacy.
        self.corpus_ever_wired = true;
        self.clear_corpus_open_failure();
    }

    /// Swap in a new durable corpus store, returning the one it replaced
    /// (issue #28, Phase 4).
    ///
    /// Why: a `--force` reindex stages its rebuilt corpus in a temp file.
    /// What: replaces `self.corpus` with `Some(corpus)` and returns the prior
    /// value.
    /// Test: `tests::test_force_reindex_atomic_corpus_swap`.
    pub fn swap_corpus_store(
        &mut self,
        corpus: Arc<crate::core::corpus::CorpusStore>,
    ) -> Option<Arc<crate::core::corpus::CorpusStore>> {
        // #7920: see `set_corpus_store`.
        self.corpus_ever_wired = true;
        self.install_corpus(Some(corpus))
    }

    /// Take the durable corpus store out of the indexer, leaving `None`
    /// (issue #28, Phase 4).
    ///
    /// Why: to atomically rename the staging corpus file over the live one,
    /// every `Arc<CorpusStore>` clone pointing at either file must first be
    /// dropped.
    /// What: `Option::take` on `self.corpus`.
    /// Test: `tests::test_force_reindex_atomic_corpus_swap`.
    pub fn take_corpus_store(&mut self) -> Option<Arc<crate::core::corpus::CorpusStore>> {
        if let Some(lane) = &self.lexical {
            lane.detach(); // #14194: no worker opens the store again.
        }
        self.corpus.take()
    }

    /// True iff a durable corpus store is currently wired (issue #28).
    ///
    /// Why: the `--force` reindex orchestrator only performs the atomic
    /// staging-file swap when the index actually has a durable corpus.
    /// What: `self.corpus.is_some()`.
    /// Test: covered by `tests::test_force_reindex_atomic_corpus_swap`.
    pub fn has_corpus_store(&self) -> bool {
        self.corpus.is_some()
    }

    /// Whether this indexer has an embedder wired (issue #601).
    ///
    /// Why: the reindex non-empty gate must distinguish "no embedder configured"
    /// from "embedder present but produced zero vectors".
    /// What: `self.embedder.is_some()`.
    /// Test: `validate::reindex_outcome` unit tests model both branches.
    pub fn has_embedder(&self) -> bool {
        self.embedder.is_some()
    }

    /// Attach (or clear) the daemon-wide priority-lane embed pool's
    /// fast-path cache directly (issue #3748 slice B PR 1).
    ///
    /// Why: the pool is built once, after the shared embedder finishes
    /// warming up (`commands/start/daemon.rs`), and is therefore always
    /// wired onto an already-constructed `CodeIndexer` rather than through
    /// [`Self::with_components`] — mirrors [`Self::set_corpus_store`]. Tests
    /// call this directly to install a pool synchronously with no daemon
    /// state involved; production code should prefer
    /// [`Self::set_embed_pool_source`], which self-heals if the pool is not
    /// yet ready (PR #3784 review, boot-race fix) — it calls back into this
    /// setter internally, so the warn log below covers both paths.
    /// What: stores the `Option<Arc<EmbedPool>>` verbatim; `None` restores
    /// the direct-embedder fallback used by every call site in
    /// `search::lanes` and `ingest::embed`. Logs a `warn` when a caller
    /// explicitly installs `None` — on a production path this means the
    /// index was constructed before the daemon's pool finished installing;
    /// [`Self::resolve_embed_pool`] will self-heal it on the first embed
    /// call after the pool comes online, logged at `info` when it does.
    /// Test: `embed_pool_routing::*` in `core::indexer::tests`;
    /// `embed_pool_routing::index_self_heals_onto_pool_installed_after_construction`
    /// covers the warn-then-heal sequence end to end.
    pub fn set_embed_pool(&mut self, pool: Option<Arc<crate::service::embed_pool::EmbedPool>>) {
        if pool.is_none() {
            tracing::warn!(
                index_id = %self.index_id,
                "embed pool not installed for this index yet — falling back to the direct \
                 embedder until it self-heals via embed_pool_source (issue #3748)"
            );
        }
        self.embed_pool.store(pool);
    }

    /// Register the daemon-wide pool slot for lazy self-healing (issue #3748
    /// boot-race fix, PR #3784 review finding 1).
    ///
    /// Why: `restore_one_index` / `restore_index_on_demand` /
    /// `create_index_report` / the relocate handler all resolve the pool
    /// via `state.current_embed_pool()` at construction time — but
    /// `install_embedder` (which unblocks these handlers) completes strictly
    /// BEFORE `install_embed_pool` in `commands/start/daemon.rs`, so a
    /// request landing in that window previously left its `CodeIndexer`
    /// permanently poolless. Storing the daemon's OWN slot (not a one-time
    /// snapshot) lets [`Self::resolve_embed_pool`] re-check it lazily on the
    /// next embed call, closing the window without polling.
    /// What: best-effort non-blocking snapshot via `try_read()` to warm the
    /// fast-path cache immediately when the pool is already installed (the
    /// common case — avoids the source lock entirely thereafter), then
    /// stores the source for later self-healing. A missed `try_read` (lock
    /// momentarily write-held) is treated the same as "not installed yet" —
    /// `resolve_embed_pool`'s `.await` read will catch it on the next call.
    /// Test: `embed_pool_routing::index_self_heals_onto_pool_installed_after_construction`.
    pub fn set_embed_pool_source(
        &mut self,
        source: Arc<RwLock<Option<Arc<crate::service::embed_pool::EmbedPool>>>>,
    ) {
        let snapshot = source.try_read().ok().and_then(|guard| guard.clone());
        self.set_embed_pool(snapshot);
        self.embed_pool_source = Some(source);
    }

    /// Resolve the embed pool for this call, self-healing the fast-path
    /// cache if it was empty at construction time but the daemon's pool has
    /// since come online (issue #3748 boot-race fix).
    ///
    /// Why: `embed_interactive` (search::lanes) and
    /// `embed_chunks_in_batches` (ingest::embed) must never remain
    /// permanently poolless just because they were constructed a few
    /// microseconds before `install_embed_pool` completed.
    /// What: returns the lock-free cached value when present (the
    /// overwhelming common case — zero lock cost). Only when empty AND a
    /// [`Self::embed_pool_source`] is registered does this take the
    /// `.read().await` on the shared daemon slot; a hit there is cached back
    /// into `self.embed_pool` (via `ArcSwapOption::store`, no `&mut self`
    /// needed) so every SUBSEQUENT call on this index is lock-free again,
    /// and logs once at `info` so the self-heal is observable.
    /// Test: `embed_pool_routing::index_self_heals_onto_pool_installed_after_construction`.
    pub(super) async fn resolve_embed_pool(
        &self,
    ) -> Option<Arc<crate::service::embed_pool::EmbedPool>> {
        if let Some(pool) = self.embed_pool.load_full() {
            return Some(pool);
        }
        let source = self.embed_pool_source.as_ref()?;
        let snapshot = source.read().await.clone();
        if let Some(pool) = &snapshot {
            tracing::info!(
                index_id = %self.index_id,
                "embed pool self-healed onto index after initial construction raced the \
                 daemon's pool install (issue #3748 boot-race fix)"
            );
            self.embed_pool.store(Some(Arc::clone(pool)));
        }
        snapshot
    }

    /// Whether this index currently has a resolved embed pool attached
    /// (issue #3748 boot-race fix — `/health` observability, PR #3784
    /// review finding 2).
    ///
    /// Why: `GET /health` needs a lock-free, non-async signal to aggregate
    /// "how many registered indexes are currently poolless" across the
    /// whole registry without touching `embed_pool_source`'s `.await` path
    /// (which would make a health poll block on network-mount-slow or
    /// merely-busy locks — the same reason `try_current_embedder()` exists).
    /// What: `true` iff the fast-path cache is populated. Reports `false`
    /// for an index that WOULD self-heal on its next embed call but hasn't
    /// made one yet — intentional: it reflects the currently-attached state,
    /// not eligibility, mirroring `handle.stages.try_read()`'s fail-open
    /// posture elsewhere in `/health`.
    /// Test: `health_surfaces_indexes_without_embed_pool` in
    /// `service::server::tests_components`.
    pub fn has_embed_pool(&self) -> bool {
        self.embed_pool.load().is_some()
    }
}
