//! `UsearchStore`: HNSW-backed vector store with mmap warm-boot.
//!
//! Why: The HNSW graph is shared across many concurrent search requests;
//! reader-priority locking lets searches run in parallel and keeps the
//! daemon's p50 latency low.
//! What: Wraps usearch's `Index` in `Arc<RwLock<>>`, manages `String` ↔ `u64`
//! key mappings, handles capacity growth, and provides save/load with
//! mmap (view) support for low-RSS warm-boot (#709).
//! Test: see `super::tests`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use tokio::sync::RwLock;
use usearch::{Index, IndexOptions, MetricKind};

use super::super::store_config::{MmapServeMode, VectorQuant};
use super::types::StoreKeyMap;
use super::usearch_recover::SaveVerdict;

/// Derive the staging path a snapshot is written to before it is renamed into
/// place, scoped to THIS process (#4395).
///
/// Why: the staging name used to be deterministic — `hnsw.usearch.tmp` and
/// `hnsw.keys.json.tmp` — and `hnsw.usearch` has no cross-process lock. The
/// `save_lock` serialises two savers *inside one daemon*; it says nothing about
/// two daemons. That case is not hypothetical: colocated indexes keep their
/// snapshot in the project root (`<repo>/.trusty-search/`), OUTSIDE any data
/// directory, so even two perfectly data-dir-isolated daemons indexing the same
/// repo wrote to the identical staging file. One could truncate and rewrite the
/// other's half-finished tmp and rename a spliced snapshot into place. Putting
/// the pid in the name removes the collision instead of trying to coordinate
/// through it — no lock to acquire, nothing to time out, and it holds for
/// colocated stores where no daemon lock reaches.
///
/// What: `<path minus final extension>.<ext>.<pid>.tmp`. Callers pass the
/// extension the finished file will carry (`usearch`, `json`) so the staging
/// name still sorts and reads next to its target.
///
/// Residual, stated rather than papered over: a process SIGKILLed between the
/// write and the rename leaves its staging file behind, and a per-pid name means
/// a later process no longer overwrites it. That is one small file per
/// (index, killed pid), and #4393's widened termination window is what makes the
/// kill rare. The alternative — a shared name that IS overwritten — is the bug.
///
/// Test: `tests::test_staging_path_is_process_scoped`.
pub(super) fn staging_path(path: &Path, ext: &str) -> PathBuf {
    path.with_extension(format!("{ext}.{}.tmp", std::process::id()))
}

/// Initial reserved capacity for a new HNSW index. Grows geometrically on demand.
///
/// Why (memory fix): we register one HNSW index per project, and the daemon
/// is expected to hold hundreds of them resident (~243 on the reference
/// host). usearch's `reserve()` pre-allocates the HNSW arena tape for the
/// requested slot count even when the index is empty — at ~20 MB of overhead
/// per empty 1 024-slot arena, 238 unused indexes would burn ~4.8 GB of RSS
/// before a single chunk is added. New indexes are almost always empty at
/// creation time and grow on demand via `ensure_capacity` (geometric ×2
/// growth), so a tiny initial reserve is enough to avoid pathological reserve
/// churn on the first batch of inserts without burning RAM on cold indexes.
pub(super) const INITIAL_CAPACITY: usize = 64;

/// Default hard cap on the HNSW index size. The usearch `IndexOptions` API
/// (v2.25) does not expose a `max_elements` field directly, so we enforce the
/// cap in `ensure_capacity` / `upsert_batch`: once the index would grow past
/// this many vectors, subsequent inserts return an error so the daemon can
/// bound RAM (~6 GB at 1M × 384-dim × 4 bytes plus graph overhead).
const DEFAULT_HNSW_MAX_ELEMENTS: usize = 1_000_000;

/// Minimum on-disk HNSW snapshot size that is considered "populated" for the
/// data-loss guard in [`UsearchStore::save`] (issue #1711).
///
/// Why: A freshly-created empty HNSW snapshot written by usearch is a few
/// hundred bytes of header/metadata. A snapshot that contains real vector data
/// is at minimum several KB of graph structure even for tiny indexes. 100 KB is
/// a conservative threshold well above any empty snapshot and well below any
/// snapshot with meaningful data, making it a reliable sentinel for the guard.
///
/// Exposed as `pub(super)` so the store tests can reference it without
/// hard-coding a magic literal.
///
/// Caveat: this guard catches only the exact-0-vector case. A non-zero but
/// catastrophically-partial in-memory index (e.g., mid-reindex 5k of 312k
/// vectors) is caught by the separate shrink guard, see
/// [`SHRINK_GUARD_RATIO_DIVISOR`] (issue #1717).
pub(super) const POPULATED_SNAPSHOT_THRESHOLD_BYTES: u64 = 100_000; // 100 KB

/// Minimum on-disk vector count (per the sidecar's `id_to_key` map) before the
/// [`SHRINK_GUARD_RATIO_DIVISOR`] shrink guard applies in [`UsearchStore::save`]
/// (issue #1717).
///
/// Why: below this floor, a shrink is cheap to recover from (a full reindex of
/// a small index is seconds, not minutes) and small indexes legitimately churn
/// by a large relative percentage during normal operation (e.g. test fixtures,
/// a handful of files). The catastrophic-partial-reindex scenario this guard
/// targets only matters at a scale where losing the data is actually painful.
///
/// Consequence: for any index whose on-disk sidecar reports fewer than 1,000
/// vectors, this ratio guard is INERT — it never fires, at any shrink ratio,
/// including a full drop to 0 handled instead by the separate #1711 guard
/// (see [`POPULATED_SNAPSHOT_THRESHOLD_BYTES`]) and a non-zero small-index
/// partial reindex is not protected by either guard. Small indexes rely
/// entirely on the exact `ReindexStatus::Running` check in
/// `service::shutdown_flush` for shutdown-time protection — same as large
/// ones — this floor only disables the size-based heuristic, not that check.
pub(super) const SHRINK_GUARD_MIN_ON_DISK_VECTORS: usize = 1_000;

