//! Schema-versioned index migration framework for trusty-search.
//!
//! Why: per-index state lives in redb. When chunking semantics change between
//! releases (e.g. v0.11.1 emits one `ChunkType::Constant` per `pub const`
//! instead of one whole-file `ChunkType::Code`), existing indexes silently
//! serve suboptimal search results until a manual `reindex --force`. This
//! module provides a forward-only, idempotent migration runner that fires
//! automatically on daemon startup so users never have to know about it.
//!
//! What: the `Migration` trait defines a single `apply` call; `MigrationRegistry`
//! holds all known migrations in order; `run_migrations` walks the chain from
//! the index's current `schema_version` to `CURRENT_SCHEMA_VERSION` and applies
//! each migration in sequence, writing the new version to redb only after a
//! successful `apply` (crash-safe retry on next startup). Migrations are spawned
//! per-index as background tasks so the daemon serves queries immediately.
//!
//! Test: `migration::tests` covers chain computation, no-op detection,
//! sequential application, crash-safe retry, and M001 idempotency and correctness.

pub mod m001;
pub mod m002;
pub mod m003;
pub mod m004;
pub mod m005;
// #12402: drop chunk rows an earlier chunking left beside the current ones.
pub mod m006;
// #7923: shared, loss-free absolute → relative rewrite for M002 and M004.
mod relativize;
// #8659: a migration waiting on its index permit is logged and reported.
pub(crate) mod wait;
#[cfg(test)]
mod wait_8659_tests;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use thiserror::Error;

use crate::core::registry::IndexHandle;

pub use m001::M001PerPubConstRust;
pub use m002::M002AbsoluteToRelativePaths;
pub use m003::M003HnswKeyRelativization;
pub use m004::M004RepairAbsoluteFilePaths;
pub use m005::M005ChunkIdEndLine;
pub use m006::M006DropSupersededChunks;

// ── Schema version ────────────────────────────────────────────────────────────

/// The schema version that newly-created indexes start at.
///
/// Why: freshly-indexed data already satisfies all current migrations, so new
/// indexes skip the migration runner by starting at the highest known version.
/// Increment this constant every time a new migration is added.
/// What: a monotonic `u32`. Migrations with `target_version > CURRENT_SCHEMA_VERSION`
/// are unreachable; such a registry would be a programming error.
/// Test: `test_current_schema_version_matches_registry` asserts that
/// `CURRENT_SCHEMA_VERSION == registry.current_version()`.
/// Issue #402: bump to 2 for M002 (absolute → relative file paths in redb).
/// Issue #402 phase 2: bump to 3 for M003 (absolute → relative HNSW key IDs).
/// Issue #674: bump to 4 for M004 (repair any remaining absolute file paths).
/// Issue #6581: bump to 5 for M005 (clear + re-chunk so named chunk ids carry
/// the end line). This value is also the per-index marker
/// `run_migrations` reads to narrow that index's accepted chunk-id shapes —
/// see [`crate::core::indexer::CodeIndexer::chunk_id_shapes`].
/// Issue #12402: bump to 6 for M006 (drop chunk rows the current chunker no
/// longer produces).
pub const CURRENT_SCHEMA_VERSION: u32 = 6;

// ── redb table for _meta ──────────────────────────────────────────────────────

/// redb table storing per-index metadata, keyed by a string key.
///
/// Why: we need a single place to persist the `schema_version` without adding
/// a new column to the existing `chunks` or `entities` tables (which carry
/// domain payloads only). A separate `_meta` table keeps the schema concern
/// orthogonal and makes it easy to add future per-index metadata (e.g. last
/// reindex timestamp, provenance flags).
/// What: `&str → &[u8]` where the value is a little-endian `u32` for the
/// `schema_version` key. All other keys are reserved for future use.
/// Test: `test_schema_version_roundtrip` reads and writes through
/// `IndexHandle::read_schema_version` and `write_schema_version`.
pub(crate) const META_TABLE: redb::TableDefinition<&str, &[u8]> =
    redb::TableDefinition::new("_meta");

/// redb `_meta` key for the schema version.
pub(crate) const META_KEY_SCHEMA_VERSION: &str = "schema_version";

/// redb `_meta` key for the canonical root path the corpus's chunk `file`
/// fields are stored relative to (#602).
///
/// Why: chunk `file` fields are root-relative. If an index is re-registered
/// under a different root and then incrementally reindexed, the content-hash
/// fast path skips unchanged files so their stored paths are never rewritten —
/// they stay relative to the *old* root and resolve wrong. Persisting the root
/// the corpus was last relativized against lets the reindex orchestrator detect
/// a move and force a full rewrite (see
/// `service::reindex::validate::needs_path_relativization`).
/// What: a UTF-8 path string stored under this `_meta` key, written at the end
/// of every successful reindex.
pub(crate) const META_KEY_INDEXED_ROOT: &str = "indexed_root";

