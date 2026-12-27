//! Shared helper that builds a `CodeIndexer` by restoring a persisted HNSW
//! snapshot and chunk corpus from disk.
//!
//! Why (issue #85): both `POST /indexes` and `restore_indexes` need the same
//! logic — construct the indexer, wire the embedder, load HNSW + chunks, fall
//! back on any soft failure. Centralising prevents drift between call sites.
//! What: `build_indexer_from_entry` returns `Result<CodeIndexer, anyhow::Error>`.
//! Corrupt/missing snapshots fall back to an empty store (logged at WARN/INFO).
//! OOM allocating the HNSW store surfaces as `Err` so callers can skip the
//! index cleanly instead of panicking (closes #954).
//! Test: integration tests in `tests/integration_tests.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use trusty_common::migrations::{
    file_stamp::{read_version_from_file, write_version_to_file},
    MigrationRunner, SchemaVersion,
};

use crate::core::{
    corpus::{open_serialized, CorpusOpenFailure, CorpusStore},
    embed::Embedder,
    indexer::{
        lap_ms,
        migrations::{legacy_snapshot_source, retire_snapshot, JsonCorpusToRedbMigration},
        CodeIndexer,
    },
    store::{UsearchStore, VectorStore},
};

use crate::service::persistence::{self, PersistedIndex};
use crate::service::storage_layout::StorageLayout;

/// Open a `CorpusStore`, serialized per-path and panic-safe, retrying once on
/// `DatabaseAlreadyOpen` (issues #840, #3659).
///
/// Why: on a fast daemon restart the OS may not have released redb's file lock
/// (#840). Separately (#3659), warm-boot, lazy-load, and the `POST /indexes`
/// create/relocate handlers can all reach this same corpus path concurrently
/// before the index is registered — nothing else in the codebase can see an
/// in-flight, not-yet-registered restore to prevent it. Routing every open
/// through `open_serialized` (issue #3659) makes at most one such call
/// actually touch the file at a time — everyone else awaits the same
/// outcome — and converts a redb-internal panic (a torn concurrent read
/// tripping `page_manager`'s internal assertions, distinct from the
/// classified `DatabaseError` variants #702/#703 already handle) into a
/// typed `Err` instead of letting it unwind into the caller.
/// What: calls `CorpusStore::open` via `open_serialized`; on
/// `DatabaseError::DatabaseAlreadyOpen` (matched via typed downcast) retries
/// with doubling backoff from 50 ms for up to [`LOCK_RETRY_BUDGET`], still under
/// the same per-path serialization. All other errors (including a converted
/// panic) surface immediately.
/// #8600: a single 50 ms retry lost the corpus to a full cold start whenever
/// the previous process's lock outlived it — which a restart landing mid
/// deferred-embed pass reliably did.
/// Test: `corpus_recovery::tests::database_already_open_variant_is_stable`
/// (pinning) + `core::corpus::open_guard::tests` (the #3659 concurrency +
/// panic-safety regression coverage) + warm-boot tests in this module.
async fn open_corpus_with_retry(path: &Path) -> Result<CorpusStore> {
    open_corpus_with_retry_within(path, LOCK_RETRY_BUDGET).await
}

/// How long warm-boot keeps retrying a `DatabaseAlreadyOpen` corpus (#8600).
const LOCK_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// [`open_corpus_with_retry`] with the retry budget as a parameter, so a test
/// can bound it (#8600). The in-process re-open uses
/// [`reopen_existing_corpus_within`] instead.
/// Test: `a_lock_released_after_the_first_retry_still_opens_the_corpus`.
pub(crate) async fn open_corpus_with_retry_within(
    path: &Path,
    budget: std::time::Duration,
) -> Result<CorpusStore> {
    open_corpus_retrying(path, budget, OpenCaller::WarmBoot).await
}