/// Divisor applied to the "explained" on-disk vector count (on-disk count
/// minus tracked removals since the last save) to compute the shrink-guard
/// refusal threshold (issue #1717 — the #1711 follow-up).
///
/// Why: the #1711 guard (see [`POPULATED_SNAPSHOT_THRESHOLD_BYTES`]) only
/// catches the exact-0-vector case. A background reindex that is only
/// partially complete when SIGTERM lands (e.g. 5k of 312k vectors upserted)
/// is non-zero, so that guard does not fire, and the partial state would
/// silently overwrite a complete on-disk snapshot. This guard extends the
/// same philosophy to any drastic, *unexplained* shrink: if the new in-memory
/// vector count — even after crediting every tracked [`UsearchStore::remove`]
/// call since the last successful save — is less than half of what the
/// on-disk sidecar claims, the save is refused and the on-disk snapshot is
/// preserved.
///
/// Tracking removals (rather than a bare percentage threshold) is what makes
/// legitimate shrinkage safe: deleting documents, pruning stale files during a
/// reindex, or any other deliberate reduction in corpus size goes through
/// [`UsearchStore::remove`], which increments `removed_since_save`. A save
/// whose shrink is fully accounted for by tracked removals is never refused,
/// no matter how large the reduction — the guard only fires on vectors that
/// are simply *missing* with no recorded reason, which is exactly the
/// signature of a reindex interrupted mid-flight.
///
/// Residual-risk caveat (issue #1717 code review, round 2): a magnitude ratio
/// is inherently a heuristic, no matter where the divisor is set — it CANNOT
/// by itself distinguish "a reindex interrupted at 91% complete" from "a
/// legitimate reindex that simply produced 91% as many vectors," because both
/// look identical to a size comparison alone. Concretely, with the divisor at
/// 2 (50%): an interruption anywhere in the 50%-99% completion range produces
/// an in-memory count that is NOT caught by this guard and WOULD be published
/// — e.g. on-disk 312,000 vectors, SIGTERM at 200,000 (64% done, no tracked
/// removals): `explained_floor = 312,000`, refusal threshold `156,000`, and
/// `200,000 >= 156,000` lets the save through, silently discarding the
/// remaining 112,000 vectors. Raising the divisor narrows but can never close
/// this window for the same structural reason.
///
/// This guard is therefore NOT what closes that window for the shutdown race
/// #1717 reports. The actual closure is
/// [`crate::service::shutdown_flush::flush_one_index_on_shutdown`]'s exact
/// `ReindexStatus::Running` check, added alongside this guard: at shutdown,
/// the caller *knows* (via `SearchAppState::reindex_progress`) whether a
/// reindex for this index is still in flight, and skips the flush entirely
/// when it is — no heuristic, no percentage, correct at every completion
/// percentage. That exact check exists ONLY in `shutdown_flush.rs`, on the
/// graceful-shutdown path.
///
/// This ratio guard remains in `save()` as defense-in-depth for every OTHER
/// caller. For the one that used to matter in practice — the periodic
/// incremental persister (`core::indexer::persist_hnsw::spawn_incremental_persist`,
/// called every `HNSW_SNAPSHOT_BATCH_INTERVAL` batches during EVERY reindex,
/// plus once forced after the batch loop) — this guard alone provided
/// essentially no protection on a reindex large enough to matter, because
/// reindex progress is monotonic: on any reindex whose final vector count
/// exceeds roughly double the on-disk starting count, the persister's own
/// routine, healthy checkpoints WOULD cross this guard's 50% threshold as
/// normal forward progress, overwriting the complete pre-reindex snapshot
/// with a partial, still-growing one during ordinary operation. That gap is
/// closed by #3975's staged-write-then-swap: while a reindex is in flight
/// (`CodeIndexer::begin_reindex_staging`), every periodic checkpoint is
/// redirected to a staging path instead of the live snapshot
/// (`core::indexer::persist_hnsw::spawn_incremental_persist`), and the live
/// snapshot is only replaced once by
/// `service::reindex::hnsw_swap::commit_staged_hnsw_swap` after the reindex
/// finishes and any in-flight checkpoint has quiesced. This ratio guard is no
/// longer that path's only line of defense; see #3975.
pub(super) const SHRINK_GUARD_RATIO_DIVISOR: usize = 2; // refuse below 50%

/// Minimum plausible bytes-per-dimension-per-vector used to compute the
/// pre-`view()` safety floor in [`UsearchStore::load_from`] (issue #2922).
///
/// Why: this is a **safety** floor, not just a data-quality one. Testing the
/// #2922 scenario (a shutdown flush truncating `hnsw.usearch` mid-write) found
/// that calling `usearch::Index::view` on a small truncated/garbage file does
/// **not** reliably return an `Err` — it can **SIGSEGV the whole process**.
/// usearch's binary format trusts header-embedded size/offset fields when
/// mapping the point/graph regions; a file truncated below the point where
/// those fields live (or with a mangled header) leads the C++ side to read or
/// map past the actual file extent, which is undefined behaviour from
/// userspace's perspective — no `Result::Err`, no panic Rust can `catch_unwind`,
/// just a crash. The only safe mitigation available without deep knowledge of
/// usearch's on-disk layout is to never call `view()` at all when the file is
/// implausibly small for the vector count the sidecar claims.
///
/// A *flat* byte floor doesn't work: this codebase's own test suite builds
/// tiny `dim=4` stores whose real, valid, fully-loadable snapshots are as
/// small as ~270 bytes for 1 vector — smaller than any flat floor generous
/// enough to also tolerate quantized (int8) production stores. Instead the
/// floor scales with the sidecar's own claimed size: at minimum 1 byte per
/// dimension per vector (the raw point data alone, permissive enough to cover
/// int8-quantized stores as well as f32 ones) plus a small fixed per-vector
/// allowance for graph/header bookkeeping — comfortably above a truncation as
/// extreme as the reported 586 MB → 112-byte case (a real dim≈384,
/// tens-of-thousands-of-vectors snapshot has a floor in the tens of
/// megabytes) while staying well under this codebase's own tiny test/dev
/// snapshots.
/// What: `expected_chunks * (dim * MIN_BYTES_PER_DIM_PER_VECTOR +
/// MIN_FIXED_OVERHEAD_BYTES_PER_VECTOR)`, checked in [`UsearchStore::load_from`]
/// before the `view()` call, only when the sidecar's `id_to_key` is non-empty
/// (a legitimately empty snapshot can be a genuine few hundred bytes and must
/// not be flagged).
/// Test: `tests::test_load_undersized_hnsw_binary_with_valid_sidecar_returns_none_without_crashing`,
/// `tests::test_load_tiny_legitimate_snapshot_does_not_trip_size_floor`.
pub(super) const MIN_BYTES_PER_DIM_PER_VECTOR: u64 = 1;

/// Fixed per-vector byte allowance added to the [`MIN_BYTES_PER_DIM_PER_VECTOR`]
/// scaling term — see that constant's doc for the full rationale. Deliberately
/// small (well under the ~150-270 bytes/vector overhead this codebase's own
/// tiny `dim=4` test snapshots exhibit) so the floor never false-positives on
/// a genuine small index while still rejecting a handful-of-bytes truncation.
pub(super) const MIN_FIXED_OVERHEAD_BYTES_PER_VECTOR: u64 = 32;

/// Read the HNSW max-elements cap from the environment, with a sane default.
/// Shared with `TRUSTY_MAX_CHUNKS` so a single knob bounds both the chunk
/// corpus and the vector store.
pub(super) fn hnsw_max_elements() -> usize {
    std::env::var("TRUSTY_MAX_CHUNKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n: &usize| n > 0)
        .unwrap_or(DEFAULT_HNSW_MAX_ELEMENTS)
}

/// Classify an embedding vector as safe to insert into a cosine-metric HNSW.
///
/// Why (issue #128): the CoreML execution provider intermittently emits NaN
/// or all-zero embedding vectors for a small fraction of chunks. usearch's
/// cosine metric divides by the vector norm, so an all-zero vector yields
/// `NaN` distances that poison every subsequent nearest-neighbour query, and
/// a NaN component does the same. Neither is reliably rejected by usearch's
/// `add`, so the batch-upsert path must screen vectors itself rather than
/// trusting the backend to fail loudly.
/// What: returns `Err(reason)` when the vector contains a non-finite
/// component (NaN / ±Inf) or has an effectively-zero L2 norm; otherwise
/// `Ok(())`. The reason string is suitable for a `warn` log.
/// Test: `tests::test_upsert_batch_isolates_bad_vector` feeds a NaN and a
/// zero vector through `upsert_batch` and asserts the good vectors survive.
pub(super) fn validate_embedding(v: &[f32]) -> std::result::Result<(), &'static str> {
    let mut sum_sq = 0.0f32;
    for &x in v {
        if !x.is_finite() {
            return Err("contains a non-finite component (NaN or infinity)");
        }
        sum_sq += x * x;
    }
    // A cosine-metric index cannot normalise a zero vector; treat anything
    // below this tiny threshold as degenerate.
    if sum_sq < 1e-12 {
        return Err("is an all-zero (degenerate) vector");
    }
    Ok(())
}

