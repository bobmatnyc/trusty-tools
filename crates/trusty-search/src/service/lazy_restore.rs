//! On-demand (lazy) index restore for the search and other per-index handlers
//! (issue #993).
//!
//! Why: `restore_one_index` lives in `commands/start_restore.rs`, which is
//! only accessible from the binary's module tree. HTTP handlers (in the
//! service layer) need the same restore logic when a query hits a cold index.
//! This module provides `restore_index_on_demand`, which is a service-layer
//! mirror of `restore_one_index` without the colocated-relocation scan
//! (`try_locate_moved_root`). Cold indexes are expected to have a valid
//! `root_path` when they were parked at startup; if the path is gone they
//! fall back gracefully.
//!
//! Test: `get_or_load_index_*` — unit tests in `lazy_loader::tests` drive
//! `get_or_load_index` with a mock restore_fn; integration coverage comes from
//! the warm-boot integration tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::core::migration::m005::M005Cancelled;
use crate::core::migration::m006::M006Cancelled;
use crate::core::migration::{run_migrations_exclusive, MigrationError, MigrationRegistry};
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::warm_boot::{
    canonicalize_best_effort, derive_warm_boot_stages, WarmBootInputs,
};
use crate::service::SearchAppState;

/// Sees a delete of one index from the moment a restore of it starts (#13752).
///
/// Why: a restoring index is in no registry, so a delete cannot stop the
/// restore by removing its handle. Asking the stores afterwards cannot tell a
/// deleted index from one that was deleted and created again.
/// What: holds the index's #3049 cancel flag. A delete raises it before it
/// waits for the teardown lock and lowers it when it gives up; a finished
/// delete leaves it raised here, and a re-created index gets a fresh one.
/// Test: `an_index_deleted_while_its_lazy_chain_runs_stays_deleted`,
/// `an_index_deleted_while_its_parked_boot_chain_runs_stays_deleted`,
/// `an_index_deleted_during_a_timed_out_boot_restore_is_not_parked`.
pub struct DeleteWatch {
    id: IndexId,
    deleted: Arc<AtomicBool>,
}

impl DeleteWatch {
    /// Watch `id`. Call this first, before the restore reads anything.
    pub fn start(id: &IndexId) -> Self {
        Self {
            id: id.clone(),
            deleted: crate::service::reindex::index_cancel_flag(id),
        }
    }

    /// Hold deletes of the index off, or `None` when one took it already.
    ///
    /// What: takes the teardown lock's shared side, then reads the flag. While
    /// the guard is held no delete with a completed wait can be running, so
    /// what the caller registers under it is there for the next delete to
    /// find. Do not take the teardown lock again while holding it.
    pub async fn hold_unless_deleted(&self) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        let guard = crate::service::reindex::acquire_index_teardown_read(&self.id).await;
        if self.deleted.load(Ordering::Acquire) {
            tracing::warn!(index_id = %self.id, "restore dropped: the index was deleted meanwhile");
            return None;
        }
        Some(guard)
    }
}