/// Re-open an EXISTING corpus file, never creating one (#8085, #8958).
///
/// Why: `CorpusStore::open` runs `create_dir_all` and creates `index.redb`, so a
/// re-open racing a `DELETE ?delete_data=true` could resurrect the data dir it
/// just removed. The sweep also retries every quarantined index each 30 s, so
/// its retry lines log at DEBUG instead of warm-boot's WARN.
/// What: [`open_corpus_with_retry_within`], but each attempt first checks that
/// `path` is a file, inside the serialized open, and fails without touching the
/// disk when it is not.
/// Test: `a_reopen_never_creates_a_missing_corpus`.
pub(crate) async fn reopen_existing_corpus_within(
    path: &Path,
    budget: std::time::Duration,
) -> Result<CorpusStore> {
    open_corpus_retrying(path, budget, OpenCaller::Reopen).await
}

/// Who is retrying an open: warm boot creates and warns, a re-open does neither.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenCaller {
    WarmBoot,
    Reopen,
}

async fn open_corpus_retrying(
    path: &Path,
    budget: std::time::Duration,
    caller: OpenCaller,
) -> Result<CorpusStore> {
    let owned = path.to_path_buf();
    let started = std::time::Instant::now();
    let mut delay = std::time::Duration::from_millis(50);
    loop {
        let attempt = {
            let p = owned.clone();
            open_serialized(&owned, move || {
                // #8085: the existence check sits inside the serialized open so
                // no create can follow a check made before a delete landed.
                if caller == OpenCaller::Reopen && !p.is_file() {
                    anyhow::bail!("corpus file {} does not exist", p.display());
                }
                CorpusStore::open(&p)
            })
            .await
        };
        let e = match attempt {
            Ok(store) => return Ok(store),
            Err(e) => e,
        };
        // Typed downcast — redb error-message rewording cannot disable retry.
        let is_already_open = e
            .downcast_ref::<redb::DatabaseError>()
            .map(|db_err| matches!(db_err, redb::DatabaseError::DatabaseAlreadyOpen))
            .unwrap_or(false);
        if !is_already_open || started.elapsed() + delay > budget {
            return Err(e);
        }
        if caller == OpenCaller::Reopen {
            // #8085: the sweep retries every quarantined index each 30 s.
            tracing::debug!(
                "corpus re-open: redb corpus at {} is locked (DatabaseAlreadyOpen) — \
                 retrying in {} ms (#8085)",
                path.display(),
                delay.as_millis()
            );
        } else {
            tracing::warn!(
                "warm-boot: redb corpus at {} is locked (DatabaseAlreadyOpen) — \
                 retrying in {} ms (refs #840, #8600)",
                path.display(),
                delay.as_millis()
            );
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(std::time::Duration::from_secs(2));
    }
}

/// Build a `CodeIndexer` for `index_id`, restoring HNSW + chunks from disk.
///
/// Why: see module docs. Returns `Err` only on OOM allocating the fresh store.
/// What: tries `UsearchStore::load_from`; falls back to fresh on missing/corrupt
/// snapshot (logged at WARN); attaches embedder + store; rehydrates corpus.
/// Test: see module docs.
pub async fn build_indexer_with_persisted_state(
    index_id: &str,
    root_path: PathBuf,
    embedder: &Arc<dyn Embedder>,
) -> Result<CodeIndexer> {
    // Build a minimal PersistedIndex so we can use the entry-aware path helpers.
    // `colocated` defaults to false (legacy global storage) for backward
    // compatibility — callers that have a full `PersistedIndex` should call
    // `build_indexer_from_entry` instead.
    let entry = PersistedIndex {
        id: index_id.to_string(),
        root_path: root_path.clone(),
        ..Default::default()
    };
    build_indexer_from_entry(&entry, embedder).await
}

/// What a load may start in the background (#14528).
///
/// Why: a session start opens its index. The repairs a load starts — the vector
/// graph compaction, the embedder-mismatch rebuild, the embed backfill — are
/// index work the session did not ask for.
/// What: `Full` starts them, as every load did before. `OpenOnly` starts none;
/// `lazy_restore` records them on `SearchAppState::opened_idle` and the first
/// real use starts them (`service::server::project_open::settle_opened`).
/// Test: `opening_an_index_with_a_vector_gap_queues_no_embedding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadMode {
    /// Load, then start every repair the index is due.
    Full,
    /// Load only.
    OpenOnly,
}