/// Collapse a batch to one entry per chunk id, keeping the last occurrence.
///
/// Why (#6571): this store holds one vector per chunk id, and `upsert_batch`
/// assumed its input already did. A batch carrying an id twice resolved one
/// usearch key for both, added the first, and failed the second with usearch's
/// "Duplicate keys not allowed in high-level wrappers" — whereupon the
/// failure-rollback path removed the id→key mapping the successful add had just
/// installed, leaving a vector in the graph that nothing could reach. A minified
/// JS bundle reached this every reindex: `walk::make_chunk_id` omits the end
/// line, so a one-line bundle's many `function e(…)` declarations all share the
/// id `…/index.js::Function::e::1`.
///
/// What: last occurrence wins, matching upsert semantics — a caller sending the
/// same id twice means the later vector. Output order follows the position of
/// each id's surviving occurrence, so a batch with no duplicates comes back in
/// its original order and pays only one hash pass.
///
/// Test: `tests::test_upsert_batch_collapses_duplicate_ids`.
pub(super) fn dedupe_last_by_id(items: &[(String, Vec<f32>)]) -> Vec<(&str, &[f32])> {
    let mut last_at: HashMap<&str, usize> = HashMap::with_capacity(items.len());
    for (i, (id, _)) in items.iter().enumerate() {
        last_at.insert(id.as_str(), i);
    }
    if last_at.len() == items.len() {
        return items
            .iter()
            .map(|(id, v)| (id.as_str(), v.as_slice()))
            .collect();
    }
    items
        .iter()
        .enumerate()
        .filter(|(i, (id, _))| last_at.get(id.as_str()) == Some(i))
        .map(|(_, (id, v))| (id.as_str(), v.as_slice()))
        .collect()
}

/// `UsearchStore`: usearch HNSW index wrapped in `Arc<RwLock<>>` for concurrent reads.
///
/// Why: The HNSW graph is shared across many concurrent search requests; reader-priority
/// locking lets searches run in parallel and keeps the daemon's p50 latency low.
/// What: Maps `String` chunk IDs ↔ `u64` usearch keys, manages capacity growth, and
/// translates cosine distances back into similarity scores (`1 - d`) so callers see
/// "higher = better" like the rest of the pipeline.
/// Test: `tests::test_upsert_and_search` adds three vectors and asserts the exact-match
/// vector ranks first; `test_remove` and `test_concurrent_reads` cover lifecycle and
/// reader parallelism.
pub struct UsearchStore {
    pub(super) index: Arc<RwLock<Index>>,
    /// chunk_id → usearch u64 key
    pub(super) id_to_key: Arc<RwLock<HashMap<String, u64>>>,
    /// usearch u64 key → chunk_id (needed to translate `Matches.keys` back to strings)
    pub(super) key_to_id: Arc<RwLock<HashMap<u64, String>>>,
    /// Monotonic key generator. Never reused, even after `remove`, so KG/BM25 layers
    /// that may still hold a stale key can't accidentally collide with a fresh insert.
    pub(super) next_key: Arc<AtomicU64>,
    pub(super) dim: usize,
    /// `true` when the underlying HNSW was opened via `Index::view` (mmap, read-only)
    /// rather than `Index::load` (heap copy). Mutating operations must promote the
    /// index to a mutable copy first via [`Self::promote_view_to_mutable`].
    ///
    /// Why (memory fix): warm-boot used to `Index::load` every snapshot, copying
    /// the whole HNSW arena to heap. `view` keeps it mapped (OS page cache picks
    /// residency), dropping warm-boot RSS from ~40 GB to a fraction; #709 makes
    /// this the default and adds `TRUSTY_HNSW_MMAP_SERVE` to opt out.
    /// What: read by [`Self::ensure_mutable`] before every write path (`upsert`,
    /// `upsert_batch`, `remove`, `save`) so the first mutation transparently reloads
    /// the index in mutable mode. Stored as `AtomicBool` so the read path needs no
    /// extra lock.
    pub(super) is_view: Arc<AtomicBool>,
    /// Path the index was loaded from (only set on `load_from`, and — as of
    /// issue #2164 — also on the first successful [`Self::save`]). Required
    /// so a later mutation can promote a view-mode index to mutable by
    /// re-reading the same file via `Index::load`, and so an idle, clean
    /// mutable index can be demoted back to a view via [`Self::try_demote_to_view`].
    pub(super) hnsw_path: Arc<RwLock<Option<PathBuf>>>,
    /// `true` when the in-memory HNSW graph has additions/removals not yet
    /// reflected in the on-disk snapshot at `hnsw_path`.
    ///
    /// Why (issue #2164): re-viewing (mmap-demoting) a mutable index is only
    /// safe when the on-disk snapshot is byte-for-byte the current graph —
    /// otherwise the demotion would silently roll back unsaved vectors the
    /// next time the index is queried or promoted again. This flag is the
    /// single source of truth for that guarantee: every graph-mutating path
    /// (`upsert`, `remove`, `upsert_batch`) sets it `true` via
    /// [`Self::mark_dirty`] before releasing the HNSW write lock;
    /// [`Self::save`] clears it back to `false` once the snapshot is actually
    /// flushed AND no write raced that flush (#6826 — see `write_clock`);
    /// [`Self::promote_view_to_mutable`] clears it because a fresh
    /// `Index::load` is by definition in sync with disk.
    /// What: read by [`Self::try_demote_to_view`] (outside the lock as a fast
    /// pre-check, then again under the write lock as the authoritative
    /// check) to refuse demotion whenever there is unpersisted state.
    /// Test: `tests::test_demote_to_view_full_cycle`,
    /// `tests::test_demote_to_view_skips_when_dirty`.
    pub(super) dirty: Arc<AtomicBool>,
    /// #10195: completed view → mutable promotions, read by the search timings.
    pub(super) promotions: AtomicU64,
    /// When this store's graph was last mutated, and how many mutations have
    /// been recorded (issue #6826). See [`super::usearch_demote::WriteClock`]
    /// for why both readings are needed and
    /// [`Self::try_demote_after_write_cooldown`] for how they are used.
    pub(super) write_clock: Arc<super::usearch_demote::WriteClock>,
    /// Set once by [`super::usearch_close`]'s close when the index is deleted
    /// (#8232); every later use is refused. Never cleared.
    pub(super) closed: AtomicBool,
    /// Outer gate for snapshot capture, publication, and every mutation (#6961).
    ///
    /// Graph/map/path locks are acquired only after this gate. Searches retain
    /// their existing read locks. Promotion and adoption are internal helpers
    /// invoked by gated callers; they must not reacquire this non-reentrant
    /// mutex. A fresh unpublished store may also promote during load.
    ///
    /// Holding the gate across map allocation, graph changes, and batch rollback
    /// prevents save from combining a sidecar from one mutation boundary with
    /// a binary from another. A cancelled mutator can still leave partial state;
    /// this gate does not provide rollback. It also serializes staging writes.
    /// Cancellation while the FFI worker runs still leaves its graph guard
    /// held until serialization finishes; the cancelled saver never publishes.
    /// Test: `super::snapshot_tests::snapshot_excludes_partial_mutations_and_reloads_vector_ids`,
    /// `tests::test_concurrent_saves_are_serialized_and_end_consistent`.
    pub(super) save_lock: Arc<tokio::sync::Mutex<()>>,
    /// Count of [`Self::remove`] calls that actually dropped a vector from the
    /// HNSW graph (not merely an `id_to_key` entry — see the removal-site
    /// comment in `usearch_impl::remove`) since the last successful
    /// [`Self::save`].
    ///
    /// Reset semantics: cleared to 0 ONLY when `save()` actually writes a new
    /// snapshot — after BOTH files are published, not just FFI serialization.
    /// It is deliberately left untouched when publication fails or a save is
    /// REFUSED by either guard (the #1711 zero-vector guard or the #1717
    /// shrink guard): a refused save leaves the on-disk snapshot exactly as
    /// it was, so the tracked removals still need to explain the SAME gap
    /// against that same unchanged baseline on the next save attempt. Clearing
    /// it on refusal would silently un-credit legitimate deletions and could
    /// cause a later, otherwise-safe retry to be wrongly refused too.
    ///
    /// Why (issue #1717): the shrink guard in `save()` needs to distinguish
    /// deliberate deletion (safe, must never be blocked) from vectors that are
    /// simply missing because a background reindex was interrupted before it
    /// finished populating the index (unsafe — must be blocked). Every call to
    /// `remove()` that drops a real vector increments this counter,
    /// "explaining" that much of any shrink observed at save time. See
    /// [`SHRINK_GUARD_RATIO_DIVISOR`] for how it's used — and note that for
    /// the specific shutdown-triggered race #1717 reports, the EXACT fix is
    /// the `ReindexStatus::Running` check in `service::shutdown_flush`; this
    /// counter backs the ratio guard, which remains defense-in-depth for
    /// every other `save()` caller (e.g. periodic incremental persist).
    /// Test: `tests::test_save_allows_legitimate_shrink_after_deletions`,
    /// `tests::test_save_refuses_unexplained_catastrophic_shrink`.
    pub(super) removed_since_save: Arc<AtomicU64>,
    /// #9450: churn since the last graph rebuild, and the heal marker.
    /// Persisted in the sidecar; see [`super::usearch_compact`].
    pub(super) compact: super::usearch_compact::CompactState,
    /// #10303: keys a view-mode removal tombstoned; see `usearch_tombstones`.
    pub(super) tombstones: tokio::sync::Mutex<super::usearch_tombstones::TombstoneState>,
    /// #14095: keeps searches of `index` within usearch's search slots.
    pub(super) slots: super::search_slots::SearchSlots,
    /// #14338: ids with a smaller key were mapped when a failed open left the
    /// graph empty; 0 = none. See [`Self::refuse_if_graph_lost`].
    pub(super) lost_below: AtomicU64,
}