/// redb `_meta` key for the in-progress reindex checkpoint record (#3979).
///
/// Why: a crash mid-reindex used to discard every committed batch, because the
/// staging corpus (`index.redb.tmp`) that held them was unconditionally deleted
/// and recreated by `CorpusStore::open_fresh` at the start of the next run. This
/// key stamps the staging corpus with the identity of the run that is building
/// it, so the next run can decide — from durable evidence, not inference —
/// whether adopting that partial corpus is equivalent to starting over.
/// What: a UTF-8 JSON blob (`service::reindex::checkpoint::ReindexCheckpoint`)
/// written into the STAGING corpus right after it is opened, and cleared just
/// before the staging corpus is promoted. It is deliberately absent from
/// `CorpusStore::copy_all_from`'s copied-key allow-list so a checkpoint can
/// never leak from a live corpus into a fresh staging corpus.
/// Test: `service::reindex::checkpoint::tests` and `resume_tests`.
pub(crate) const META_KEY_REINDEX_CHECKPOINT: &str = "reindex_checkpoint";

/// The outstanding-M005-pass marker (#6581).
///
/// Why: M005 clears the corpus and rebuilds it from source, so the corpus
/// cannot answer "did that pass finish" — the clear destroys the pre-#6581 ids
/// whose presence would otherwise be the evidence. Without a marker, a crash
/// between the clear and the final flush left an empty or partial corpus that
/// the guard read as "already migrated", and `run_migrations` then stamped
/// `schema_version = 5` over the loss. This key is the durable evidence
/// instead: present means a pass started and did not finish.
/// What: a UTF-8 JSON blob (`core::migration::m005::plan::M005Plan`) written
/// BEFORE the corpus clear and removed only after the whole pass succeeds. It
/// survives the clear because `clear_corpus_for_rechunk` empties the chunk,
/// entity and KG tables, never `_meta`.
/// Test: `core::migration::m005::tests::m005_resumes_after_a_crash_before_the_first_batch`.
pub(crate) const META_KEY_M005_PLAN: &str = "m005_plan";

/// The outstanding-M006-pass marker (#12402).
///
/// Why: M006 deletes superseded rows in batches; a pass that stopped part way
/// must be finished from the ids it planned, not re-planned from a corpus it
/// already changed, or the vectors of rows it deleted stay in the snapshot.
/// What: a UTF-8 JSON blob (`core::migration::m006::plan::M006Plan`) written
/// before the first delete and removed only after the whole pass succeeds.
/// Not in `CorpusStore::copy_all_from`'s copied-key list.
/// Test: `core::migration::m006::tests::m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop`.
pub(crate) const META_KEY_M006_PLAN: &str = "m006_plan";

/// The chunks whose embedding the vector store refused, keyed by content (#8884).
///
/// Why: a refused (NaN or all-zero, #764) embedding leaves its chunk without a
/// vector on every pass. Restore compares chunks against vectors, so without a
/// durable record of the refusals every restart demoted `semantic` and queued a
/// backfill that refused the same chunks again.
/// What: a UTF-8 JSON blob (`core::indexer::ingest::refusals::RefusalRecord`)
/// mapping chunk id to the SHA-256 of the content that was refused. Absent on
/// every corpus written before #8884's follow-up, which reads as "nothing
/// refused". Not in `CorpusStore::copy_all_from`'s copied-key list: a promoted
/// staging corpus starts without it, which costs one backfill, never a
/// hidden gap.
/// Test: `a_restore_after_a_refused_embedding_does_not_demote_the_stage`.
pub(crate) const META_KEY_VECTOR_REFUSALS: &str = "vector_refusals";

/// When a reindex last committed this corpus, as unix seconds (#9169).
///
/// Why: `search.project.resolve` ranks a repo's indexes by "most recently
/// indexed", and the `index.redb` mtime cannot say that — redb rewrites the
/// file whenever it is opened. `PersistedIndex::last_indexed_unix` is not used
/// for this: reconcile reads it (#4391).
/// What: an 8-byte little-endian `u64`, written only by
/// `service::reindex::finish_teardown::stamp_reindex_commit` after a reindex
/// commits. Loading or opening a corpus never writes it. It is in
/// `CorpusStore::copy_all_from`'s copied-key list, so a staging corpus
/// carries the live corpus's stamp until its own commit replaces it.
/// Test: `core::corpus::reindex_stamp::tests::the_stamp_round_trips_and_a_staging_copy_carries_it`.
pub(crate) const META_KEY_REINDEXED_UNIX: &str = "reindexed_unix";

// ── Error type ────────────────────────────────────────────────────────────────

/// Structured errors from the migration subsystem.
///
/// Why: the runner calls user-supplied `apply` impls and lower-level redb I/O;
/// wrapping both in a single `thiserror` enum lets callers distinguish a
/// deterministic bug (programming error) from a transient I/O failure.
/// What: two variants — `Apply` (migration logic failed) and `Io` (redb
/// read/write failed). Both carry the originating `anyhow::Error`.
/// Test: `run_migrations` tests assert `Ok(())` on the happy path; error paths
/// are validated by mock-migration tests.
#[derive(Debug, Error)]
pub enum MigrationError {
    /// A migration's `apply` method returned an error.
    #[error("migration {from}→{to} ({description}) failed: {source}")]
    Apply {
        from: u32,
        to: u32,
        description: &'static str,
        #[source]
        source: anyhow::Error,
    },
    /// Reading or writing the `schema_version` in redb failed.
    #[error("schema-version I/O for index '{index_id}': {source}")]
    Io {
        index_id: String,
        #[source]
        source: anyhow::Error,
    },
}

// ── Migration trait ───────────────────────────────────────────────────────────