/// Build a `CodeIndexer` from a `PersistedIndex`, routing storage to colocated
/// or legacy global paths based on `entry.colocated`.
///
/// Why: preserves the `colocated` flag — colocated indexes open storage from
/// `<root_path>/.trusty-search/`; legacy from the global data dir. Returns
/// `Err` only on OOM; corrupt/missing snapshots fall back to an empty store.
/// What: resolves paths via `hnsw_path_for_entry` / `corpus_redb_path_for_entry`,
/// builds the store (with fallback), attaches the embedder, rehydrates corpus.
/// Test: `colocated_create_path_wires_corpus_store_for_schema_version` and
/// `colocated_create_handler_path_survives_simulated_reload` cover the
/// colocated path; `legacy_non_colocated_path_does_not_panic` covers the
/// legacy path; `build_indexer_from_entry_flags_corpus_open_failed_when_storage_path_unresolvable`
/// and `build_indexer_from_entry_does_not_flag_legitimately_empty_index_as_failed`
/// cover the #2847 silent-empty-store regression.
pub async fn build_indexer_from_entry(
    entry: &PersistedIndex,
    embedder: &Arc<dyn Embedder>,
) -> Result<CodeIndexer> {
    build_indexer_from_entry_as(entry, embedder, LoadMode::Full).await
}