impl UsearchStore {
    /// Construct an empty HNSW index for `dim`-dimensional cosine-similarity vectors.
    ///
    /// Why: All-MiniLM-L6-v2 produces 384-dim embeddings; cosine is the standard
    /// similarity metric for sentence embeddings.
    /// What: Builds a usearch `Index` with `MetricKind::Cos` + env-selected `VectorQuant` precision,
    /// reserves `INITIAL_CAPACITY` slots, and wires up the bidirectional ID map.
    /// Test: `test_len` constructs a fresh store and asserts `len() == 0`.
    pub fn new(dim: usize) -> Result<Self> {
        Self::with_capacity_hint(dim, INITIAL_CAPACITY)
    }

    /// Construct with an estimated final size. The HNSW options come from
    /// [`super::hnsw_tuning::hnsw_tuning`]: above 50K keys a wider graph and a
    /// search beam that grows with the key count; smaller indexes keep
    /// usearch's auto-defaults (0 = library-chosen). `load_from` passes the
    /// snapshot's key count here, which is how a reloaded index gets its beam.
    /// Test: `super::tests_9414::load_from_applies_the_size_scaled_beam`.
    pub fn with_capacity_hint(dim: usize, expected_chunks: usize) -> Result<Self> {
        // #9414: one size-scaled table instead of a single 50K step that kept
        // expansion_search at 64 for every index size.
        let super::hnsw_tuning::HnswTuning {
            connectivity,
            expansion_add,
            expansion_search,
        } = super::hnsw_tuning::hnsw_tuning(expected_chunks);
        let options = IndexOptions {
            dimensions: dim,
            metric: MetricKind::Cos,
            // #6822: this is the ONLY place the env default reaches an index,
            // and it applies to creation only. `load_from` builds its options
            // here too, but usearch's `view`/`load` then rebuild the metric and
            // casts from the snapshot's own header — so an existing f32 index
            // opened under the f16 default is still read as f32.
            quantization: VectorQuant::from_env().scalar_kind(),
            connectivity,
            expansion_add,
            expansion_search,
            multi: false,
        };
        let index = Index::new(&options).map_err(|e| anyhow!("usearch Index::new failed: {e}"))?;
        // Clamp initial reserve to the env max so a runaway hint can't preallocate GBs.
        let initial = expected_chunks
            .max(INITIAL_CAPACITY)
            .min(hnsw_max_elements());
        super::search_slots::reserve(&index, initial)?;

        Ok(Self {
            index: Arc::new(RwLock::new(index)),
            id_to_key: Arc::new(RwLock::new(HashMap::new())),
            key_to_id: Arc::new(RwLock::new(HashMap::new())),
            next_key: Arc::new(AtomicU64::new(1)), // start at 1; reserve 0 as sentinel
            dim,
            // A fresh `new` / `with_capacity_hint` index is always mutable; only
            // `load_from` flips this to `true`.
            is_view: Arc::new(AtomicBool::new(false)),
            hnsw_path: Arc::new(RwLock::new(None)),
            dirty: Arc::new(AtomicBool::new(false)),
            write_clock: Arc::new(super::usearch_demote::WriteClock::new()),
            closed: AtomicBool::new(false),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            removed_since_save: Arc::new(AtomicU64::new(0)),
            compact: super::usearch_compact::CompactState::fresh(),
            promotions: AtomicU64::new(0),
            tombstones: tokio::sync::Mutex::new(Default::default()),
            slots: super::search_slots::SearchSlots::new(),
            lost_below: AtomicU64::new(0),
        })
    }

    /// Vector dimensionality this store was built for.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// `true` while the HNSW is still served from the read-only mmap view (not
    /// yet promoted to a heap copy). Test accessor for the #709 QW#1 no-promotion
    /// invariant — lets integration tests assert the read path stays on the view.
    #[doc(hidden)]
    pub fn in_view_mode(&self) -> bool {
        self.is_view.load(Ordering::Acquire)
    }