/// Restore one cold index into the hot registry for use by HTTP handlers.
///
/// Why (issue #993): mirrors `restore_one_index` from `commands/start_restore.rs`
/// but lives in the service layer so it is accessible from library code. Skips
/// the colocated-relocation scan (`try_locate_moved_root`, issue #484) because
/// cold indexes were registered at startup with a valid `root_path`; if the path
/// has since disappeared the restore simply skips the index (consistent with the
/// warm-boot skip behaviour for non-colocated indexes).
/// What: builds the indexer via `build_indexer_from_entry`, derives warm-boot
/// stages from on-disk artifacts, constructs an `IndexHandle`, runs its schema
/// chain (#13752), and registers it in `state.registry` unless the index was
/// deleted since the restore started. An id with neither a cold nor a failed
/// record any more is not restored. Idempotent if the index is already registered. After
/// registering it clears the id's failed mark and consumes its cold entry
/// (#12810). The handle registers with its activity clock stamped (#13265).
/// Test: exercised via `get_or_load_index_loads_cold_index` (mock restore),
/// `a_lazy_load_runs_the_schema_chain_before_the_index_is_served`,
/// `an_index_deleted_while_its_lazy_chain_runs_stays_deleted`,
/// `a_load_whose_cold_entry_a_delete_removed_registers_nothing`,
/// `on_demand_registration_clears_a_stale_failed_mark`,
/// `a_just_restored_non_member_is_not_parked_by_the_next_sweep`, and the
/// lazy-warmboot integration test scenario.
pub(crate) async fn restore_index_on_demand(
    state: &SearchAppState,
    embedder: &Arc<dyn crate::core::Embedder>,
    mut entry: PersistedIndex,
) {
    let id = IndexId::new(entry.id.clone());
    let watch = DeleteWatch::start(&id);
    if state.registry.get(&id).is_some() {
        // Already loaded by a concurrent handler — nothing to do.
        return;
    }
    // #12810: the cold entry this restore loads from, so the reap after
    // registration removes that entry and never a newer one.
    let cold_token = state.cold_store.entry_token(&id);
    // #13752: `entry` is a copy the caller took before it waited. A delete that
    // finished since purged the id's cold and failed records, and then its
    // cancel flag, so `watch` cannot see it. Read after `watch` started: a
    // delete still running holds the flag that `watch` has.
    if state.cold_store.get_persisted(&id).is_none() {
        tracing::warn!(index_id = %id, "lazy-load: nothing restored: the index has no cold entry any more (deleted, or loaded by another request)");
        return;
    }

    // Issue #3993 (Gap F): `find_root_path_collision` (issue #2336) originally
    // scanned only LIVE handles, so it was structurally blind to cold/unloaded
    // entries. Second round (adversarial BLOCK): the create/relocate/reindex
    // write-side guards now ALSO consult `state.cold_store` (see
    // `find_root_path_collision`'s updated doc), so a NEW registration can no
    // longer silently steal a pre-existing cold entry's root_path — that gap
    // is closed at the write side, before this function is ever reached for
    // the interloper. What remains here is the live-handle check: if a live
    // sibling already owns this root_path — which, post-fix, can only happen
    // via pre-existing on-disk corruption (indexes.toml entries that already
    // shared a root_path before any guard ever ran, e.g. hand-edited or
    // inherited from a pre-#2336 daemon) rather than a new call stealing it —
    // this cold entry loses and is marked permanently failed. Reuses the
    // existing primitive rather than adding a fourth collision mechanism.
    //
    // Deliberately NOT scanning `state.cold_store` here (passed as `&[]`):
    // unlike the write-side guards, checking sibling COLD entries at this
    // point would risk marking BOTH of two genuinely concurrently-restoring
    // cold entries `Failed` off a stale snapshot — neither has touched disk
    // yet, so neither check would see the other's restore in flight, and a
    // naive cold-vs-cold check could fail the LEGITIMATE winner just as
    // easily as the loser. The `corpus_open_failed` ground-truth check below
    // (mirroring `create_index_report`/`relocate_index_report`) is the
    // correct backstop for that race instead: redb's real single-open
    // semantics deterministically decide the actual winner, so only the
    // restore that truly lost the race is ever marked failed.
    let live_handles = state.registry.list_handles();
    if let Some(existing_id) = crate::service::server::helpers::find_root_path_collision(
        &live_handles,
        &[],
        &entry.root_path,
        Some(&id),
    ) {
        tracing::warn!(
            "lazy-load: refusing to restore cold index '{}' at {} — root_path \
             already owned by live index '{}' (issue #3993); marking permanently \
             failed so future queries fail fast instead of retrying the doomed \
             restore",
            entry.id,
            entry.root_path.display(),
            existing_id,
        );
        state.cold_store.mark_failed(&id);
        return;
    }

    // Guard against missing root_path. For cold indexes the path was valid when
    // they were parked; if it disappeared we skip gracefully (non-colocated path
    // used here — the relocation scan from issue #484 is a warm-boot-only flow).
    if !entry.root_path.exists() {
        // #4253 review HIGH-2: this arm MUST mark the entry failed. Before
        // #4253 it was terminated only by `get_or_load_index`'s unconditional
        // `mark_loaded`; now that keeping the entry is the transient policy, a
        // deleted root would otherwise return `503 index_loading` forever,
        // re-entering restore on every query and staying counted in
        // `/health`'s `indexes_lazy` for the daemon's life. A root that no
        // longer exists is exactly the permanent case #1106 named.
        tracing::warn!(
            "lazy-load: index '{}' permanently failed — root_path {} no longer exists",
            entry.id,
            entry.root_path.display(),
        );
        state.cold_store.mark_failed(&id);
        return;
    }

    // Re-canonicalize root_path (issue #541).
    let canonical_root = canonicalize_best_effort(&entry.root_path);
    if canonical_root != entry.root_path {
        tracing::info!(
            "lazy-load: index '{}' root_path canonicalized: {} → {}",
            entry.id,
            entry.root_path.display(),
            canonical_root.display(),
        );
        entry.root_path = canonical_root;
    }

    let mut indexer = match build_indexer_from_entry(&entry, embedder).await {
        Ok(idx) => idx,
        Err(e) => {
            // #4253 review HIGH-2: same reasoning as the missing-root arm
            // above. Left retryable, this re-opens the redb corpus and
            // re-allocates the HNSW arena on EVERY query — the unbounded
            // restore storm `ColdIndexStore::mark_failed`'s policy exists to
            // prevent. The operator's remedy (restart or re-register) is the
            // one `search_report`'s 503 already names.
            tracing::error!(
                "lazy-load: index '{}' permanently failed — indexer build failed: {e}",
                entry.id
            );
            state.cold_store.mark_failed(&id);
            return;
        }
    };
    // Issue #3748 slice B PR 1: mirror `restore_one_index` — register the
    // daemon's pool slot so this cold-loaded index's query + catch-up embeds
    // route through Interactive/Background lanes, self-healing across the
    // boot-race window (PR #3784 review finding 1).
    indexer.set_embed_pool_source(Arc::clone(&state.embed_pool));

    // Issue #3993 second round (adversarial BLOCK) ground-truth backstop:
    // `create_index_report` and `relocate_index_report` both check
    // `indexer.corpus_open_failed` after building — the best-effort collision
    // guard above is a check-then-act race (same accepted-race shape as
    // #2519's review for those two handlers), so redb's real single-open
    // semantics are the only thing that can deterministically decide a
    // genuine race: e.g. two DIFFERENT cold entries sharing one (corrupted)
    // root_path, both queried at the same instant, both passing the
    // live-handle check above because NEITHER is live yet. Before this fix,
    // `restore_index_on_demand` was the one write path with no such
    // backstop at all — `corpus_open_failed` was read (below, for warm-boot
    // stage derivation) but never gated on, so a losing racer's broken
    // handle would still be registered live. Mirrors the other two handlers'
    // treatment exactly, and reuses the existing #1106 `mark_failed` outcome
    // so a repeat query fails fast instead of retrying a doomed restore.
    if indexer.corpus_open_failed {
        // #4253: a corpus open that lost a race (`DatabaseAlreadyOpen`) or ran
        // past its deadline is CONTENTION, not breakage — the file was never
        // read, so the corpus is presumed intact. Marking those permanently
        // failed is how a ~20 s cold-start open plus one client retry turned a
        // healthy 200k-chunk index into an unreachable one for the rest of the
        // daemon's life. Reuse #4333's classification, which already draws
        // exactly this line, instead of treating every open failure as fatal.
        let transient = indexer
            .corpus_open_failure
            .map(|kind| kind.is_transient())
            .unwrap_or(false);
        if transient {
            tracing::warn!(
                "lazy-load: corpus open for cold index '{}' at {} failed transiently \
                 ({:?}) — NOT registering a handle, but keeping the cold entry so the \
                 next query retries once the competing opener releases the file \
                 (issue #4253)",
                entry.id,
                entry.root_path.display(),
                indexer.corpus_open_failure,
            );
            return;
        }
        tracing::error!(
            "lazy-load: corpus open failed for cold index '{}' at {} — refusing to \
             register a broken index handle (issue #3993); marking permanently failed",
            entry.id,
            entry.root_path.display(),
        );
        state.cold_store.mark_failed(&id);
        return;
    }

    // Build include_paths / extensions, same logic as start_restore.
    let include_paths: Vec<std::path::PathBuf> = entry
        .include_paths
        .iter()
        .filter(|p| !p.trim().is_empty() && p.trim() != ".")
        .map(|p| entry.root_path.join(p.trim()))
        .collect();
    let extensions: Vec<String> = entry
        .extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_string())
        .filter(|e| !e.is_empty())
        .collect();
    indexer.set_domain_terms(entry.domain_terms.clone());

    // #4391: same fix as `start_restore` — a lazy reload that re-derived the SHA
    // from live git made the query-wake reconcile inert for cold-parked and
    // selectively-warm-booted indexes, the two cases `tickers.rs` cites as safe.
    let indexed_head_sha = crate::service::boot_markers::resolve_indexed_head_sha(&entry);
    let lexical_only = entry.lexical_only;
    let skip_kg = entry.skip_kg;
    let skip_vector = entry.skip_vector;
    let defer_embed = entry.defer_embed;
    // #4390: read the marker before `entry` is consumed by the handle below.
    let deferred_embed_pending = entry.deferred_embed_pending;
    // #8883: the operator's serve-only mark travels onto the handle.
    let serve_only = entry.serve_only;

    // Issue #1158: read corpus_open_failed before chunk_count so a redb
    // incompatible-format failure surfaces as Failed instead of InProgress.
    // #4333: see `commands::start_restore` — the kind, not a bool.
    let corpus_open_failure = indexer.corpus_open_failure;
    let chunk_count = indexer
        .corpus_store()
        .and_then(|c| c.chunk_count().ok())
        .unwrap_or(0);
    // Issue #2922: fold in `hnsw_load_failed` so a truncated/corrupt on-disk
    // snapshot (still detected as "exists" by `has_persisted_hnsw`) doesn't
    // report semantic search as ready when the store actually fell back to
    // fresh/empty. See the matching comment in `commands/start_restore.rs`.
    let hnsw_snapshot_ready = !indexer.hnsw_load_failed
        && crate::service::persistence::hnsw_path_for_entry(&entry)
            .map(|p| crate::service::persistence::has_persisted_hnsw(&p))
            .unwrap_or(false);
    let graph_node_count = indexer.snapshot_symbol_graph().await.node_count();
    let mut stages = derive_warm_boot_stages(WarmBootInputs {
        chunk_count,
        hnsw_snapshot_ready,
        graph_node_count,
        lexical_only,
        skip_kg,
        skip_vector,
        corpus_open_failure,
    });
    // #8134: vectors restored over an empty corpus are not a ready lane.
    let vectors = indexer.vector_count().await.unwrap_or(0);
    crate::service::warm_boot::fail_semantic_over_empty_corpus(&mut stages, chunk_count, vectors);

    tracing::info!(
        "lazy-load: index '{}' restored — chunks={} hnsw_snapshot={} \
         graph_nodes={} lexical_only={} skip_kg={} skip_vector={} corpus_open_failure={:?}",
        entry.id,
        chunk_count,
        hnsw_snapshot_ready,
        graph_node_count,
        lexical_only,
        skip_kg,
        skip_vector,
        corpus_open_failure,
    );

    // #8922: a persisted glob that does not parse is skipped, never applied
    // to every path; say so with the index id, and GET config reports it.
    crate::core::repo_config::report_invalid_restored_globs(&entry.id, &entry.exclude_globs);
    // #13265: a finished restore is activity; the grace period starts here,
    // not when the indexer was built before a minutes-long corpus open.
    indexer.touch_activity();
    let handle = IndexHandle {
        id: id.clone(),
        indexer: Arc::new(tokio::sync::RwLock::new(indexer)),
        root_path: entry.root_path,
        // #7434: a multi-root index comes back multi-root.
        additional_roots: entry.additional_roots,
        include_paths,
        exclude_globs: entry.exclude_globs,
        extensions,
        // #12936: the opt-in extra extensions come back from `indexes.toml`.
        extra_extensions: entry.extra_extensions,
        domain_terms: entry.domain_terms,
        include_docs: entry.include_docs,
        respect_gitignore: entry.respect_gitignore,
        follow_links: entry.follow_links,
        extra_skip_dirs: entry.extra_skip_dirs,
        data_file_max_bytes: crate::service::persistence::resolve_data_file_max_bytes(
            entry.data_file_max_bytes,
        ),
        path_filter: entry.path_filter,
        context_embedding: Arc::new(tokio::sync::RwLock::new(None)),
        context_summary: Arc::new(tokio::sync::RwLock::new(None)),
        indexed_head_sha: Arc::new(tokio::sync::RwLock::new(indexed_head_sha)),
        last_indexed_at: Arc::new(tokio::sync::RwLock::new(None)),
        lexical_only,
        skip_kg,
        skip_vector,
        serve_only,
        defer_embed,
        stages: Arc::new(tokio::sync::RwLock::new(stages)),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(tokio::sync::RwLock::new(
            crate::core::registry::WalkDiagnostics::default(),
        )),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        // #11655: the persisted caps, defaults when unset.
        size_caps: crate::service::size_caps::FileSizeCaps::resolve(
            entry.source_file_max_bytes,
            entry.office_file_max_bytes,
        ),
    };
    // #13752: the chain runs before registration, so a request meanwhile gets
    // `index_loading` and nothing of the chain holds the permit once it serves.
    if !run_schema_chain_before_serving(&handle, &watch).await {
        return;
    }
    let Some(no_delete) = watch.hold_unless_deleted().await else {
        return;
    };
    let registered = state.registry.register(handle);
    // #12810: registration settles the id. Drop any stale failed mark, and
    // consume the cold entry here: a restore detached past its deadline has no
    // `get_or_load_index` caller left to do it, and a lingering entry blocks
    // every later residency park.
    state.cold_store.clear_failed(&id);
    state.cold_store.mark_loaded_if(&id, cold_token);
    drop(no_delete);
    // #4390: a cold-parked index reloaded on demand gets the same re-arm the
    // eager warm-boot path does — otherwise an interrupted pass on a parked
    // index would wait for an unrelated reindex, indefinitely on a quiet repo.
    // #8726: a snapshot on disk is not a complete one. A store short of the
    // corpus is demoted and backfilled; that pass also settles the #4390 marker.
    if !crate::service::vector_gap::reconcile_semantic_vector_gap(&registered).await {
        crate::service::boot_markers::rearm_deferred_embed_if_pending(
            &registered,
            deferred_embed_pending,
            chunk_count,
        )
        .await;
    }
}