/// [`build_indexer_from_entry`] with an explicit [`LoadMode`] (#14528).
///
/// What: `OpenOnly` skips the snapshot compaction and the automatic-rebuild
/// queue. A blocking embedder mismatch still blocks the vector lane.
/// Test: `opening_an_index_with_a_vector_gap_queues_no_embedding`.
pub(crate) async fn build_indexer_from_entry_as(
    entry: &PersistedIndex,
    embedder: &Arc<dyn Embedder>,
    mode: LoadMode,
) -> Result<CodeIndexer> {
    let index_id = &entry.id;
    let root_path = entry.root_path.clone();
    let dim = embedder.dimension();
    let mut lap = std::time::Instant::now();
    let (store, hnsw_load_failed): (Arc<dyn VectorStore>, bool) =
        build_store_for_entry(entry, dim).await?;
    let hnsw_open_ms = lap_ms(&mut lap);
    // #8438: the layout is decided here, once, from the registry entry.
    let mut indexer = CodeIndexer::new(index_id, root_path)
        .with_components(Arc::clone(embedder), store)
        .with_storage_layout(StorageLayout::for_entry(entry));
    // Issue #2922: propagate whether a persisted snapshot existed but failed
    // to load, so warm-boot / lazy-load can fold it into `hnsw_snapshot_ready`
    // instead of trusting bare file existence.
    indexer.hnsw_load_failed = hnsw_load_failed;
    // #7434: every handle built from an entry resolves `@root<n>/…` chunk paths
    // against the entry's own root table.
    indexer.set_additional_roots(entry.additional_roots.clone());
    // Issue #313 / #2984 (Phase 0): propagate `skip_kg` onto the indexer
    // itself — not just the `IndexHandle` built later by the caller — so
    // `restore_corpus_for_entry` below (via `load_chunks_from_redb` /
    // `load_chunks_from_disk`) can skip the symbol-graph load/rebuild
    // entirely instead of paying the heap cost the flag was meant to avoid.
    indexer.skip_kg = entry.skip_kg;
    // #3048: same propagation for the vector lane — `index_file` (watcher /
    // reconcile / index-file endpoint) reads it to skip embedding entirely.
    indexer.skip_vector = entry.skip_vector;

    // Issue #28/#840/#1158: wire the durable redb corpus store.  Failure is
    // non-fatal but logged at ERROR (#840) because a missing corpus means the
    // next reindex cold-starts (Skipped 0).  `open_corpus_with_retry` retries
    // DatabaseAlreadyOpen for up to `LOCK_RETRY_BUDGET` (#8600); a transient
    // failure past that is re-attempted in process (#8085, `corpus_reopen`).
    // Issue #1158: set `corpus_open_failed` so the warm-boot stage-classifier
    // can emit `StageStatus::Failed` instead of the misleading `InProgress`.
    match persistence::corpus_redb_path_for_entry(entry) {
        Ok(redb_path) => {
            let open_result = open_corpus_with_retry(&redb_path).await;
            match open_result {
                Ok(corpus) => indexer.set_corpus_store(Arc::new(corpus)),
                Err(e) => {
                    // #4333: classify WHY the open failed before logging, so
                    // neither the log line nor the status surface tells an
                    // operator "corrupted format, run --force" for what was a
                    // transient warm-boot open timeout against an intact corpus.
                    let kind = CorpusOpenFailure::classify(&e);
                    // #12819: a refusal behind a still-running open repeats on
                    // every attempt; log it once per index per minute.
                    let repeat_refusal = e
                        .downcast_ref::<crate::core::corpus::open_guard::CorpusOpenWedged>()
                        .is_some()
                        && !crate::core::corpus::refusal_log::first_in_window(index_id);
                    if repeat_refusal {
                        tracing::debug!(
                            index_id = %index_id,
                            "warm-boot: corpus open for '{index_id}' still refused ({e})"
                        );
                    } else {
                        tracing::error!(
                            index_id = %index_id,
                            failure_kind = kind.label(),
                            transient = kind.is_transient(),
                            "warm-boot: FAILED to open redb corpus for '{index_id}' at {} ({e}). \
                             Classified as '{}' — {}. (refs #840, #1158, #4333)",
                            redb_path.display(),
                            kind.label(),
                            kind.stage_reason(),
                        );
                    }
                    // Issue #1158: mark the failure so the stage-classifier
                    // emits Failed instead of the misleading InProgress.
                    indexer.corpus_open_failed = true;
                    indexer.corpus_open_failure = Some(kind);
                    // #10738: the index restores with no corpus.
                    crate::service::index_identity::bump_generation_logged(
                        &indexer.index_id,
                        "corpus_open_failed",
                    );
                }
            }
        }
        Err(e) => {
            // Issue #2847: an unresolvable storage path (e.g. a colocated
            // shadow dir that cannot be created — missing/broken symlink,
            // permission denied) is indistinguishable in effect from a
            // failed open: no corpus store gets wired, `restore_corpus_for_entry`
            // below will report 0 chunks, and — before this fix — nothing
            // told the caller. Treat it the same as the open-failure branch
            // above so the stage-classifier fails ALL stages instead of
            // reporting `corpus_open_failed=false` while the index silently
            // serves 0 chunks (the exact production outage in #2847).
            tracing::error!(
                "warm-boot: cannot resolve redb corpus path for '{index_id}': {e}. The \
                 durable corpus store location could not be determined — the index will \
                 restore with 0 chunks even though a real corpus may exist on disk. \
                 Marking corpus_open_failed so /health reports this as degraded instead \
                 of silently 'ok'. (refs #2847, #1158)"
            );
            indexer.corpus_open_failed = true;
            // #4333: an unresolvable storage path is a real failure but says
            // NOTHING about the on-disk format — classify it as unclassified
            // rather than letting it inherit the corruption wording.
            indexer.corpus_open_failure = Some(CorpusOpenFailure::Unclassified);
            // #10738: the index restores with no corpus.
            crate::service::index_identity::bump_generation_logged(
                &indexer.index_id,
                "corpus_path_unresolved",
            );
        }
    }

    let corpus_open_ms = lap_ms(&mut lap);

    // #9450: a pre-#9450 or churn-due snapshot is compacted once, in the
    // background. Not for a quarantined index, which writes nothing (#4226).
    if !indexer.corpus_open_failed {
        // #14528: an open-only load leaves both repairs to the first real use.
        if mode == LoadMode::Full {
            indexer.spawn_heal_on_load();
        }
        // #10664 D3b: a model or dimension mismatch blocks the vector lane and
        // queues the automatic rebuild; anything else WARNs or stays silent.
        if indexer.report_embedder_identity_at_load().await && mode == LoadMode::Full {
            crate::service::auto_rebuild::enqueue(&crate::core::registry::IndexId::new(
                &indexer.index_id,
            ));
        }
    }
    lap_ms(&mut lap); // the identity check above is not the corpus load
    restore_corpus_for_entry(&mut indexer, entry).await;
    // #14256: `corpus_load_ms` is split in the "corpus load stages" line.
    tracing::info!(
        index_id = %index_id,
        hnsw_open_ms,
        corpus_open_ms,
        corpus_load_ms = lap_ms(&mut lap),
        "index load stages"
    );
    Ok(indexer)
}