    /// Persist the HNSW graph and the `chunk_id → u64 key` sidecar to disk.
    ///
    /// Why (issue #85): on graceful shutdown (and incrementally after each
    /// `commit_parsed_batch`) we save the in-memory HNSW so the daemon can
    /// warm-boot without re-embedding the entire corpus. Without this every
    /// restart costs minutes of re-indexing.
    /// What: holds the outer mutation gate while capturing `id_to_key`,
    /// `next_key`, and the graph, then publishes the prepared binary and sidecar
    /// JSON. Both writes are atomic (tmp + rename) so a crash mid-save never
    /// leaves a partial file. The caller passes the HNSW path; the sidecar is
    /// written next to it with extension `.keys.json`. A data-loss guard
    /// (issue #1711) refuses to overwrite an on-disk snapshot larger than 100 KB
    /// when the in-memory index has 0 vectors, preserving the on-disk state. A
    /// second guard (issue #1717) refuses a catastrophic, unexplained shrink —
    /// see [`SHRINK_GUARD_RATIO_DIVISOR`] — covering the non-zero-but-partial
    /// case the #1711 guard cannot, though ([`SHRINK_GUARD_RATIO_DIVISOR`]'s
    /// doc explains) that guard is a ratio heuristic and does not by itself
    /// close the full window; the shutdown path's exact protection is
    /// `service::shutdown_flush::flush_one_index_on_shutdown`'s
    /// `ReindexStatus::Running` check.
    ///
    /// Recovery (issue #4707): the #1711 refusal above is not the end of the
    /// story. An empty in-memory index paired with a populated on-disk
    /// snapshot means the snapshot is strictly authoritative, so after
    /// refusing the write this method adopts it via
    /// [`Self::adopt_on_disk_snapshot`] — the vector lane recovers without a
    /// reindex instead of serving zero vectors forever. The guard itself is
    /// unchanged and nothing is ever written on that path. The #1717 shrink
    /// refusal deliberately does NOT recover this way: a partial in-memory
    /// index may hold vectors disk does not.
    /// Test: `tests::test_save_load_roundtrip` saves then loads into a fresh
    /// store and asserts a search still returns the original chunk_ids;
    /// `tests::test_save_refuses_to_overwrite_populated_snapshot_with_empty_index`
    /// covers the #1711 guard; `tests::test_save_refuses_unexplained_catastrophic_shrink`
    /// and `tests::test_save_allows_legitimate_shrink_after_deletions` cover the
    /// #1717 guard.
    pub async fn save(&self, hnsw_path: &Path) -> Result<()> {
        self.save_with_publisher(hnsw_path, super::snapshot_publish::publish_snapshot)
            .await
            .map(|_| ())
    }

