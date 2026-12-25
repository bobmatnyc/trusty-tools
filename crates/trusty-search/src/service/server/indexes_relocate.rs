//! `PATCH /indexes/:id` — in-place root relocation (issue #1073).
//!
//! Why: when a project directory moves on disk the colocated `.trusty-search/`
//! bundle (HNSW snapshot + redb corpus + persisted file-hash cache) moves with
//! it. This module provides the handler that rebinds the daemon's in-memory
//! registry and `indexes.toml` to the new path WITHOUT clearing the hash cache,
//! so a subsequent incremental reindex skips all unchanged files (zero re-embeds
//! for a pure directory move).
//! What: `RelocateIndexRequest` + `relocate_index_report` — the core
//! validates the new path, rebuilds the `IndexHandle`, persists the change, and
//! updates `indexed_root` in the corpus `_meta` table.
//!
//! Issue #1089: the handler previously hardcoded `colocated: true` when building
//! the `PersistedIndex` to persist. This caused two problems:
//!   1. It would rewrite the on-disk entry with `colocated = true` even if the
//!      stored entry had `colocated = false` (legacy central-store layout).
//!   2. Because `upsert_index_registry_entry` overwrites the whole record,
//!      other indexes' entries in `indexes.toml` retained their values — but
//!      the PATCHED index's `colocated` field was forcibly toggled.
//!
//! Fix: load the existing `PersistedIndex` from `indexes.toml` first and
//! preserve its `colocated` flag (along with all other persisted fields not
//! supplied by the PATCH request).
//!
//! Issue #1088: colocated-flag flips wiped central-store data. Root cause is
//! the same `colocated: true` hardcode — when a user manually edited
//! `indexes.toml` to set `colocated = false` (to match reality) and the daemon
//! restarted, `create_index_report` or this PATCH handler would restore
//! `colocated = true`, and `build_indexer_from_entry` would create a fresh
//! `.trusty-search/` dir that shadowed the real central-store data. Fix: read
//! the persisted `colocated` value and refuse to silently toggle it — see
//! the guard added below.
//!
//! Review finding (PR #1103): the handler set `last_queried_unix` and
//! `last_indexed_unix` to `None` even though the comment said "preserve them".
//! Fix: load both timestamps from the on-disk entry in the same read that
//! fetches `colocated` so relocation never silently zeroes the LRU sort key.
//!
//! Test: `relocate_index_updates_root_path` in `tests_index.rs`;
//!       `relocate_preserves_colocated_flag` in `tests_index.rs`;
//!       `relocate_preserves_lru_timestamps` in `tests_index.rs`.

use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::Arc;

use crate::core::registry::{IndexHandle, IndexId};

use super::helpers::{
    embedder_error_response, embedder_initializing_response, find_root_path_collision,
    root_path_collision_response, validate_root_path,
};
use super::state::{DaemonEvent, SearchAppState};

/// Request body for `PATCH /indexes/:id` — in-place root relocation (#1073).
///
/// Why: exposes the new `root_path` for an existing index so callers can update
/// the daemon's registry after a project directory has moved on disk, without
/// triggering a full re-embed of unchanged files.
/// What: a single `root_path` field containing the new absolute directory path.
/// Test: `relocate_index_updates_root_path` in `tests_index.rs`.
#[derive(Deserialize)]
pub(crate) struct RelocateIndexRequest {
    /// New absolute path to which the index's project directory has moved.
    pub root_path: std::path::PathBuf,
}