/// Restore the chunk corpus for `indexer`, preferring the redb store and
/// falling back to the legacy `chunks.json` snapshot via the shared
/// `trusty-common::migrations` runner (issues #28, #179).
///
/// Why: redb is the new source of truth, but daemons upgraded in place have a
/// populated `chunks.json` and an empty `index.redb`. The migration kernel
/// owns the ordering — we always try redb first (the fast path) and only run
/// the legacy-JSON step when redb is empty *and* the on-disk schema stamp
/// hasn't already recorded that the migration ran. The stamp is written
/// after every successful migration step so subsequent boots skip the JSON
/// probe entirely.
/// What: loads redb, then hands the outcome to [`migrate_after_redb_load`].
/// Test: covered by the corpus roundtrip + migration integration tests; the
/// runner itself is unit-tested in `trusty-common::migrations`.
async fn restore_corpus_for_entry(indexer: &mut CodeIndexer, entry: &PersistedIndex) {
    let loaded = indexer.load_chunks_from_redb().await;
    migrate_after_redb_load(indexer, entry, loaded);
}

/// Decide what migrates, given how the redb load went.
///
/// Why (#8134): only an empty corpus may be seeded from a legacy snapshot. A
/// failed load says nothing about what the durable store holds, and importing
/// over it overwrote the rows that share the snapshot's ids.
/// What: a populated load stamps the schema and retires any own-layout
/// snapshot beside it to `chunks.json.migrated`, since redb supersedes it; a
/// failed rename records a `json_to_redb` fault and changes nothing else. `Ok(0)` runs the [`MigrationRunner`] with
/// [`JsonCorpusToRedbMigration`], which seeds redb from the snapshot and
/// writes the stamp after each successful step. `Err` runs no migration and
/// writes nothing; when a snapshot is present it records a `json_to_redb`
/// fault naming the snapshot and the load error, so status reads `degraded`.
/// Test: `a_failed_redb_load_never_imports_and_records_a_fault`,
/// `a_stale_snapshot_beside_a_populated_corpus_is_retired`,
/// `a_failed_retire_beside_a_populated_corpus_is_a_fault_and_changes_nothing`.
fn migrate_after_redb_load(
    indexer: &mut CodeIndexer,
    entry: &PersistedIndex,
    loaded: Result<usize>,
) {
    let index_id = &entry.id;
    match loaded {
        Ok(n) if n > 0 => {
            tracing::info!("warm-boot: restored {n} chunks for index '{index_id}' from redb");
            stamp_if_unversioned_for_entry(entry);
            // #8134: redb is authoritative here, so an own-layout snapshot
            // left beside it is superseded. Retire it now; otherwise an index
            // emptied later re-imports it through the v1-stamp recovery.
            let retired = legacy_snapshot_source(indexer).map(|s| retire_snapshot(&s));
            if let Some(Err(e)) = retired {
                indexer.record_migration_failure(
                    crate::core::indexer::MIGRATION_STAGE_JSON_TO_REDB,
                    format!("{e:#}"),
                );
            }
        }
        // Migration runner path (issue #179).
        Ok(_) => run_migrations_for_entry(indexer, entry),
        Err(e) => {
            tracing::warn!(
                "warm-boot: redb corpus load failed for '{index_id}' ({e}) — \
                 no migration runs over a corpus that could not be read (#8134)"
            );
            if let Some(snapshot) = legacy_snapshot_source(indexer) {
                indexer.record_migration_failure(
                    crate::core::indexer::MIGRATION_STAGE_JSON_TO_REDB,
                    format!(
                        "the redb corpus could not be read ({e:#}) — refusing to import \
                         legacy snapshot {} over it (#8134). Reindex to rebuild the \
                         corpus, or remove or rename the snapshot to clear this fault.",
                        snapshot.display()
                    ),
                );
            }
        }
    }
}