/// A single forward-only, idempotent schema migration.
///
/// Why: each migration encapsulates the exact work needed to bring an index
/// from one schema version to the next. Idempotency is required because the
/// runner writes `schema_version` *after* a successful `apply` — a crash
/// between the two leaves the version at the old value, so the migration is
/// retried on the next startup. An idempotent `apply` produces the same result
/// whether it runs once or twice.
/// What: a trait with four methods — `source_version`, `target_version` (the chain
/// computation), `description` (human-readable log label), and `apply` (the
/// actual work). Implementations live in `m001`, `m002`, … submodules.
/// Test: each migration submodule contains its own `#[cfg(test)] mod tests`.
#[async_trait]
pub trait Migration: Send + Sync {
    /// Why: used by `MigrationRegistry::chain_from` to select only the
    /// migrations whose `source_version` is ≥ the index's current version.
    /// What: the schema version this migration starts from. `chain_from(n)`
    /// includes this migration iff `source_version() >= n`.
    fn source_version(&self) -> u32;

    /// Why: written to the index's `schema_version` by `run_migrations` after
    /// a successful `apply` so the version advances monotonically.
    /// What: the schema version this migration produces. Must be
    /// `source_version() + 1` by convention (though the runner only requires
    /// `target_version() > source_version()`).
    fn target_version(&self) -> u32;

    /// Why: included in tracing spans and log lines so operators know which
    /// migration is running without looking at the source.
    /// What: a static string describing the migration's purpose (ticket ref,
    /// one-line summary).
    fn description(&self) -> &'static str;

    /// Apply the migration to `index`.
    ///
    /// Why: the real work lives here. The runner calls this under the
    /// assumption that `index.read_schema_version() == self.source_version()`,
    /// but the method itself must re-verify any preconditions (idempotency
    /// requirement: running it a second time on an already-migrated index must
    /// be a no-op).
    /// What: performs all work needed to advance the index from `source_version`
    /// to `target_version`. May perform I/O, re-chunk files, re-embed, etc.
    /// Returns `Ok(())` on success or `Err(anyhow::Error)` on any failure.
    /// Test: each migration's test module asserts that calling `apply` twice
    /// produces the same result as calling it once.
    async fn apply(&self, index: &IndexHandle) -> Result<(), anyhow::Error>;
}

// ── Registry ──────────────────────────────────────────────────────────────────

/// Ordered list of all known migrations.
///
/// Why: the runner needs a single place to look up the full ordered chain of
/// migrations from any starting version. Constructing the registry at daemon
/// startup (and sharing it as an `Arc`) avoids re-allocating the list on every
/// per-index startup path.
/// What: holds a `Vec<Arc<dyn Migration>>` sorted by `source_version`. `new()`
/// registers every known migration in order; `chain_from(v)` returns the
/// sub-slice that applies from version `v` onward.
/// Test: `test_migration_registry_chain_computation`.
pub struct MigrationRegistry {
    migrations: Vec<Arc<dyn Migration>>,
}

impl MigrationRegistry {
    /// Build the canonical registry containing every known migration in order.
    ///
    /// Why: a single construction site ensures new migrations are registered
    /// exactly once and in the correct order. Adding a new migration means
    /// appending one `Arc::new(M00N…)` entry here.
    /// What: allocates `Arc`s for each concrete migration and stores them in a
    /// `Vec` sorted by `source_version` (ascending). The sort is defensive —
    /// implementations should already be in order, but relying on `sort_by` is
    /// cheaper than debugging a subtle ordering bug in production.
    /// Test: `test_migration_registry_chain_computation` constructs a registry
    /// with multi-step migrations and asserts correct chain extraction.
    pub fn new() -> Self {
        let mut migrations: Vec<Arc<dyn Migration>> = vec![
            Arc::new(M001PerPubConstRust),
            // Issue #402: rewrite absolute chunk file paths to root-relative (redb).
            Arc::new(M002AbsoluteToRelativePaths),
            // Issue #402 phase 2: rewrite absolute HNSW key IDs to root-relative.
            // Also repairs indexes stuck at schema_version=2 whose hnsw.keys.json
            // was left with absolute IDs by a prior binary that ran M002 but not M003.
            Arc::new(M003HnswKeyRelativization),
            // Issue #674: second idempotent pass to repair any remaining absolute
            // `file` fields that were written by a fresh reindex on AL2023 where
            // fs::canonicalize produced a path that did not match the walker root
            // (symlink / EFS mount mismatch), causing strip_prefix to fall back to
            // storing the absolute path.  Newly-indexed corpora start at
            // CURRENT_SCHEMA_VERSION=4 so they skip this migration; only corpora
            // that were indexed by a binary at v3 or earlier will run M004.
            Arc::new(M004RepairAbsoluteFilePaths),
            // Issue #6581: a named chunk id omitted its end line, so two
            // declarations sharing a name and a start line shared a primary
            // key and all but the first were dropped. Clears the corpus and
            // re-chunks it; reuses the stored vectors rather than re-embedding.
            Arc::new(M005ChunkIdEndLine),
            // Issue #12402: a file re-chunked into windows, or edited so its
            // lines shifted, kept its old rows beside the new ones until
            // #12315. Re-chunks the affected files and deletes only the
            // stored ids the current chunker no longer produces.
            Arc::new(M006DropSupersededChunks),
        ];
        // Defensive sort: ensures chain_from returns migrations in ascending
        // version order even if a future contributor adds them out of order.
        migrations.sort_by_key(|m| m.source_version());
        Self { migrations }
    }