    /// Share the complete save path with per-call publication fault tests.
    /// `Ok(true)` when the snapshot now holds this store, `Ok(false)` when a
    /// data-loss guard refused the write (#14269).
    /// Test: `super::snapshot_tests::sidecar_rename_failure_preserves_previous_snapshot`.
    pub(super) async fn save_with_publisher(
        &self,
        hnsw_path: &Path,
        publish: impl FnOnce(&Path, &StoreKeyMap) -> Result<()> + Send,
    ) -> Result<bool> {
        // #6961: the graph and maps are captured and published under one
        // outer gate shared by all mutation entry points. Inner locks alone
        // permit a map update to race graph serialization.
        let _save_guard = self.save_lock.clone().lock_owned().await;
        // #8232: a closed store holds an empty graph; saving it would replace
        // the snapshot a deregister-only delete promised to preserve.
        self.refuse_if_closed("save")?;

        // Retain the #6826 epoch check as defense in depth. The outer gate
        // now excludes writers across capture and publication; any future
        // mutation path that bypasses it must still never clear a newer write.
        let epoch_at_start = self.write_clock.epoch();

        // Fast path: in view mode the in-memory state is a mmap of the
        // on-disk snapshot — there is nothing dirty to flush. Skipping the
        // save here avoids rewriting the same bytes on every shutdown and
        // sidesteps usearch's save path entirely while the index is mapped.
        // The sidecar is also already on disk and matches the live keymap.
        if self.is_view.load(Ordering::Acquire) {
            let same_path = {
                let guard = self.hnsw_path.read().await;
                guard.as_deref() == Some(hnsw_path)
            };
            if same_path {
                tracing::debug!(
                    "usearch: skipping save for {} — index is in view mode, snapshot is clean",
                    hnsw_path.display()
                );
                return Ok(true);
            }
            // Save was requested to a different path than the view source.
            // Promote first so we can actually write the index out.
            self.ensure_mutable().await?;
        }

        // The outer mutation gate keeps these maps and the graph at the same
        // completed mutation boundary through capture and publication. The HNSW write lock is required
        // below because usearch's save is `&self` but mutates internal
        // serializer buffers; treating it as a write-side operation matches the
        // rest of this store.
        let mut key_map = {
            let id_to_key = self.id_to_key.read().await;
            StoreKeyMap {
                id_to_key: id_to_key.clone(),
                next_key: self.next_key.load(Ordering::Relaxed),
                dim: self.dim,
                // #9450: captured under the same gate as the graph.
                churn: self.compact.churn(),
                heal_epoch: self.compact.heal_epoch(),
                build_open: self.compact.build_open(), // #14095
                graph: None,
            }
        };

        if let Some(parent) = hnsw_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| anyhow!("create parent of {}: {e}", hnsw_path.display()))?;
        }

        // usearch's `save` takes a `&str` path. We write to a tmp file and
        // rename so callers never observe a half-written snapshot.
        //
        // Defensive guard (issue #1711): refuse to overwrite a large on-disk
        // snapshot with an empty in-memory index. The check runs UNDER the
        // same write-lock scope that owns the save, eliminating the TOCTOU
        // window that existed when the guard used a separate read-lock
        // acquisition. This protects against shutdown races where an
        // uninitialized / just-promoted but not-yet-populated UsearchStore
        // flushes 0 vectors over a fully-populated on-disk snapshot.
        //
        // Shrink guard (issue #1717 — the #1711 follow-up): refuse to
        // overwrite a large on-disk snapshot with a drastically SMALLER
        // in-memory index unless the shrink is fully explained by tracked
        // `remove()` calls since the last save. Catches the case the #1711
        // 0-vector guard above cannot: a mid-reindex partial state (non-zero,
        // but catastrophically incomplete — e.g. 5k of 312k vectors) that
        // races a SIGTERM shutdown flush before the reindex finishes. See
        // [`SHRINK_GUARD_RATIO_DIVISOR`] for the full rationale, including how
        // legitimate shrinkage (document deletion, pruning, a deliberate
        // reindex of a smaller corpus) stays unblocked.
        let tmp_hnsw = staging_path(hnsw_path, "usearch");
        let tmp_hnsw_str = tmp_hnsw
            .to_str()
            .ok_or_else(|| anyhow!("non-utf8 path: {}", tmp_hnsw.display()))?
            .to_string();
        {
            // Issue #1746: usearch's `Index::save` is a blocking C++ FFI call
            // that never yields to the async runtime. Running it inline on a
            // tokio worker thread meant a stalled save (large HNSW graph,
            // slow/stalled disk) pinned that worker for the call's entire
            // duration; if enough concurrent saves stalled simultaneously
            // (>= the runtime's worker count) no worker was left free to
            // drive any `tokio::time::timeout` waiting on the flush, so the
            // deadline in `service::shutdown_flush` could never fire. Move
            // the write-lock acquisition, the #1711 size guard, and the save
            // call itself onto the blocking thread pool via `spawn_blocking`
            // — the same idiom already used for the chunk-JSON build in
            // `indexer::persist_hnsw`'s incremental-persist path — so a
            // stalled save only ever occupies a blocking-pool thread and
            // never starves the async runtime's workers. `write_owned` (not
            // `write`) is required so the guard can move into the `'static`
            // closure `spawn_blocking` demands.
            let index_guard = self.index.clone().write_owned().await;
            let hnsw_path_owned = hnsw_path.to_path_buf();
            let removed_since_save = self.removed_since_save.clone();
            let saved = tokio::task::spawn_blocking(move || -> Result<SaveVerdict> {
                // Guard: check size under the write lock so there is no
                // window between the check and the save call.
                if index_guard.size() == 0 {
                    if let Ok(meta) = std::fs::metadata(&hnsw_path_owned) {
                        if meta.len() > POPULATED_SNAPSHOT_THRESHOLD_BYTES {
                            tracing::error!(
                                "usearch: REFUSING to overwrite populated snapshot {} \
                                 ({} bytes on disk) with an empty in-memory index \
                                 (issue #1711 — data-loss guard). \
                                 On-disk snapshot is preserved.",
                                hnsw_path_owned.display(),
                                meta.len()
                            );
                            return Ok(SaveVerdict::RefusedEmptyOverPopulated);
                        }
                    }
                }

                // Issue #1717 shrink guard: read the OLD sidecar (still on
                // disk — we have not touched it yet; only the tmp file gets
                // written below) to learn the on-disk vector count, then
                // compare against the new in-memory count, crediting every
                // tracked removal since the last save.
                let new_size = index_guard.size();
                let on_disk_sidecar = hnsw_path_owned.with_extension("keys.json");
                let on_disk_count = std::fs::read(&on_disk_sidecar)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<StoreKeyMap>(&bytes).ok())
                    .map(|m| m.id_to_key.len());
                if let Some(on_disk_count) = on_disk_count {
                    if on_disk_count >= SHRINK_GUARD_MIN_ON_DISK_VECTORS {
                        let removed = removed_since_save.load(Ordering::Acquire) as usize;
                        let explained_floor = on_disk_count.saturating_sub(removed);
                        let refusal_threshold = explained_floor / SHRINK_GUARD_RATIO_DIVISOR;
                        if new_size < refusal_threshold {
                            tracing::error!(
                                "usearch: REFUSING to overwrite populated snapshot {} \
                                 ({} vectors on disk) with a catastrophically smaller \
                                 in-memory index ({} vectors; {} tracked removal(s) since \
                                 last save only explain a floor of {} vectors) — likely an \
                                 interrupted background reindex racing shutdown (issue #1717 \
                                 — data-loss guard). On-disk snapshot is preserved.",
                                hnsw_path_owned.display(),
                                on_disk_count,
                                new_size,
                                removed,
                                explained_floor,
                            );
                            return Ok(SaveVerdict::RefusedShrink);
                        }
                    }
                }

                index_guard
                    .save(&tmp_hnsw_str)
                    .map_err(|e| anyhow!("usearch save failed: {e}"))?;
                Ok(SaveVerdict::Saved)
            })
            .await;
            // #4395: the staging file is now process-scoped, so nothing else
            // will overwrite ours on the next save — clear it ourselves on
            // every failure path rather than leaving it to be reclaimed by a
            // collision that no longer happens.
            let saved = match saved {
                Ok(Ok(verdict)) => verdict,
                Ok(Err(e)) => {
                    let _ = std::fs::remove_file(&tmp_hnsw);
                    return Err(e);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_hnsw);
                    return Err(anyhow!("usearch save task panicked: {e}"));
                }
            };
            match saved {
                SaveVerdict::Saved => {}
                // #1717: a partial in-memory index may hold vectors the
                // on-disk snapshot lacks — adopting disk here could discard
                // live state, so this refusal stays terminal.
                SaveVerdict::RefusedShrink => return Ok(false),
                // #4707: the empty-over-populated refusal above proves the
                // on-disk snapshot is strictly better than what we hold. Take
                // it, so the vector lane recovers without a reindex instead of
                // serving zero vectors forever. The refusal itself stands —
                // nothing was written — and adoption only ever moves in-memory
                // state towards disk (see `adopt_on_disk_snapshot`).
                SaveVerdict::RefusedEmptyOverPopulated => {
                    match self.adopt_on_disk_snapshot(hnsw_path).await {
                        Ok(true) => {}
                        Ok(false) => tracing::error!(
                            "usearch: index at {} is EMPTY in memory and its on-disk snapshot \
                             could not be adopted — the vector lane is unrecoverable without a \
                             reindex (issue #4707). Run `trusty-search index <path> --force`.",
                            hnsw_path.display()
                        ),
                        Err(e) => tracing::error!(
                            "usearch: recovery from on-disk snapshot {} failed ({e}) — the \
                             vector lane is unrecoverable without a reindex (issue #4707)",
                            hnsw_path.display()
                        ),
                    }
                    return Ok(false);
                }
            }
        }
        // #9450: the sidecar names the binary it is published with.
        key_map.graph = super::usearch_compact::graph_stamp(&tmp_hnsw);
        publish(hnsw_path, &key_map)?;
        // #10303: the published pair carries every removal; its tombstones go.
        self.clear_tombstones_after_publish(hnsw_path).await;
        // Only a published pair establishes a new baseline for shrink credit.
        self.removed_since_save.store(0, Ordering::Release);

        // The on-disk snapshot now matches the in-memory graph exactly: clear
        // the dirty flag (issue #2164) so the idle sweep can demote this
        // store back to a view once it goes idle, and remember the path so a
        // store that was never `load_from`-ed (e.g. a brand-new index built
        // via `new()`) becomes demotion-eligible after its first save.
        //
        // #6826: unless a write raced this save. `dirty` then stays set and the
        // store simply is not demotion-eligible until the next save catches up
        // — a missed reclamation cycle, never a lost vector.
        if self.write_clock.epoch() == epoch_at_start {
            self.dirty.store(false, Ordering::Release);
        } else {
            tracing::debug!(
                "usearch: a write raced the save of {} — leaving the store marked dirty \
                 so the demote sweep skips it (issue #6826)",
                hnsw_path.display()
            );
        }
        {
            let mut path_guard = self.hnsw_path.write().await;
            if path_guard.as_deref() != Some(hnsw_path) {
                *path_guard = Some(hnsw_path.to_path_buf());
            }
        }
        Ok(true)
    }

    /// Load a previously-saved HNSW snapshot and its key sidecar.
    ///
    /// Why: counterpart of [`Self::save`]. On daemon startup or `create_index`
    /// the registered index can boot with its vectors restored — no re-embed
    /// pass required.
    ///
    /// Why (memory fix): the daemon holds one HNSW index per project resident
    /// at the same time (~243 on the reference host). The previous
    /// implementation called `Index::load`, which deserializes the entire
    /// graph + vector arena into heap RAM. That pushed warm-boot RSS to ~40 GB
    /// even though most of those indexes never serve a single write in a
    /// given session. This path now uses `Index::view`, which memory-maps the
    /// snapshot file and lets the OS page cache lazily fault in pages as
    /// they're actually touched by search. The first write to any given index
    /// transparently promotes its in-memory state back to a mutable copy via
    /// [`Self::ensure_mutable`] (see `upsert`, `upsert_batch`, `remove`).
    ///
    /// What: builds a fresh `Index` with options matching `with_capacity_hint`,
    /// calls usearch's `view(path)`, then reads the sidecar to restore the
    /// string ↔ key mappings and `next_key`. The store is marked
    /// `is_view = true` and remembers the file path so a later mutation can
    /// reload the index in mutable mode. If either file is missing or
    /// corrupt, returns `Ok(None)` so callers fall back to a fresh empty
    /// store instead of crashing the daemon.
    /// Test: `tests::test_save_load_roundtrip` covers the happy path; a
    /// `tests::test_load_missing_returns_none` covers the absent-file branch;
    /// `tests::test_view_promotes_to_mutable_on_write` exercises the
    /// view → mutable promotion when a load is followed by an upsert.
    /// #10301: sidecar entries whose key the graph lacks are dropped before
    /// the maps are rehydrated; a reconcile that cannot cover the graph
    /// discards the snapshot (`Ok(None)`). Test:
    /// `usearch_reconcile::tests::a_view_load_reconciles_without_promoting_or_writing`.
    pub async fn load_from(hnsw_path: &Path) -> Result<Option<Self>> {
        // #2936: reap staging files a SIGKILLed process abandoned beside this
        // snapshot. Runs FIRST, before the existence checks below, because an
        // orphan can outlive the snapshot it was staged for. Best-effort by
        // construction — see `reap_orphan_staging_files`.
        super::staging_reap::reap_orphan_staging_files(hnsw_path);

        let sidecar = hnsw_path.with_extension("keys.json");
        if !hnsw_path.exists() || !sidecar.exists() {
            return Ok(None);
        }

        let json = match std::fs::read(&sidecar) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    "could not read hnsw key sidecar {}: {e} — discarding snapshot",
                    sidecar.display()
                );
                return Ok(None);
            }
        };
        let mut key_map: StoreKeyMap = match serde_json::from_slice(&json) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    "hnsw key sidecar {} is corrupt ({e}) — discarding snapshot",
                    sidecar.display()
                );
                return Ok(None);
            }
        };

        let expected_chunks = key_map.id_to_key.len();

        // Safety floor (issue #2922) — see `MIN_BYTES_PER_DIM_PER_VECTOR`. Must
        // run BEFORE any `Index::view()` call: viewing a truncated/corrupt
        // file below this size is not just a data-loss risk, it can SIGSEGV
        // the process. Only applies when vectors are actually expected — a
        // legitimately empty snapshot is a genuine few hundred bytes, and the
        // floor scales with the sidecar's own claimed size so it never flags
        // a genuine tiny (e.g. low-dim test) snapshot.
        if expected_chunks > 0 {
            let per_vector_bytes = (key_map.dim as u64)
                .saturating_mul(MIN_BYTES_PER_DIM_PER_VECTOR)
                .saturating_add(MIN_FIXED_OVERHEAD_BYTES_PER_VECTOR);
            let min_plausible_bytes = (expected_chunks as u64).saturating_mul(per_vector_bytes);
            let on_disk_bytes = std::fs::metadata(hnsw_path).map(|m| m.len()).unwrap_or(0);
            if on_disk_bytes < min_plausible_bytes {
                tracing::error!(
                    "usearch: snapshot {} is only {} bytes but its sidecar {} expects {} \
                     vectors of dim {} (minimum plausible size {} bytes) — refusing to \
                     view() an implausibly small/truncated file (issue #2922). Discarding \
                     and falling back to a fresh (BM25-only until reindex) store.",
                    hnsw_path.display(),
                    on_disk_bytes,
                    sidecar.display(),
                    expected_chunks,
                    key_map.dim,
                    min_plausible_bytes,
                );
                return Ok(None);
            }
        }

        // #6822: the options this builds carry the env-selected quantization,
        // but the `view()` below overwrites the metric and casts from the
        // snapshot's `head.kind_scalar` (usearch `index_dense.hpp`, both the
        // `load` and `view` paths). An existing f32 snapshot therefore stays
        // f32 under the f16 default — the default-flip cannot re-quantize or
        // re-interpret a byte of an already-built index.
        let store = Self::with_capacity_hint(key_map.dim, expected_chunks)?;
        let hnsw_str = match hnsw_path.to_str() {
            Some(s) => s,
            None => {
                tracing::warn!(
                    "non-utf8 hnsw path {} — discarding snapshot",
                    hnsw_path.display()
                );
                return Ok(None);
            }
        };
        {
            let index = store.index.write().await;
            // Use `view` (mmap) not `load` (heap copy) so RSS stays small; the OS
            // page cache services read-only search and the first write promotes
            // back to a mutable copy via `ensure_mutable` (#709 QW#1).
            // #14484: a failed `Index::view` would close descriptor 0.
            // Nothing to settle for an emptied graph: this new store is dropped.
            if let Err(e) = super::snapshot_view::view_snapshot(&index, hnsw_str, || {}) {
                tracing::warn!(
                    "usearch failed to view {} ({e}) — discarding snapshot",
                    hnsw_path.display()
                );
                return Ok(None);
            }
            // NOTE: `reserve` would mutate (invalidate) the view; skip it — the
            // eventual `ensure_mutable` reserves on first write.

            // Data-loss detection (issue #2922): a truncated `.usearch` binary
            // (e.g. a shutdown flush cut off mid-write before atomic-rename
            // hardening, or on-disk corruption from any other source) can
            // still contain a valid-enough header for `Index::view` to
            // succeed while reporting far fewer points than the sidecar
            // expects — most acutely, 0. Without this check the store would
            // silently come up "loaded" with an empty graph while
            // `hnsw_snapshot_ready` (driven by mere file existence) told
            // `/health` semantic search was ready, exactly reproducing the
            // reported bug ("hnsw.usearch truncated to 112 bytes ... health
            // kept reporting semantic: ready"). Treat any non-empty sidecar
            // paired with a 0-point view as corrupt and discard, matching the
            // `save()`-side #1711 guard's philosophy in the opposite
            // direction (refuse to *load* an empty-over-populated mismatch,
            // just as #1711 refuses to *save* one).
            let restored_size = index.size();
            if expected_chunks > 0 && restored_size == 0 {
                tracing::error!(
                    "usearch: snapshot {} viewed successfully but reports 0 vectors while its \
                     sidecar {} expects {} — treating as truncated/corrupt (issue #2922); \
                     discarding and falling back to a fresh (BM25-only until reindex) store",
                    hnsw_path.display(),
                    sidecar.display(),
                    expected_chunks,
                );
                return Ok(None);
            }

            // Torn-pairing guard (issue #3970 round-2 review, CRITICAL 1
            // defense-in-depth): a binary reporting MORE vectors than its
            // paired sidecar's key map describes is never legitimate under
            // normal operation. Every write path (`upsert`, `upsert_batch`)
            // inserts the `id_to_key` entry AT OR BEFORE the matching HNSW
            // `add`, and `remove` deletes both together — so the sidecar's
            // map can only ever be equal to, or (via the documented
            // dangling-entry case in `remove`'s doc, when a single `upsert`'s
            // `add` fails after the map insert) AHEAD of, the binary's true
            // vector count. It can never legitimately be BEHIND. A binary
            // that IS ahead of its sidecar is the exact signature of a torn
            // staging→live swap (`service::reindex::hnsw_swap`) whose two
            // renames landed newer-binary-paired-with-older-sidecar — which
            // would otherwise restore a stale, BEHIND-actual-usage
            // `next_key` that a subsequent `upsert` could allocate and
            // collide with an already-occupied key, silently overwriting an
            // unrelated vector. `hnsw_swap`'s rename ordering (sidecar
            // first) is the primary fix and makes this the DIRECTION a torn
            // swap can no longer produce; this guard is the safety net for
            // any other way a torn pairing could arise (e.g. manual disk
            // manipulation, a future caller that doesn't order renames the
            // same way).
            if restored_size > expected_chunks {
                tracing::error!(
                    "usearch: snapshot {} reports {} vectors but its sidecar {} only \
                     describes {} — a binary with MORE vectors than its own sidecar's key \
                     map is never legitimate; treating as a torn binary/sidecar pairing \
                     (issue #3970) and discarding rather than risk a stale `next_key` \
                     colliding with an already-occupied key on the next write. Falling back \
                     to a fresh (BM25-only until reindex) store.",
                    hnsw_path.display(),
                    restored_size,
                    sidecar.display(),
                    expected_chunks,
                );
                return Ok(None);
            }

            // #10301: a kill between the publish renames leaves the sidecar
            // ahead of the graph; drop the entries the graph lacks so the
            // catch-up pass owes them. Read-only on the view.
            match super::usearch_reconcile::drop_keys_missing_from_graph(
                &mut key_map.id_to_key,
                |key| index.contains(key),
                restored_size,
            ) {
                Ok(0) => {}
                Ok(dropped) => tracing::warn!(
                    snapshot = %hnsw_path.display(),
                    dropped,
                    kept = key_map.id_to_key.len(),
                    "usearch: sidecar names keys its graph lacks (#10301); dropped them so \
                     the next embed pass re-embeds those ids"
                ),
                Err(e) => {
                    tracing::error!(
                        "usearch: snapshot {} failed the sidecar reconcile ({e}) (#10301) — \
                         discarding and falling back to a fresh (BM25-only until reindex) store",
                        hnsw_path.display(),
                    );
                    return Ok(None);
                }
            }
        }
        // #10303: drop tombstoned ids; an untrustworthy tombstone file is an error.
        if let Some(mut tomb) = super::usearch_tombstones::read_tombstones(hnsw_path, &json)
            .inspect_err(|e| tracing::error!("usearch: {e} — refusing the snapshot (#10303)"))?
        {
            super::usearch_tombstones::drop_tombstoned(&mut key_map.id_to_key, &mut tomb);
            *store.tombstones.lock().await = tomb;
        }
        store.is_view.store(true, Ordering::Release);
        *store.hnsw_path.write().await = Some(hnsw_path.to_path_buf());

        // Rehydrate the mappings.
        {
            let mut id_map = store.id_to_key.write().await;
            let mut key_map_rev = store.key_to_id.write().await;
            for (id, key) in &key_map.id_to_key {
                id_map.insert(id.clone(), *key);
                key_map_rev.insert(*key, id.clone());
            }
        }
        store
            .next_key
            .store(key_map.next_key.max(1), Ordering::Relaxed);
        // #9450: a pre-#9450 sidecar reads churn 0 and heal epoch 0.
        // A marker whose graph stamp does not match `hnsw_path` reads as 0.
        let heal_epoch = super::usearch_compact::verified_heal_epoch(hnsw_path, &key_map);
        store.compact.restore_from(&key_map, heal_epoch);
        // QW#1 opt-out (#709): TRUSTY_HNSW_MMAP_SERVE=off promotes to heap now
        // (higher RSS, no cold-fault latency on EFS/NFS). Default = mmap, no-op.
        if MmapServeMode::from_env().promote_on_load() {
            store.promote_view_to_mutable().await?;
        }
        Ok(Some(store))
    }

    /// If the index is in view (mmap, read-only) mode, reload it from its source
    /// file in mutable mode so subsequent writes can mutate the graph.
    ///
    /// Why: `load_from` opens snapshots via `Index::view` so warm-boot RSS stays
    /// small. usearch's view is strictly read-only — `add`/`remove`/`reserve` on
    /// it errors or UBs. The first mutating call must promote by re-reading the
    /// source via `Index::load` (a heap-resident mutable copy); thereafter the
    /// store behaves like one built via `new` and never re-enters view mode.
    /// What: relaxed-load `is_view` (fast path); when set, take the HNSW write
    /// lock, `Index::load`, reserve to the restored size, clear `is_view`. The
    /// flag is double-checked under the write lock so racing writers promote at
    /// most once. When the recorded file can no longer be read, the promote
    /// falls back to rebuilding the graph from the mapping already held in
    /// memory (issue #6299 — see [`Self::rebuild_mutable_from_view`]); it
    /// returns `Err` only when that fallback also fails, or when no source
    /// path was ever recorded.
    /// Test: `tests::test_view_promotes_to_mutable_on_write`,
    /// `tests::test_promote_rebuilds_from_view_when_snapshot_vanished`.
    pub(super) async fn ensure_mutable(&self) -> Result<()> {
        // Fast path — fresh / already-promoted store. Acquire pairs with the
        // `Release` stores in `load_from` / `promote_view_to_mutable`.
        if !self.is_view.load(Ordering::Acquire) {
            return Ok(());
        }
        self.promote_view_to_mutable().await
    }

    /// Slow-path of [`Self::ensure_mutable`]. Pulled out so the hot read
    /// path stays branch-light.
    pub(super) async fn promote_view_to_mutable(&self) -> Result<()> {
        let path = {
            let guard = self.hnsw_path.read().await;
            guard.clone()
        };
        let path = path.ok_or_else(|| {
            anyhow!("usearch index is in view mode but has no source path to promote from")
        })?;
        let path_str = path
            .to_str()
            .ok_or_else(|| anyhow!("non-utf8 hnsw path: {}", path.display()))?
            .to_string();
        // #10303: read before the graph lock; unlinked once the graph is mutable.
        let tombstoned = self.tombstones_to_apply().await;

        let index = self.index.write().await;
        // Double-check under the write lock so racing writers promote once.
        if !self.is_view.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Err(e) = index.load(&path_str) {
            // #6299: the recorded snapshot is gone — a staged→live swap
            // renamed or deleted it, or something outside the daemon removed
            // it. Rebuild from the mapping we still hold rather than failing
            // this and every future write forever.
            self.rebuild_mutable_from_view(&index, &path, &e.to_string())?;
            self.apply_tombstones_to_graph(&index, &tombstoned).await?;
            self.is_view.store(false, Ordering::Release);
            self.promotions.fetch_add(1, Ordering::Relaxed); // #10195
                                                             // Nothing on disk matches the rebuilt graph until the next save.
            self.mark_dirty();
            return Ok(());
        }
        let applied = self.apply_tombstones_to_graph(&index, &tombstoned).await?;
        let size = index.size();
        if index.capacity() < size {
            super::search_slots::reserve(&index, size.max(INITIAL_CAPACITY))?;
        }
        self.is_view.store(false, Ordering::Release);
        self.promotions.fetch_add(1, Ordering::Relaxed); // #10195
                                                         // A fresh `Index::load` is byte-for-byte the on-disk snapshot, so
                                                         // there is nothing unpersisted yet (issue #2164 dirty tracking).
        self.dirty.store(false, Ordering::Release);
        if applied > 0 {
            self.mark_dirty(); // #10303: the unlinked tombstones are not on disk yet.
        }
        tracing::info!(
            "usearch: promoted view → mutable for {} ({} vectors)",
            path.display(),
            size
        );
        Ok(())
    }

    /// Ensure the underlying HNSW has room for at least one more vector.
    /// Grows geometrically (×2) to amortize the cost of reserve calls. Refuses
    /// to grow past `hnsw_max_elements()` so the daemon's RAM is bounded
    /// (issue #75).
    pub(super) fn ensure_capacity(index: &Index) -> Result<()> {
        let size = index.size();
        let cap = index.capacity();
        let max_elem = hnsw_max_elements();
        if size >= max_elem {
            return Err(anyhow!(
                "usearch index at TRUSTY_MAX_CHUNKS cap ({} elements) — refusing further upserts",
                max_elem
            ));
        }
        if size + 1 > cap {
            let mut new_cap = (cap.max(1)).saturating_mul(2);
            if new_cap > max_elem {
                new_cap = max_elem;
            }
            super::search_slots::reserve(index, new_cap)?;
        }
        Ok(())
    }
}