/// Dispatch the trusty-search migration runner for one index.
///
/// Why: lifted into its own function so the redb-empty branch in
/// [`migrate_after_redb_load`] and any future "force re-migrate" admin command
/// can share one entry point. Keeps the runner's stamp file path resolution
/// and error logging in one place. Uses `schema_version_path_for_entry` so the
/// stamp lands in the right location for both colocated and legacy indexes.
/// What: reads the current stamp via `read_version_from_file`, instantiates
/// the runner with [`JsonCorpusToRedbMigration`], and runs it against the
/// indexer, then [`reimport_over_stamped_empty_corpus`] (#8134). Failures are
/// logged and recorded as a migration fault, never propagated — a missing
/// `chunks.json` is the genuine first-boot case and yields an empty corpus.
/// Test: `tests/migration_zero_row_8134.rs`.
fn run_migrations_for_entry(indexer: &mut CodeIndexer, entry: &PersistedIndex) {
    let index_id = &entry.id;
    let stamp_path = match persistence::schema_version_path_for_entry(entry) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("cannot resolve schema version path for '{index_id}': {e}");
            return;
        }
    };
    let current = match read_version_from_file(&stamp_path) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                "warm-boot: failed to read schema stamp at {} ({e}) — \
                 treating as UNVERSIONED",
                stamp_path.display()
            );
            SchemaVersion::UNVERSIONED
        }
    };
    let runner = MigrationRunner::new(vec![Box::new(JsonCorpusToRedbMigration)]);
    let outcome = runner
        .run(indexer, current, |v| write_version_to_file(&stamp_path, v))
        .and_then(|_| reimport_over_stamped_empty_corpus(indexer, current));
    match outcome {
        // #7979: a failed JSON → redb migration leaves the index serving 0
        // chunks; the WARN alone left `status` and `search_health` silent.
        Err(e) => {
            tracing::warn!(
                "warm-boot: migration runner failed for '{index_id}' ({e}) — \
                 starting with whatever state was restored"
            );
            indexer.record_migration_failure(
                crate::core::indexer::MIGRATION_STAGE_JSON_TO_REDB,
                format!("{e:#}"),
            );
        }
        Ok(_) => {
            indexer.clear_migration_failure(crate::core::indexer::MIGRATION_STAGE_JSON_TO_REDB)
        }
    }
}

/// Re-run the JSON import for an index whose stamp already passed it but
/// whose corpus came up empty (#8134).
///
/// Why: the runner skips a step once the stamp has passed it. An install that
/// stamped v1 before the colocated-snapshot fix — a populated
/// `<root>/.trusty-search/chunks.json` beside an empty `index.redb` — was
/// therefore never read again, and with no HNSW vectors to trip the semantic
/// stage it reported `ready` over 0 chunks forever.
/// What: a no-op unless the stamp was already at or past
/// `TRUSTY_SEARCH_SCHEMA_TARGET` when the runner started. Reached only after a
/// redb load returned `Ok(0)`; then runs [`JsonCorpusToRedbMigration`] once
/// more against the index's OWN snapshot (resolved per registry layout,
/// #8438). That step refuses unless the DURABLE store holds no rows — a load
/// of 0 does not prove that, since undecodable rows are skipped — and retires
/// a snapshot it seeded from, so an index emptied later stays empty. No
/// snapshot is `Ok`. Any failure is `Err`, which the caller records as a
/// `json_to_redb` fault, so status reads `degraded`. The stamp is never
/// touched, so this needs no new schema version.
/// Test: `a_v1_stamp_over_an_empty_corpus_reimports_its_own_snapshot`,
/// `a_v1_stamp_over_an_unreadable_snapshot_is_a_migration_fault`,
/// `a_v1_stamp_never_imports_over_rows_the_load_could_not_decode`,
/// `a_seeded_snapshot_is_retired_so_an_emptied_corpus_stays_empty`.
fn reimport_over_stamped_empty_corpus(indexer: &CodeIndexer, current: SchemaVersion) -> Result<()> {
    use crate::core::indexer::migrations::TRUSTY_SEARCH_SCHEMA_TARGET;
    use trusty_common::migrations::Migration;

    if current < TRUSTY_SEARCH_SCHEMA_TARGET {
        return Ok(());
    }
    JsonCorpusToRedbMigration.apply(indexer)
}