    /// The highest `target_version` in the registry, equivalent to
    /// `CURRENT_SCHEMA_VERSION` when the registry is fully populated.
    ///
    /// Why: `run_migrations` compares this against the index's stored version
    /// to decide whether any work is needed.
    /// What: returns 0 when the registry is empty (no migrations registered
    /// yet); otherwise the maximum `target_version` across all migrations.
    /// Test: `test_migration_registry_chain_computation`.
    pub fn current_version(&self) -> u32 {
        self.migrations
            .iter()
            .map(|m| m.target_version())
            .max()
            .unwrap_or(0)
    }

    /// Return all migrations whose `source_version >= current` in ascending
    /// `source_version` order, forming the chain to apply.
    ///
    /// Why: the runner needs only the migrations that haven't been applied yet.
    /// Migrations with `source_version < current` are already reflected in the
    /// index's state, so they must not run again.
    /// What: filters `self.migrations` by `source_version >= current` and
    /// clones the `Arc`s into a new `Vec`. The `Vec` is in ascending order
    /// because `new()` sorts the underlying list.
    /// Test: `test_migration_registry_chain_computation` — `chain_from(0)` ==
    /// all migrations; `chain_from(2)` skips 0→1 and 1→2.
    pub fn chain_from(&self, current: u32) -> Vec<Arc<dyn Migration>> {
        self.migrations
            .iter()
            .filter(|m| m.source_version() >= current)
            .cloned()
            .collect()
    }
}

impl Default for MigrationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ── Runner ────────────────────────────────────────────────────────────────────

/// Run all outstanding migrations on `index`, starting from its stored
/// `schema_version`.
///
/// Why: called on daemon startup (once per registered index, in a background
/// task) so users never have to manually trigger migrations. The daemon serves
/// queries at the old schema quality until the migration completes — graceful
/// degradation, never a hard block.
/// What: reads the current version from redb, computes the migration chain via
/// `registry.chain_from(current)`, and applies each migration in sequence.
/// The schema version in redb is updated **after** each successful `apply` so
/// that a crash mid-migration retries from the last committed step on the next
/// startup (crash-safe forward progress).
/// Test: `test_run_migrations_no_op_when_current`,
///       `test_run_migrations_applies_in_sequence`,
///       `test_run_migrations_idempotent_after_crash`.
/// Spawn one detached schema-migration task per registered index (#143).
///
/// Why: it lives here, and has a name, because of #3049 round 4. A migration is
/// a durable writer — `M001PerPubConstRust::apply` loops `commit_parsed_batch`
/// over 64-file batches — and it runs at every boot, detached. As an anonymous
/// `tokio::spawn` inside `commands::start::daemon::handle_start` it took no
/// teardown guard and sat outside the hand-derived writer table for three review
/// rounds, so a `DELETE /indexes/:id?delete_data=true` landing on a
/// still-unmigrated index found the lock uncontended, reported `quiesced: true`,
/// and `remove_dir_all`'d the directory mid-commit. Naming it also puts it in
/// the library, where the race is testable.
///
/// What: no-op when `TRUSTY_DISABLE_MIGRATIONS=1`. Otherwise, per registered
/// index, spawns a task that takes the SHARED side of that index's teardown lock
/// FIRST and holds it for the whole migration, so a concurrent delete waits or
/// refuses. A failure is logged and leaves the index at its current schema
/// version; the daemon keeps serving. A success is followed by
/// `service::vector_gap::reconcile_semantic_vector_gap` (#8726).
///
/// Test: `service::server::tests_3049::a_delete_cannot_destroy_an_index_mid_migration`,
/// `m005_vector_gap_is_not_ready_and_is_backfilled`.
pub fn spawn_index_migrations(state: &crate::service::SearchAppState) {
    if std::env::var("TRUSTY_DISABLE_MIGRATIONS").as_deref() == Ok("1") {
        return;
    }
    let registry = std::sync::Arc::new(MigrationRegistry::new());
    for index_id in state.registry.list() {
        let Some(handle) = state.registry.get(&index_id) else {
            continue;
        };
        spawn_one_index_migration(handle, std::sync::Arc::clone(&registry));
    }
}

/// Spawn the detached migration task for one index (#143, #8085).
///
/// Why: a corpus re-opened in process (#8085) missed the boot-time run, whose
/// schema-version write failed for lack of a corpus.
/// What: the per-index body of [`spawn_index_migrations`]; honours
/// `TRUSTY_DISABLE_MIGRATIONS=1`.
/// Test: `a_reopen_reruns_a_schema_chain_that_failed_for_lack_of_a_corpus`.
pub(crate) fn spawn_one_index_migration(
    handle: std::sync::Arc<IndexHandle>,
    reg: std::sync::Arc<MigrationRegistry>,
) -> Option<tokio::task::JoinHandle<()>> {
    if std::env::var("TRUSTY_DISABLE_MIGRATIONS").as_deref() == Ok("1") {
        return None;
    }
    // #13752: captured before the spawn, so a delete that finishes first is seen.
    let deleted = crate::service::reindex::index_cancel_flag(&handle.id);
    Some(tokio::spawn(async move {
        match run_migrations_exclusive(&handle, &reg, &deleted).await {
            // #8726: a migration can leave chunks with no vector — M005
            // hands a stored vector only to text it already held — while
            // warm boot has already published `semantic: ready`.
            Ok(true) => {
                crate::service::vector_gap::reconcile_semantic_vector_gap(&handle).await;
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                index_id = %handle.id,
                "schema migration failed (index kept at current schema): {e:#}"
            ),
        }
    }))
}