/// Run `handle`'s schema-migration chain before a late restore registers it.
///
/// Why (#13752): the boot chain walks only the indexes resident at boot, so a
/// cold-parked index, and an index whose boot restore was parked by its
/// deadline and registered later, was served at its stored schema. A chain
/// spawned detached after registration (843973f45d) held the per-index permit
/// while the index served, and a config PATCH right after the load got 409.
/// What: a no-op under `TRUSTY_DISABLE_MIGRATIONS=1`, as on boot. Otherwise
/// the boot path's `run_migrations_exclusive` (permit, then teardown read).
/// A failure follows the boot rule: `run_migrations` has recorded
/// `migration_error`, and the index registers at its current schema. A chain a
/// delete cancelled or came before returns `false`, and the caller registers
/// nothing. `true` does not rule out a delete since the chain's last
/// checkpoint; [`DeleteWatch::hold_unless_deleted`] does. Callers:
/// the lazy load here and the parked boot restore (`restore_one_index`).
/// Test: `a_lazy_load_runs_the_schema_chain_before_the_index_is_served`,
/// `a_cancelled_chain_registers_nothing_and_the_next_load_finishes_it`,
/// `a_failed_chain_reports_migration_error_and_the_next_load_finishes_it`,
/// `a_restore_parked_at_boot_runs_the_schema_chain_before_it_serves`,
/// `a_parked_restore_whose_chain_fails_registers_with_migration_error`.
pub async fn run_schema_chain_before_serving(handle: &IndexHandle, watch: &DeleteWatch) -> bool {
    if std::env::var("TRUSTY_DISABLE_MIGRATIONS").as_deref() == Ok("1") {
        return true;
    }
    let registry = MigrationRegistry::new();
    match run_migrations_exclusive(handle, &registry, &watch.deleted).await {
        Ok(ran) => ran,
        Err(e) if cancelled_by_delete(&e) => {
            tracing::warn!(
                index_id = %handle.id,
                "schema chain stopped for a delete; not registering ({e:#})"
            );
            false
        }
        Err(e) => {
            tracing::warn!(
                index_id = %handle.id,
                "schema migration failed (index kept at current schema): {e:#}"
            );
            true
        }
    }
}

/// Whether `e` is the #3049 cancel checkpoint of M005 or M006, not a fault.
fn cancelled_by_delete(e: &MigrationError) -> bool {
    let MigrationError::Apply { source, .. } = e else {
        return false;
    };
    source.downcast_ref::<M005Cancelled>().is_some()
        || source.downcast_ref::<M006Cancelled>().is_some()
}