/// Stamp the schema as fully migrated if the on-disk stamp is currently
/// UNVERSIONED.
///
/// Why: the redb-populated branch in [`restore_corpus_for_entry`] short-circuits
/// without invoking the runner. We still want the stamp to advance so a
/// future migration with a higher `from_version` runs cleanly, and so a
/// stray legacy `chunks.json` is never reprocessed. Writing only when the
/// stamp is missing/UNVERSIONED preserves any version that a previous
/// runner write recorded.
/// What: best-effort — read the stamp, and if it is UNVERSIONED, write the
/// current `TRUSTY_SEARCH_SCHEMA_TARGET`. A failure is logged at WARN.
/// Test: covered indirectly via the corpus roundtrip integration tests.
fn stamp_if_unversioned_for_entry(entry: &PersistedIndex) {
    use crate::core::indexer::migrations::TRUSTY_SEARCH_SCHEMA_TARGET;

    let index_id = &entry.id;
    let stamp_path = match persistence::schema_version_path_for_entry(entry) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("cannot resolve schema version path for '{index_id}': {e}");
            return;
        }
    };
    let current = read_version_from_file(&stamp_path).unwrap_or(SchemaVersion::UNVERSIONED);
    if current >= TRUSTY_SEARCH_SCHEMA_TARGET {
        return;
    }
    if let Err(e) = write_version_to_file(&stamp_path, TRUSTY_SEARCH_SCHEMA_TARGET) {
        tracing::warn!(
            "warm-boot: failed to bump schema stamp for '{index_id}' at {} ({e})",
            stamp_path.display()
        );
    }
}