/// Run `index`'s migration chain with every other writer of its corpus excluded
/// (#6581).
///
/// Why: M005 empties the corpus and rebuilds it over many batches, and an
/// incremental reindex racing that window destroys data with no error. The
/// reindex's `copy_all_from` snapshots the LIVE corpus to carry hash-skipped,
/// unchanged files across its staged-corpus swap (#839); a snapshot taken while
/// M005 holds the corpus cleared copies nothing, the reindex then commits only
/// the files it saw as changed, and `commit_staged_corpus_swap` renames that
/// staging file over the live one — every unchanged file's chunks gone, in the
/// shape #839 exists to prevent. M001-M004 were in-place rewrites and never
/// opened this window.
/// What: takes the SAME per-index mutual-exclusion permit
/// `service::reindex::runner` holds for a reindex's whole run
/// (`index_semaphore`), so the two can never overlap; whichever starts first
/// runs to completion and the other waits. The teardown lock's shared side is
/// still held underneath it for #3049. Lock ORDER is permit-then-teardown,
/// matching `reindex::runner` and `reindex::defer_embed_queue` — the reverse
/// order would deadlock against a pending DELETE, which is the teardown lock's
/// only writer.
/// #13752: `deleted` is the index's cancel flag, captured when the caller
/// started. It is read under both locks: a delete can finish during the permit
/// wait, and then `Ok(false)` is returned with nothing run or written.
/// `Ok(true)` means the chain ran.
/// Test: `m005_waits_for_the_index_permit_before_clearing_the_corpus`,
/// `a_waiting_migration_is_logged_and_reported_with_its_holder`,
/// `a_chain_reached_after_a_delete_writes_no_file_back`.
pub(crate) async fn run_migrations_exclusive(
    index: &IndexHandle,
    registry: &MigrationRegistry,
    deleted: &std::sync::atomic::AtomicBool,
) -> Result<bool, MigrationError> {
    // #6581: the reindex holds this for its snapshot AND its swap, so taking it
    // here is what makes the two mutually exclusive.
    // #8659: a held permit is logged and reported, not waited on silently.
    let _index_permit = wait::acquire_index_permit(
        index,
        registry,
        crate::service::reindex::index_semaphore(&index.id),
    )
    .await;
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index.id).await;
    if deleted.load(std::sync::atomic::Ordering::Acquire) {
        tracing::warn!(index_id = %index.id, "schema chain not run: the index is being deleted");
        return Ok(false);
    }
    run_migrations(index, registry).await.map(|()| true)
}

/// [`run_migrations_exclusive`] with the flag captured at this call.
#[cfg(test)]
pub(crate) async fn run_migrations_locked(
    index: &IndexHandle,
    registry: &MigrationRegistry,
) -> Result<(), MigrationError> {
    let deleted = crate::service::reindex::index_cancel_flag(&index.id);
    run_migrations_exclusive(index, registry, &deleted)
        .await
        .map(|_| ())
}

/// Run the chain and record its outcome where `status` can report it (#7979).
///
/// Why: a failed chain used to leave one `warn!` line and nothing else — the
/// index kept serving at its old (often empty) schema while
/// `GET /indexes/:id/status` and `search_health` reported no fault at all.
/// Recording here rather than at the `spawn_index_migrations` call site covers
/// `run_migrations_exclusive` and every test caller by the same code.
/// What: delegates to [`run_migration_chain`], then records the failure on the
/// index's [`crate::core::indexer::MigrationFault`] record, or clears any
/// earlier one on success. The read lock is taken after the chain returns, so
/// it cannot deadlock against the write locks the migrations themselves take.
/// Test: `failed_schema_chain_is_reported_as_migration_error_in_status`,
/// `a_succeeding_chain_clears_an_earlier_recorded_fault`.
pub async fn run_migrations(
    index: &IndexHandle,
    registry: &MigrationRegistry,
) -> Result<(), MigrationError> {
    let outcome = run_migration_chain(index, registry).await;
    let indexer = index.indexer.read().await;
    let stage = crate::core::indexer::MIGRATION_STAGE_SCHEMA_CHAIN;
    match &outcome {
        // Clears ONLY this stage. The boot order is `restore_indexes` (which
        // can record a `json_to_redb` fault) then `spawn_index_migrations`, and
        // a chain with nothing to do returns `Ok` here — an unkeyed clear would
        // erase a JSON fault this run says nothing about.
        Ok(()) => indexer.clear_migration_failure(stage),
        Err(e) => indexer.record_migration_failure(stage, format!("{e:#}")),
    }
    outcome
}