/// The body `PATCH /indexes/{id}` serves, without the transport (#6285 slice 4):
/// rebind an existing index to a new root path (#1073).
///
/// Why: when a project directory moves (volume remount, machine migration,
/// worktree relocation) the colocated `.trusty-search/` data (HNSW snapshot +
/// redb corpus + persisted file-hash cache) moves with it. This updates the
/// in-memory registry and `indexes.toml` to reflect the new path WITHOUT
/// clearing the hash cache, so a subsequent reindex skips all unchanged files
/// (zero re-embeds for a pure move). `search.index.relocate` rebinds an index
/// over the socket. Relocation swaps a live handle and rewrites
/// `indexes.toml`, so each refusal below is a point where the rebind must NOT
/// happen — a socket that classified any of them differently could rebind an
/// id the HTTP route refuses.
///
/// What: (1) validates the new path is absolute, exists, and is a directory;
/// (2) rebuilds the `IndexHandle` from the updated `PersistedIndex` entry (so
/// the colocated HNSW/redb at the new location are opened correctly); (3)
/// writes the new `root_path` to `indexes.toml` via
/// `upsert_index_registry_entry`; (4) updates the in-memory DashMap; (5) also
/// updates `indexed_root` in the corpus's `_meta` table so the next reindex
/// does NOT see a root-move (which would otherwise clear the hash cache for
/// non-colocated legacy indexes). Emits `IndexRegistered` so connected UIs
/// refresh.
///
/// Returns 404 when `id` is not in the registry, 400 for an invalid path, 409
/// while a reindex holds the index's permit or when the new root would contain
/// a data-dir store (#8499), 500 on internal rebuild failure. On success returns
/// `{ "id": "…", "relocated": true, "new_root_path": "…" }`. Each refusal is
/// its HTTP status beside its body — the pair
/// [`crate::service::rpc::error::rpc_error_from_http`] reads.
///
/// Test: `relocate_index_updates_root_path` in `tests_1073.rs`;
/// `relocate_over_the_socket_matches_the_http_body`,
/// `a_refused_relocate_leaves_the_root_where_it_was_on_either_transport` in
/// `crate::service::rpc::writes`.
pub(crate) async fn relocate_index_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: RelocateIndexRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    // #3049: relocate rebuilds the indexer and swaps the registered handle, so
    // it holds the teardown lock's shared side for the whole operation — a
    // concurrent DELETE must not tear the index down half way through.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index_id).await;

    // Retrieve the existing handle so we can clone its configuration.
    let existing = match state.registry.get(&index_id) {
        Some(h) => h,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                serde_json::json!({ "error": format!("unknown index: {id}") }),
            ));
        }
    };

    // Validate and canonicalize the new root path. Relocate has no
    // `allow_sensitive_path` opt-in on its request type, so this always
    // enforces the full denylist (`false`) — unchanged from before.
    // #767: relocating is index creation at a new root — same opt-in gate.
    let new_root = match validate_root_path(&req.root_path, false, &state.allowlist_paths).await {
        Ok(p) => p,
        Err(refusal) => return Err(refusal),
    };

    // Issue #2336: relocating onto the index's OWN current root is a no-op —
    // short-circuit before any rebuild. Without this, rebuilding the indexer
    // below would try to open the SAME redb file that `existing`'s handle
    // still has open (it is only swapped out after the rebuild succeeds),
    // which is exactly the single-open collision the guard below exists to
    // prevent — just against itself instead of a sibling index. Comparing
    // canonical paths (both sides of `==` are canonicalized) makes this exact.
    if new_root == existing.root_path {
        return Ok(serde_json::json!({
            "id": id,
            "relocated": true,
            "new_root_path": new_root.to_string_lossy(),
            "reason": "already at this root_path (no-op)",
        }));
    }

    // #8499: a reindex, deferred-embed pass or component catch-up holds this
    // permit for its whole run and reads the root as it goes. Rebinding under
    // it splits the handle root from the indexer root (#4951) mid-walk, so
    // refuse instead; the permit is held to the end, so no reindex can start
    // against a half-applied relocate either.
    let Ok(_index_permit) = crate::service::reindex::index_semaphore(&index_id).try_acquire_owned()
    else {
        tracing::warn!("relocate[{id}]: refused — a reindex is running on this index (#8499)");
        return Err(relocate_busy_response(id));
    };
    // #8659: name the relocate to a migration waiting on this permit.
    let _holder = crate::service::reindex::mark_index_permit_holder(&index_id, "relocate");

    // Issue #2336: reject relocating onto a root_path already owned by a
    // DIFFERENT registered index. Same hazard as `create_index_report`: two
    // live registrations sharing one colocated root resolve to the SAME
    // on-disk redb corpus. (This index's own root is handled by the no-op
    // short-circuit above, so `exclude_id` here is defense-in-depth only.)
    //
    // Issue #3993 second round (adversarial BLOCK): also check
    // `state.cold_store` — relocating onto a cold entry's parked root is the
    // same root-theft as `create_index_report`'s cold blind spot, just via
    // the PATCH path instead. One shared primitive, one shared fix.
    //
    // #8499: held to the registry swap, so a create or relocate into an equal
    // or nested root waits here and then sees this one's handle — the same
    // claim `POST /indexes` holds (#2336 check-then-act).
    let _claim = super::create_layout::claim_registration(id, &new_root).await;
    let handles = state.registry.list_handles();
    let cold_entries = state.cold_store.snapshot();
    if let Some(existing_id) =
        find_root_path_collision(&handles, &cold_entries, &new_root, Some(&index_id))
    {
        tracing::warn!(
            "relocate[{id}]: refusing to relocate to {} — root_path already owned by '{}' \
             (issues #2336, #3993)",
            new_root.display(),
            existing_id,
        );
        return Err(root_path_collision_response(&existing_id, &new_root));
    }
    // #8499: nested roots, as `POST /indexes` checks them (#4289).
    match super::root_overlap::find_root_overlap(
        &handles,
        &cold_entries,
        &new_root,
        Some(&index_id),
    ) {
        Ok(None) => {}
        Ok(Some(conflict)) => {
            tracing::warn!(
                "relocate[{id}]: refusing to relocate to {} — overlaps index '{}' (#4289)",
                new_root.display(),
                conflict.index_id,
            );
            return Err(super::root_overlap::root_overlap_response(
                &conflict, &new_root,
            ));
        }
        Err(failure) => return Err(super::root_overlap::overlap_check_failed_response(&failure)),
    }

    // Require an embedder so we can rebuild the indexer (it needs to open
    // the colocated HNSW/redb at the new location).
    let Some(embedder) = state.current_embedder().await else {
        if let Some(err) = state.current_embedder_error() {
            return Err(embedder_error_response(&err));
        }
        return Err(embedder_initializing_response());
    };

    // Load the existing on-disk entry from indexes.toml once so we can preserve
    // all persisted fields that the PATCH request does not supply.
    //
    // Issue #1088/#1089: the previous code hardcoded `colocated: true` here,
    // which would silently toggle a legitimately `colocated = false` entry and
    // re-introduce the #1088 data-wipe on the next save. Disk entry wins for
    // `colocated` — the user's manual edit must be honoured.
    //
    // Issue #1097: fall back to `false` (central-store) on IO error or missing
    // entry. `false` is safe — it keeps the index in the global data dir.
    //
    // Issue #993 / review finding: the previous code set `last_queried_unix` and
    // `last_indexed_unix` to `None` even though the comment said "preserve them".
    // Read both from the on-disk entry so a PATCH /indexes/:id does not silently
    // zero the LRU sort key and demote a heavily-used index to the cold-store
    // tail on the next selective warm-boot.
    let on_disk = crate::service::persistence::load_index_registry()
        .ok()
        .and_then(|entries| entries.into_iter().find(|e| e.id == id));

    let on_disk_colocated = on_disk.as_ref().map(|e| e.colocated).unwrap_or(false);
    // #8499: a data-dir store stays put while the root moves; refuse a new
    // root whose work tree would then contain it.
    if !on_disk_colocated {
        if let Err(e) =
            crate::service::storage_layout::refuse_data_dir_store_in_work_tree(id, &new_root)
        {
            let status = if crate::service::storage_layout::is_write_refusal(&e) {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            tracing::error!("relocate[{id}]: {e:#}");
            return Err((status, serde_json::json!({ "error": format!("{e:#}") })));
        }
    }
    let on_disk_last_queried = on_disk.as_ref().and_then(|e| e.last_queried_unix);
    let on_disk_last_indexed = on_disk.as_ref().and_then(|e| e.last_indexed_unix);

    // Build a PersistedIndex from the existing handle's metadata, substituting
    // the new root path. We preserve all other settings (filters, extensions,
    // lexical_only, etc.) so the handle stays consistent.
    let existing_entry = crate::service::persistence::PersistedIndex {
        id: id.to_string(),
        root_path: new_root.clone(),
        // #7434: relocation moves the primary root only; the additional roots
        // are other trees and carry forward unchanged.
        additional_roots: existing.additional_roots.clone(),
        include_paths: existing
            .include_paths
            .iter()
            .filter_map(|p| p.to_str().map(str::to_string))
            .collect(),
        exclude_globs: existing.exclude_globs.clone(),
        // #10532: relocation keeps the stored profile.
        profile: on_disk.as_ref().and_then(|e| e.profile.clone()),
        profile_hash: on_disk.as_ref().and_then(|e| e.profile_hash.clone()),
        extensions: existing.extensions.clone(),
        extra_extensions: existing.extra_extensions.clone(),
        domain_terms: existing.domain_terms.clone(),
        path_filter: existing.path_filter.clone(),
        include_docs: existing.include_docs,
        respect_gitignore: existing.respect_gitignore,
        // Preserve the symlink policy across relocation.
        follow_links: existing.follow_links,
        // Issue #1372: preserve hygiene knobs across relocation.
        extra_skip_dirs: existing.extra_skip_dirs.clone(),
        data_file_max_bytes: Some(existing.data_file_max_bytes),
        // #11655: preserve the size-cap overrides across relocation.
        source_file_max_bytes: existing.size_caps.overrides().0,
        office_file_max_bytes: existing.size_caps.overrides().1,
        lexical_only: existing.lexical_only,
        skip_kg: existing.skip_kg,
        skip_vector: existing.skip_vector,
        defer_embed: existing.defer_embed,
        // Issue #1088/#1089: preserve the persisted colocated flag rather than
        // hardcoding true. Toggling this flag silently would route the indexer
        // to a different data directory and could destroy central-store data.
        colocated: on_disk_colocated,
        // Issue #993: preserve LRU timestamps from disk so relocation doesn't
        // reset warm-boot priority for recently-queried or recently-indexed
        // indexes. `None` here would zero the sort key and move this index to
        // the cold tail on the next selective warm-boot start.
        last_queried_unix: on_disk_last_queried,
        last_indexed_unix: on_disk_last_indexed,
        // DOC-37: re-derive the canonical repo identity for the NEW root (a
        // relocation can move within the same repo or to a different one), and
        // fall back to the previously-stored identity when the new root has none
        // derivable — never regress a known identity to `None`.
        repo_identity: trusty_common::repo_identity::RepoIdentity::derive(&new_root)
            .map(|r| r.canonical())
            .or_else(|| on_disk.as_ref().and_then(|e| e.repo_identity.clone())),
        // #4095: an explicit relocation is exactly the resolution the
        // ambiguity grace clock was waiting for — clear it, or a stale stamp
        // would keep aging toward a reap of a now-healthy registration.
        ambiguous_root_since_unix: None,
        // #4391: the corpus is unchanged by a relocation — only its root moved —
        // so the SHA it was built against still describes it. Dropping the stamp
        // would make the next boot see "never stamped" and re-walk the tree.
        indexed_head_sha: on_disk.as_ref().and_then(|e| e.indexed_head_sha.clone()),
        // #4390: likewise, a pass owed before the move is still owed after it.
        deferred_embed_pending: on_disk
            .as_ref()
            .map(|e| e.deferred_embed_pending)
            .unwrap_or(false),
        // #8883: moving the root does not lift the serve-only mark.
        serve_only: existing.serve_only,
        // #14094: a relocation keeps the config pin and the last charge.
        resident_pin: on_disk.as_ref().map(|e| e.resident_pin).unwrap_or(false),
        resident_chunks: on_disk.as_ref().and_then(|e| e.resident_chunks),
    };

    // Rebuild the indexer from the new entry so the colocated HNSW/redb at
    // the new root are opened (or created if missing — the directory existed
    // per validate_root_path above).
    //
    // #8499: a data-dir store (every new index's layout) does not move with
    // the root, and the live handle holds its redb open, so a rebuild fails on
    // the second open. Rebind the live indexer to the new root instead.
    let indexer = if !on_disk_colocated {
        existing
            .indexer
            .write()
            .await
            .set_root_path(new_root.clone());
        Arc::clone(&existing.indexer)
    } else {
        let mut new_indexer = match crate::service::persistence_loader::build_indexer_from_entry(
            &existing_entry,
            &embedder,
        )
        .await
        {
            Ok(idx) => idx,
            Err(e) => {
                tracing::error!(
                    "relocate[{id}]: failed to rebuild indexer at {}: {e}",
                    new_root.display()
                );
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({ "error": format!("indexer rebuild failed: {e}") }),
                ));
            }
        };
        // Issue #3748 slice B PR 1: wire the priority-lane pool so the relocated
        // index's query + catch-up embeds route through Interactive/Background
        // lanes instead of the raw embedder. Registers the daemon's own slot so
        // a boot-race window self-heals (PR #3784 review finding 1).
        new_indexer.set_embed_pool_source(Arc::clone(&state.embed_pool));

        // Issue #2336 defense-in-depth: `corpus_open_failed` is the ground truth
        // for a broken redb open (a raced collision, or an unrelated open
        // error) — it must not be silently rebound to as a healthy
        // `200 {"relocated": true}` handle.
        if new_indexer.corpus_open_failed {
            tracing::error!(
                "relocate[{id}]: corpus open failed at {} — refusing to relocate to a broken \
             index handle (issue #2336)",
                new_root.display()
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({
                    "error": format!(
                        "corpus open failed for root_path {:?}; refusing to relocate to a broken \
                         index handle",
                        new_root.display()
                    )
                }),
            ));
        }
        Arc::new(tokio::sync::RwLock::new(new_indexer))
    };

    // Persist the updated entry to indexes.toml BEFORE replacing the handle,
    // so a daemon restart sees the new root even if the in-memory swap below
    // is interrupted.
    if let Err(e) = crate::service::persistence::upsert_index_registry_entry(existing_entry.clone())
    {
        tracing::warn!("relocate[{id}]: could not persist new root_path to indexes.toml: {e}");
    }

    // Also update roots.toml so the startup scanner can find the new location.
    if let Err(e) = crate::service::roots_registry::upsert_root(new_root.clone()) {
        tracing::warn!("relocate[{id}]: could not update roots.toml: {e}");
    }

    // Build the replacement handle, preserving all in-memory fields from
    // the existing handle (stage states, context embedding, …).
    let new_handle = IndexHandle {
        id: index_id.clone(),
        indexer,
        root_path: new_root.clone(),
        additional_roots: existing.additional_roots.clone(),
        include_paths: existing.include_paths.clone(),
        exclude_globs: existing.exclude_globs.clone(),
        extensions: existing.extensions.clone(),
        extra_extensions: existing.extra_extensions.clone(),
        domain_terms: existing.domain_terms.clone(),
        include_docs: existing.include_docs,
        respect_gitignore: existing.respect_gitignore,
        // Preserve the symlink policy across relocation.
        follow_links: existing.follow_links,
        // Issue #1372: preserve hygiene knobs across relocation.
        extra_skip_dirs: existing.extra_skip_dirs.clone(),
        data_file_max_bytes: existing.data_file_max_bytes,
        path_filter: existing.path_filter.clone(),
        // Preserve in-memory context/stage/SHA fields from the existing handle
        // so ongoing searches see a coherent state.
        context_embedding: Arc::clone(&existing.context_embedding),
        context_summary: Arc::clone(&existing.context_summary),
        indexed_head_sha: Arc::clone(&existing.indexed_head_sha),
        last_indexed_at: Arc::clone(&existing.last_indexed_at),
        lexical_only: existing.lexical_only,
        skip_kg: existing.skip_kg,
        skip_vector: existing.skip_vector,
        serve_only: existing.serve_only,
        defer_embed: existing.defer_embed,
        stages: Arc::clone(&existing.stages),
        search_pressure: Arc::clone(&existing.search_pressure),
        walk_diagnostics: Arc::clone(&existing.walk_diagnostics),
        // #6524: a rebuild must not drop an operator's pause or the event feed.
        embedding_pause: Arc::clone(&existing.embedding_pause),
        file_events: Arc::clone(&existing.file_events),
        size_caps: existing.size_caps,
    };

    // Issue #3995 round 5 (CRITICAL): snapshot the cold-store entry (if any)
    // parked under `index_id` BEFORE registering the replacement handle below
    // — the "expected" half of the identity guard, mirrored from
    // `create_index_report`. See `mark_loaded_if` below for why.
    let cold_entry_before_register = state.cold_store.entry_token(&index_id);

    // Atomically replace the in-memory registry entry.
    state.registry.register(new_handle);

    // Issue #3993 review round 3 (HIGH, applied here for consistency): reap
    // any stale `state.cold_store` record parked under this SAME id. Under
    // correct operation this is always a no-op — reaching this line already
    // required `state.registry.get(&index_id)` to return `Some` above (404
    // otherwise), so `id` was already live BEFORE this handler ran, meaning
    // it could not simultaneously be a pending cold entry (cold→live
    // promotion always goes through `get_or_load_index`, which calls
    // `cold_store.mark_loaded` itself). This call exists purely as
    // defense-in-depth against residual corruption predating this fix (e.g.
    // an id that was created — before `create_index_report`'s fix above
    // shipped — while a stale cold record for it already existed, so it went
    // live without ever being reaped): relocating that id is a natural,
    // cheap point to self-heal the invariant rather than leaving the old
    // root permanently poisoned. Keyed by `IndexId`, so it can only ever
    // touch this id's own record.
    //
    // Issue #3995 round 5 (CRITICAL): identity-guarded against
    // `cold_entry_before_register` — see `create_index_report`'s identical
    // comment and `ColdIndexStore::mark_loaded_if` for the race this closes
    // (a concurrent residency-sweep park inserting a fresh cold entry for
    // this same id in the window between the snapshot above and here).
    state
        .cold_store
        .mark_loaded_if(&index_id, cold_entry_before_register);

    // Update `indexed_root` in the corpus `_meta` table so the root-move
    // detection in `spawn_reindex_with_cleanup` does NOT fire on the next
    // incremental reindex (which would otherwise clear the hash cache for
    // non-colocated legacy indexes).
    if let Some(h) = state.registry.get(&index_id) {
        if let Err(e) = h.write_indexed_root(&new_root).await {
            tracing::warn!(
                "relocate[{id}]: failed to update indexed_root in corpus \
                 (next reindex may re-detect root move): {e}"
            );
        }
    }

    state.emit(DaemonEvent::IndexRegistered { id: id.to_string() });
    tracing::info!("relocate[{id}]: rebind complete → {}", new_root.display());

    Ok(serde_json::json!({
        "id": id,
        "relocated": true,
        "new_root_path": new_root.to_string_lossy(),
    }))
}

/// `409` for a relocate refused because a reindex holds the per-index permit.
///
/// Why (#8499): relocate must not rebind a root a running reindex is walking.
/// What: `409 { error, index_id }`; the error names the running reindex and
/// says to retry — mirrors `PATCH /indexes/:id/config`'s busy answer.
/// Test: `relocate_is_refused_while_a_reindex_is_in_flight`.
fn relocate_busy_response(id: &str) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": format!(
                "a reindex, deferred-embed pass or component catch-up is running on index \
                 '{id}' — relocate refused; retry once it completes (#8499)"
            ),
            "index_id": id,
        }),
    )
}