/// Try to load the HNSW snapshot for `entry`. On soft failure (missing, corrupt,
/// dim mismatch) falls back to a fresh empty store. Returns `Err` only on OOM.
///
/// Why: uses `hnsw_path_for_entry` so colocated indexes read from the project's
/// `.trusty-search/hnsw.usearch`; propagates OOM as `Err` (closes #954).
/// What: resolves path, checks for snapshot, loads (or falls back), returns
/// `(store, load_failed)`. `load_failed` is `true` when a snapshot file
/// existed but could not be restored (issue #2922), OR when the storage path
/// itself could not be resolved at all (issue #2847 — e.g. a colocated
/// shadow dir that cannot be created) — never for the ordinary "no snapshot
/// yet" first-boot case, where the path resolves cleanly and simply has
/// nothing at it. This lets callers distinguish "never indexed" (legitimately
/// empty) from "corrupt/truncated on-disk state" or "storage location
/// unresolvable" (both real failures) when deriving `hnsw_snapshot_ready`
/// for `/health`.
/// Test: warm-boot integration tests (legacy) + colocated integration tests;
/// `tests::build_store_for_entry_flags_load_failure_on_corrupt_snapshot`.
async fn build_store_for_entry(
    entry: &PersistedIndex,
    dim: usize,
) -> Result<(Arc<dyn VectorStore>, bool)> {
    let index_id = &entry.id;
    let path = match persistence::hnsw_path_for_entry(entry) {
        Ok(p) => p,
        Err(e) => {
            // Issue #2847: a path-resolution failure (e.g. a colocated
            // shadow dir that cannot be created) is NOT the ordinary
            // "never indexed" first-boot case — we can't even determine
            // whether a snapshot exists. Flag it as `load_failed=true` (not
            // `false`) so `hnsw_snapshot_ready` — and therefore the
            // warm-boot stage classifier / `/health` — never reports
            // semantic search as ready off the back of an unresolvable
            // store, mirroring the corrupt-snapshot handling below.
            tracing::warn!(
                "warm-boot: cannot resolve hnsw path for '{index_id}': {e} — starting fresh \
                 (semantic search will report not-ready for '{index_id}' until reindexed; \
                 treated as a load failure, not first-boot, since the storage location \
                 itself could not be determined, refs #2847, #2922)"
            );
            return Ok((fresh_store(dim)?, true));
        }
    };

    if persistence::has_persisted_hnsw(&path) {
        match UsearchStore::load_from(&path).await {
            Ok(Some(store)) => {
                if store.dim() == dim {
                    tracing::info!(
                        "warm-boot: restored HNSW snapshot for '{}' from {}",
                        index_id,
                        path.display()
                    );
                    return Ok((Arc::new(store), false));
                }
                tracing::warn!(
                    "warm-boot: hnsw snapshot for '{}' has dim {} but embedder is {} — starting fresh",
                    index_id,
                    store.dim(),
                    dim
                );
            }
            Ok(None) => {
                // Sidecar missing/corrupt, or the #2922 zero-vector-vs-populated
                // guard tripped — fall back to fresh.
                tracing::warn!(
                    "warm-boot: hnsw snapshot at {} could not be loaded — starting fresh \
                     (semantic search will report not-ready for '{}' until reindexed, issue #2922)",
                    path.display(),
                    index_id,
                );
            }
            Err(e) => {
                tracing::warn!(
                    "warm-boot: error loading hnsw snapshot at {}: {e} — starting fresh \
                     (semantic search will report not-ready for '{}' until reindexed, issue #2922)",
                    path.display(),
                    index_id,
                );
            }
        }
        // A snapshot file existed but we fell through to the fresh-store
        // fallback above — issue #2922: the caller must NOT treat this index
        // as having a ready semantic snapshot.
        return Ok((fresh_store(dim)?, true));
    }
    Ok((fresh_store(dim)?, false))
}

/// Allocate a fresh empty `UsearchStore`. Returns `Err` on OOM instead of
/// panicking so callers can skip the index with a diagnostic log (#954).
///
/// Why: the HNSW allocator can fail on memory-constrained hosts at warm-boot;
/// propagating the error lets the daemon keep serving remaining indexes rather
/// than aborting. Systemd `Restart=on-failure` handles persistent OOM.
/// What: calls `UsearchStore::new(dim)`; logs ERROR and returns `Err` on failure.
/// Test: normal allocation exercised by all persistence_loader tests; OOM path
/// is not reproducible in unit tests (requires near-full RAM).
fn fresh_store(dim: usize) -> Result<Arc<dyn VectorStore>> {
    UsearchStore::new(dim)
        .map(|s| Arc::new(s) as Arc<dyn VectorStore>)
        .map_err(|e| {
            tracing::error!(
                "failed to allocate UsearchStore (dim={dim}): {e} — \
                 index will be skipped (OOM, #954)"
            );
            anyhow::anyhow!("usearch alloc failure (OOM, dim={dim}): {e}")
        })
}

// Why (issue #1195 / SLOC cap): `mod.rs` was drifting past the 500-SLOC
// production cap once the #2984 Phase-0 follow-up regression tests were
// added. The test module carries no production logic, so it is split into
// its own file — mirroring the `core::indexer::tests` directory-module
// convention already used elsewhere in this crate.
#[cfg(test)]
mod tests;
// Issue #3659: a second test file (rather than growing `tests.rs`, already
// near the 500-SLOC cap) covering the concurrent-warm-boot-open regression —
// see the module doc on `open_corpus_with_retry` above.
#[cfg(test)]
mod tests_3659;
// #8600: the bounded warm-boot lock retry.
#[cfg(test)]
mod tests_8600;
// #10738: a corpus created empty changes the index identity.
#[cfg(test)]
mod identity_10738_tests;