async fn run_migration_chain(
    index: &IndexHandle,
    registry: &MigrationRegistry,
) -> Result<(), MigrationError> {
    let index_id = index.id.to_string();

    let mut current = index
        .read_schema_version()
        .await
        .map_err(|e| MigrationError::Io {
            index_id: index_id.clone(),
            source: e,
        })?;
    let target = registry.current_version();

    if current >= target {
        tracing::debug!(
            index_id = %index_id,
            current,
            target,
            "no migrations needed"
        );
        narrow_chunk_id_shapes(index, current).await;
        return Ok(());
    }

    tracing::info!(
        index_id = %index_id,
        current,
        target,
        "running schema migrations"
    );

    for migration in registry.chain_from(current) {
        tracing::info!(
            index_id = %index_id,
            from = migration.source_version(),
            to = migration.target_version(),
            description = migration.description(),
            "applying migration"
        );

        migration
            .apply(index)
            .await
            .map_err(|source| MigrationError::Apply {
                from: migration.source_version(),
                to: migration.target_version(),
                description: migration.description(),
                source,
            })?;

        // Write the new version AFTER a successful apply. A crash before this
        // write leaves `schema_version` at the old value, causing a retry on
        // next startup. The idempotency requirement on `apply` makes this safe.
        index
            .write_schema_version(migration.target_version())
            .await
            .map_err(|e| MigrationError::Io {
                index_id: index_id.clone(),
                source: e,
            })?;

        current = migration.target_version();

        tracing::info!(
            index_id = %index_id,
            now_at = current,
            "migration complete"
        );
    }

    narrow_chunk_id_shapes(index, current).await;
    Ok(())
}

/// Tell the index to stop accepting the pre-#6581 named chunk-id shape once its
/// own M005 marker is set (#6581).
///
/// Why: the owner ruling of 2026-09-05 makes legacy acceptance per-index — an
/// index that has not run M005 still holds ids of that shape and must match
/// them, one that has holds none. The migration runner is the single place that
/// reads every index's stored `schema_version` at boot, so it is where the
/// marker becomes a live policy rather than a number in redb.
/// What: a no-op below `M005_TARGET_VERSION`; above it, flips this index's
/// policy to [`crate::core::chunk_id::ChunkIdShapes::NewOnly`]. Called on both
/// the no-op early return and the end of a completed chain, so an index that was
/// already at 5 narrows on the boot after the one that migrated it.
/// Test: `core::migration::m005::tests::the_suffix_policy_narrows_per_index`.
async fn narrow_chunk_id_shapes(index: &IndexHandle, current: u32) {
    if current >= M005_TARGET_VERSION {
        index.indexer.read().await.set_chunk_ids_migrated();
    }
}

/// The schema version that means "M005 has run on this index" (#6581).
///
/// Why: `narrow_chunk_id_shapes` and M005's own tests both need the marker, and
/// spelling `5` at two sites is how the two drift apart.
/// What: equals `M005ChunkIdEndLine::target_version()`.
/// Test: `core::migration::m005::tests::m005_advances_exactly_one_version`.
pub const M005_TARGET_VERSION: u32 = 5;

/// Stamp a brand-new index's corpus at [`CURRENT_SCHEMA_VERSION`] (#8777).
///
/// Why: an unstamped corpus reads back as version 0, so a freshly created
/// index ran the whole M001-M005 chain on its first restart, including M005's
/// corpus clear and re-chunk, although every chunk it holds was written in the
/// current shape.
/// What: writes the stamp only when the corpus is wired, holds no chunk, has no
/// stamp yet, and the load recorded no migration fault. A corpus restored with
/// rows, or seeded from a legacy snapshot, keeps its own version and migrates.
/// Returns whether it stamped.
/// Test: `a_created_index_is_stamped_at_the_current_schema`,
/// `a_restored_unstamped_corpus_is_not_stamped`.
pub(crate) async fn stamp_new_index_schema(
    indexer: &crate::core::indexer::CodeIndexer,
) -> anyhow::Result<bool> {
    if !indexer.migration_faults().is_empty() {
        return Ok(false);
    }
    let Some(corpus) = indexer.corpus_store() else {
        return Ok(false);
    };
    tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        if corpus.chunk_count()? != 0 || corpus.read_schema_version_sync()? != 0 {
            return Ok(false);
        }
        corpus.write_schema_version_sync(CURRENT_SCHEMA_VERSION)?;
        Ok(true)
    })
    .await
    .map_err(|e| anyhow::anyhow!("schema stamp task panicked: {e}"))?
}

// ── Read/write schema_version on IndexHandle ──────────────────────────────────

impl IndexHandle {
    /// Read the `schema_version` from the index's redb corpus.
    ///
    /// Why: the version is the single input to the migration chain computation.
    /// Returning `0` for indexes without a corpus (BM25-only, test indexes)
    /// means they are treated as legacy and the migration runner is a no-op
    /// because their `corpus` is `None` (no redb to query).
    /// What: acquires a read lock on the indexer, clones the corpus `Arc`, then
    /// reads `_meta["schema_version"]` from redb. Returns `0` when the corpus
    /// is absent, the key is absent, or the value cannot be decoded.
    /// Test: `test_schema_version_roundtrip` writes then reads through this
    /// pair of accessors.
    pub async fn read_schema_version(&self) -> anyhow::Result<u32> {
        let corpus = {
            let indexer = self.indexer.read().await;
            indexer.corpus_store()
        };
        let Some(corpus) = corpus else {
            // No durable corpus — treat as version 0 (legacy / BM25-only).
            return Ok(0);
        };
        tokio::task::spawn_blocking(move || corpus.read_schema_version_sync())
            .await
            .map_err(|e| anyhow::anyhow!("schema_version read task panicked: {e}"))?
    }

    /// Persist the `schema_version` to the index's redb corpus.
    ///
    /// Why: the runner calls this after each successful `apply` so the version
    /// advances durably. Crash between `apply` and here → retry next startup.
    /// What: opens a write transaction on the corpus redb, creates `_meta` if
    /// absent, and upserts `schema_version` as a 4-byte little-endian value.
    /// Returns `Err` when the corpus is absent (caller should guard against this).
    /// Test: `test_schema_version_roundtrip`.
    pub async fn write_schema_version(&self, version: u32) -> anyhow::Result<()> {
        let corpus = {
            let indexer = self.indexer.read().await;
            indexer.corpus_store()
        };
        let Some(corpus) = corpus else {
            return Err(anyhow::anyhow!(
                "cannot write schema_version: no durable corpus on this index"
            ));
        };
        tokio::task::spawn_blocking(move || corpus.write_schema_version_sync(version))
            .await
            .map_err(|e| anyhow::anyhow!("schema_version write task panicked: {e}"))?
    }

    /// Read the canonical root the corpus's chunk paths were last relativized
    /// against (#602).
    ///
    /// Why: the reindex orchestrator compares this against the current root to
    /// decide whether a move occurred between runs and a full path-rewrite is
    /// required. `None` for a no-corpus or never-stamped index → treated as a
    /// first-ever reindex (no forced rewrite).
    /// What: read-locks the indexer, clones the corpus `Arc`, and reads
    /// `_meta["indexed_root"]` on a blocking worker. Returns `None` when no
    /// durable corpus is present.
    /// Test: `service::reindex::validate::needs_path_relativization` covers the
    /// decision; the redb round-trip is covered by
    /// `corpus::tests::test_meta_indexed_root_roundtrip`.
    pub async fn read_indexed_root(&self) -> anyhow::Result<Option<std::path::PathBuf>> {
        let corpus = {
            let indexer = self.indexer.read().await;
            indexer.corpus_store()
        };
        let Some(corpus) = corpus else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || corpus.read_indexed_root_sync())
            .await
            .map_err(|e| anyhow::anyhow!("indexed_root read task panicked: {e}"))?
    }

    /// Persist the canonical root the corpus's chunk paths are now relativized
    /// against (#602).
    ///
    /// Why: written at the end of every successful reindex so the next run can
    /// detect a move. A no-corpus index has nowhere to store it, so this is a
    /// silent no-op there (BM25-only / test indexes never need it).
    /// What: read-locks the indexer, clones the corpus `Arc`, and writes
    /// `_meta["indexed_root"]` on a blocking worker. `Ok(())` (no-op) when no
    /// durable corpus is present.
    /// Test: `corpus::tests::test_meta_indexed_root_roundtrip`.
    pub async fn write_indexed_root(&self, root: &std::path::Path) -> anyhow::Result<()> {
        let corpus = {
            let indexer = self.indexer.read().await;
            indexer.corpus_store()
        };
        let Some(corpus) = corpus else {
            return Ok(());
        };
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || corpus.write_indexed_root_sync(&root))
            .await
            .map_err(|e| anyhow::anyhow!("indexed_root write task panicked: {e}"))?
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// #7979: a failed migration is reported by `GET /indexes/:id/status`.
#[cfg(test)]
mod status_fault_7979_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    // ── Mock migration helpers ────────────────────────────────────────────────

    struct MockMigration {
        from: u32,
        to: u32,
        desc: &'static str,
        call_count: Arc<AtomicU32>,
    }

    impl MockMigration {
        fn new(from: u32, to: u32, desc: &'static str) -> (Self, Arc<AtomicU32>) {
            let counter = Arc::new(AtomicU32::new(0));
            let m = Self {
                from,
                to,
                desc,
                call_count: Arc::clone(&counter),
            };
            (m, counter)
        }
    }

    #[async_trait]
    impl Migration for MockMigration {
        fn source_version(&self) -> u32 {
            self.from
        }
        fn target_version(&self) -> u32 {
            self.to
        }
        fn description(&self) -> &'static str {
            self.desc
        }
        async fn apply(&self, _index: &IndexHandle) -> Result<(), anyhow::Error> {
            self.call_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Build a `MigrationRegistry` from a list of `(from, to)` pairs,
    /// bypassing the production `new()` constructor so tests can compose
    /// arbitrary chains.
    fn registry_from(pairs: Vec<(u32, u32)>) -> MigrationRegistry {
        let mut migrations: Vec<Arc<dyn Migration>> = pairs
            .into_iter()
            .enumerate()
            .map(|(i, (from, to))| {
                let (m, _) = MockMigration::new(from, to, "mock");
                let _ = i;
                Arc::new(m) as Arc<dyn Migration>
            })
            .collect();
        migrations.sort_by_key(|m| m.source_version());
        MigrationRegistry { migrations }
    }

    // ── chain_from tests ──────────────────────────────────────────────────────

    /// Why: validates the core chain-selection logic that the runner depends on
    /// to skip already-applied migrations.
    /// Test: `chain_from(0)` returns all three migrations;
    ///       `chain_from(1)` returns only 1→2 and 2→3;
    ///       `chain_from(3)` returns empty.
    #[test]
    // #11445: reaches the index-identity file; see IDENTITY_REACHING.
    #[serial_test::parallel]
    fn test_migration_registry_chain_computation() {
        // Three migrations: 0→1, 1→2, 2→3.
        let reg = registry_from(vec![(0, 1), (1, 2), (2, 3)]);

        // current_version is the max target_version.
        assert_eq!(reg.current_version(), 3);

        // chain_from(0) → all three.
        let chain = reg.chain_from(0);
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[0].source_version(), 0);
        assert_eq!(chain[1].source_version(), 1);
        assert_eq!(chain[2].source_version(), 2);

        // chain_from(1) → only 1→2 and 2→3.
        let chain = reg.chain_from(1);
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].source_version(), 1);
        assert_eq!(chain[1].source_version(), 2);

        // chain_from(3) → empty (already at target).
        let chain = reg.chain_from(3);
        assert!(chain.is_empty());
    }

    /// Why: ensures an empty registry is handled gracefully.
    #[test]
    #[serial_test::parallel]
    fn test_registry_empty() {
        let reg = MigrationRegistry {
            migrations: Vec::new(),
        };
        assert_eq!(reg.current_version(), 0);
        assert!(reg.chain_from(0).is_empty());
    }

    /// Why: verifies `current_version` matches the global constant when the
    /// production registry is used.
    #[test]
    #[serial_test::parallel]
    fn test_production_registry_current_version_matches_constant() {
        let reg = MigrationRegistry::new();
        assert_eq!(reg.current_version(), CURRENT_SCHEMA_VERSION);
    }

    // ── run_migrations no-op test ─────────────────────────────────────────────

    /// Why: when the index is already at `CURRENT_SCHEMA_VERSION`, no
    /// migrations should run and the function must return `Ok(())`.
    ///
    /// This test uses a BM25-only (no-corpus) index because that is the only
    /// `IndexHandle` we can construct cheaply in unit tests without a real redb
    /// database. For a no-corpus index `read_schema_version` returns 0 and the
    /// runner skips all work when `CURRENT_SCHEMA_VERSION == 0`. We use an
    /// empty registry to simulate "no migrations needed".
    #[tokio::test]
    #[serial_test::parallel]
    async fn test_run_migrations_no_op_on_empty_registry() {
        let empty_reg = MigrationRegistry {
            migrations: Vec::new(),
        };
        let handle = make_test_handle();

        // Empty registry → no migrations, should succeed instantly.
        let result = run_migrations(&handle, &empty_reg).await;
        assert!(result.is_ok(), "empty registry must not error: {result:?}");
    }

    /// Why: a no-corpus index always reads schema_version = 0. When the
    /// production registry has migrations (current_version > 0), `run_migrations`
    /// would try to apply them but fail at `write_schema_version` because there
    /// is no corpus. Verify the no-corpus path returns `Err(MigrationError::Io)`.
    #[tokio::test]
    #[serial_test::parallel]
    async fn test_run_migrations_no_corpus_returns_io_err_when_migrations_pending() {
        let reg = registry_from(vec![(0, 1)]);
        let handle = make_test_handle(); // no corpus

        let result = run_migrations(&handle, &reg).await;
        // apply() returns Ok (mock), but write_schema_version fails (no corpus).
        assert!(
            matches!(result, Err(MigrationError::Io { .. })),
            "no-corpus write must surface as Io error, got: {result:?}"
        );
    }

    // ── Schema version roundtrip (unit; requires real redb) ──────────────────

    /// Why: validates the `read_schema_version` / `write_schema_version`
    /// pair that the runner relies on for crash-safe version advancement.
    #[tokio::test]
    #[serial_test::parallel]
    async fn test_schema_version_roundtrip_no_corpus() {
        let handle = make_test_handle();
        // No corpus → always reads 0.
        let v = handle.read_schema_version().await.unwrap();
        assert_eq!(v, 0, "no-corpus handle must report version 0");

        // write_schema_version must fail gracefully (no corpus to write to).
        let result = handle.write_schema_version(1).await;
        assert!(
            result.is_err(),
            "write on no-corpus handle must fail: {result:?}"
        );
    }

    // ── Test helpers ──────────────────────────────────────────────────────────

    /// Build a minimal `IndexHandle` backed by a BM25-only (no-corpus) indexer.
    ///
    /// Why: unit tests need a handle without spinning up a full daemon, embedding
    /// model, or redb database. The handle is ephemeral and in-memory only; any
    /// call that requires a corpus will fail predictably.
    /// What: creates a `CodeIndexer::new` (no embedder, no store, no corpus),
    /// wraps it in a bare `IndexHandle`.
    fn make_test_handle() -> IndexHandle {
        use crate::core::indexer::CodeIndexer;
        use crate::core::registry::{IndexHandle, IndexId};
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let indexer = CodeIndexer::new("migration-test", "/tmp/migration-test");
        IndexHandle::bare(
            IndexId::new("migration-test"),
            Arc::new(RwLock::new(indexer)),
            std::path::PathBuf::from("/tmp/migration-test"),
        )
    }
}
