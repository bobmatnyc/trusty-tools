//! Index lifecycle handlers: list, create.
//!
//! Why: Groups the core index registry endpoints (`GET /indexes`, `POST /indexes`)
//! with their request/response types. The `PATCH /indexes/:id` relocate handler
//! lives in `indexes_relocate` to keep this file under the 500-line cap.
//! What: `list_indexes_report`, `create_index_report`, and the types they use
//! (`ListIndexesParams`, `IndexDetailEntry`).
//! Issue #2336: `create_index_report` also guards against registering a
//! second index over a `root_path` already owned by a different registered
//! id (409), and refuses to register a handle whose corpus open failed.
//! Test: `create_index_rejects_relative_root_path`, `tests_2336.rs`, and
//! related tests.
use serde::Deserialize;
use std::sync::Arc;

use crate::core::registry::{IndexHandle, IndexId};

use super::helpers::{
    embedder_error_response, embedder_initializing_response, find_root_path_collision,
    identifies_same_root, root_path_collision_response, root_path_mismatch_response,
    validate_root_path,
};
use super::router::{CreateIndexRequest, IndexDetailEntry};
use super::state::{DaemonEvent, SearchAppState};
use super::status::index_disk_and_mtime;

/// Query parameters accepted by `GET /indexes`.
///
/// Why: the `?format=tree` variant returns hierarchy metadata (parent/child
/// relationships derived from `root_path` prefix containment) without breaking
/// the default flat-string response that existing callers depend on.
/// What: `format = "tree"` → object-array response; any other value (or
/// absent) → the existing `{ "indexes": ["id1", "id2"] }` flat response.
/// Test: `list_indexes_tree_format_shape`, `list_indexes_flat_default_unchanged`,
/// and `list_indexes_details_includes_size_bytes`.
#[derive(Deserialize, Default)]
pub(crate) struct ListIndexesParams {
    #[serde(default)]
    pub(crate) format: Option<String>,
    /// Issue #312: when `true`, return `[{id, size_bytes}]` objects instead of
    /// bare strings so callers can display per-index disk usage.
    #[serde(default)]
    pub(crate) details: bool,
    /// DOC-37 (issue #2611): restrict the listing to indexes whose canonical
    /// repo identity matches this `owner/repo` (or `content:<sha>`) value.
    ///
    /// Why: the whole point of the identity join key is answering "show me every
    /// index for THIS repo" — the live checkout, the `.base` clone, and every
    /// session worktree — instead of scanning a flat list of unrelated ids.
    /// What: the value is parsed to canonical form before comparison so casing /
    /// slug differences still match; unparseable input is compared verbatim.
    /// Absent ⇒ no filtering (today's behaviour).
    #[serde(default)]
    pub(crate) repo_identity: Option<String>,
}

/// Resolve the canonical repo identity for each registered handle (DOC-37).
///
/// Why: `GET /indexes` needs a per-index identity for the `?repo_identity=`
/// filter and the `?details=true` output. The durable source is
/// `PersistedIndex::repo_identity` (populated at registration / relocate /
/// warm-boot backfill in `start_restore.rs`) — this function reads ONLY that
/// stored value, one `indexes.toml` load for the whole request. It deliberately
/// does NOT fall back to a live `RepoIdentity::derive` per handle: that would
/// shell out to `git` (a blocking subprocess) once per handle lacking a
/// persisted identity, and on a daemon with ~75 legacy indexes that is 100+
/// synchronous subprocess spawns inside this async handler on every
/// `GET /indexes` call until the next warm-boot backfill runs. A handle with no
/// stored identity yet simply reports `None` here (until warm-boot backfills it,
/// or a `PATCH`/relocate/reindex re-derives it) — bounded, not unbounded, work
/// per request.
/// What: loads the persisted registry (best-effort — empty `HashMap` on load
/// failure) and returns `(id, PersistedIndex::repo_identity)` for every
/// registered handle; ids with no matching persisted entry map to `None`.
/// Issue #2717: the registry source is taken from `state` — either the
/// test-injected `registry_path_override` (via `load_index_registry_at`) or,
/// in production, the env-resolved `load_index_registry()`. Reading the path
/// off `state` rather than calling `getenv(TRUSTY_DATA_DIR)` here is what lets
/// tests avoid mutating global env, closing the parallel-load flake where a
/// concurrent env mutation torn-read this handler's data-dir lookup.
/// Test: `list_indexes_repo_identity_details_and_filter`,
/// `list_indexes_repo_identity_tree_filter` (`list_repo_identity_tests.rs`),
/// which seed `indexes.toml` directly rather than relying on a live derive.
fn resolve_identities(
    state: &SearchAppState,
    handles: &[Arc<IndexHandle>],
) -> std::collections::HashMap<String, Option<String>> {
    resolve_persisted_facts(state, handles)
        .into_iter()
        .map(|(id, facts)| (id, facts.repo_identity))
        .collect()
}

/// What one `indexes.toml` row contributes to a `?details=true` entry (#6424).
///
/// Why: `last_used_unix` and `repo_identity` come from the same persisted row,
/// and reading them in two passes would load and parse `indexes.toml` twice per
/// request. The console polls this endpoint every 20 s, so the second load is
/// pure waste on a daemon with a hundred registrations.
/// What: the two persisted fields the details arm reports, both `None` for a
/// registered handle with no row yet.
/// Test: `list_indexes_details_includes_last_used_unix`.
#[derive(Clone, Default)]
struct PersistedFacts {
    repo_identity: Option<String>,
    last_used_unix: Option<u64>,
}

/// Read every registered handle's persisted row from `indexes.toml` (#6424).
///
/// Why: [`resolve_identities`]'s whole body, widened by one field. The reasoning
/// on that function — one registry load per request, and never a live `git`
/// derive per handle — governs this one and is not restated.
/// What: one registry load; per handle, its stored `repo_identity` and
/// `max(last_queried_unix, last_indexed_unix)`. Both halves absent ⇒
/// `last_used_unix: None`, which is "never used", not "used at the epoch".
/// `Option<u64>`'s own ordering does the max: `None` sorts below every `Some`.
/// Test: `list_indexes_details_includes_last_used_unix`,
/// `list_indexes_details_last_used_absent_when_never_used`.
fn resolve_persisted_facts(
    state: &SearchAppState,
    handles: &[Arc<IndexHandle>],
) -> std::collections::HashMap<String, PersistedFacts> {
    let loaded = match &state.registry_path_override {
        Some(path) => crate::service::persistence::load_index_registry_at(path),
        None => crate::service::persistence::load_index_registry(),
    };
    let persisted: std::collections::HashMap<String, PersistedFacts> = loaded
        .unwrap_or_default()
        .into_iter()
        .map(|e| {
            (
                e.id,
                PersistedFacts {
                    repo_identity: e.repo_identity,
                    last_used_unix: e.last_queried_unix.max(e.last_indexed_unix),
                },
            )
        })
        .collect();
    handles
        .iter()
        .map(|h| {
            let id = h.id.0.clone();
            let facts = persisted.get(&id).cloned().unwrap_or_default();
            (id, facts)
        })
        .collect()
}

/// Normalise a caller-supplied `?repo_identity=` value to canonical form for
/// comparison (DOC-37). Unparseable values are trimmed and compared verbatim so
/// a typo filters to nothing rather than silently matching everything.
fn normalize_identity_filter(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        trusty_common::repo_identity::RepoIdentity::parse(trimmed)
            .map(|r| r.canonical())
            .unwrap_or_else(|| trimmed.to_string()),
    )
}

/// The body `GET /indexes` serves, without the transport (#6285 slice 2).
///
/// Why: `search.indexes.list` answers the same question over the socket, and
/// two implementations would let the flat / tree / details arms drift apart on
/// one transport without the other noticing. This is the ONE body; the RPC
/// registration returns it as the frame's `result`. The default flat format
/// stays byte-compatible so CLI, MCP and integrators see no breaking change;
/// `?format=tree` adds hierarchy (#404) and `?details=true` per-index disk
/// usage (#312).
/// What: `{ "indexes": ["id1", …] }` flat, an object array with hierarchy
/// fields for `format=tree`, or `[{id, size_bytes, …}]` for `details`. `async` since #6699 — the `?details=true` arm reads each
/// handle's stage snapshot and live vector count, both behind `RwLock`s.
/// Test: `list_indexes_flat_default_unchanged`, `list_indexes_tree_format_shape`,
/// `list_indexes_details_includes_size_bytes`;
/// `indexes_list_over_the_socket_matches_the_http_body` in
/// `service::rpc::reads::tests`.
pub(crate) async fn list_indexes_report(
    state: &Arc<SearchAppState>,
    params: &ListIndexesParams,
) -> serde_json::Value {
    let want_tree = params
        .format
        .as_deref()
        .map(|f| f == "tree")
        .unwrap_or(false);

    // DOC-37: an active `?repo_identity=` filter narrows every output format.
    let identity_filter = params
        .repo_identity
        .as_deref()
        .and_then(normalize_identity_filter);

    if want_tree {
        let mut handles = state.registry.list_handles();
        if let Some(target) = &identity_filter {
            let ids = resolve_identities(state, &handles);
            handles.retain(|h| ids.get(&h.id.0).cloned().flatten().as_ref() == Some(target));
        }
        let entries = crate::core::search::hierarchy::build_tree_entries(&state.registry, &handles);
        serde_json::json!({ "indexes": entries })
    } else if params.details {
        // Issue #312: return per-index disk usage alongside each id.
        // Issue #661: also include root_path so callers can derive the index
        // from the current project directory without N status round-trips.
        // DOC-37: also carry repo_identity so callers can group facets by repo.
        let handles = state.registry.list_handles();
        // #6424: one registry load now carries repo_identity AND last_used_unix.
        let facts = resolve_persisted_facts(state, &handles);
        let mut entries: Vec<IndexDetailEntry> = Vec::with_capacity(handles.len());
        for handle in handles {
            let row = facts.get(&handle.id.0).cloned().unwrap_or_default();
            let repo_identity = row.repo_identity;
            if let Some(target) = &identity_filter {
                if repo_identity.as_ref() != Some(target) {
                    continue;
                }
            }
            // #4706: sum both storage layouts — a colocated index kept its
            // bytes outside the global dir and so reported 0, not null.
            let (size_bytes, disk_last_indexed) =
                index_disk_and_mtime(&handle.id.0, &handle.root_path);
            // #6699: the walk already produced this mtime and this arm threw it
            // away, so the console paid a per-row `/status` call for it. Same
            // #878 preference the per-index endpoint applies.
            let last_indexed = handle
                .last_indexed_at
                .read()
                .await
                .clone()
                .or(disk_last_indexed);
            let root_path = handle.root_path.to_str().map(|s| s.to_string());
            // #6699: the roster showed a zero-vector index green because this
            // row carried no lane health at all. Two O(1) reads per index —
            // `Index::size()` on the wired store and a redb `table.len()` —
            // beside the directory walk `index_disk_and_mtime` above already
            // pays. No corpus scan.
            let vector_health = super::vector_health::vector_lane_health(&handle).await;
            entries.push(IndexDetailEntry {
                id: handle.id.0.clone(),
                root_path,
                size_bytes,
                repo_identity,
                last_used_unix: row.last_used_unix,
                last_indexed,
                vector_health,
            });
        }
        // #8727: also every parked registration the overlap check consults.
        let parked = super::root_overlap::parked_registrations(
            &state.registry.list_handles(),
            &state.cold_store.snapshot(),
            identity_filter.as_ref(),
        );
        super::root_overlap::with_parked(serde_json::json!({ "indexes": entries }), parked)
    } else if let Some(target) = &identity_filter {
        // Flat list, but scoped to one repo identity (DOC-37).
        let handles = state.registry.list_handles();
        let ids = resolve_identities(state, &handles);
        // #8727: this repo's parked rows only.
        let parked = super::root_overlap::parked_registrations(
            &handles,
            &state.cold_store.snapshot(),
            Some(target),
        );
        let indexes: Vec<String> = handles
            .into_iter()
            .filter(|h| ids.get(&h.id.0).cloned().flatten().as_ref() == Some(target))
            .map(|h| h.id.0.clone())
            .collect();
        super::root_overlap::with_parked(serde_json::json!({ "indexes": indexes }), parked)
    } else {
        let handles = state.registry.list_handles();
        let indexes: Vec<String> = handles.iter().map(|h| h.id.0.clone()).collect();
        // #8727: `indexes` stays the resident set; `parked` lists the rest.
        let parked =
            super::root_overlap::parked_registrations(&handles, &state.cold_store.snapshot(), None);
        super::root_overlap::with_parked(serde_json::json!({ "indexes": indexes }), parked)
    }
}

/// The body `POST /indexes` serves, without the transport (#6285 slice 4).
///
/// Why: `search.index.create` registers an index over the socket, and this is
/// the write whose failure arms matter most — every refusal below is a point
/// where the registration must NOT happen. One core is what stops the socket
/// registering an index the HTTP route would have refused, or reporting
/// `created: true` for a registration that did not land.
/// What: the whole `POST /indexes` body. A refusal keeps its HTTP
/// status beside its body, because that status is what
/// [`crate::service::rpc::error::rpc_error_from_http`] turns into the JSON-RPC
/// code.
/// Test: `create_over_the_socket_matches_the_http_body`,
/// `a_root_the_allowlist_has_not_approved_is_refused_and_registers_nothing` in
/// `crate::service::rpc::writes`;
/// `mcp_create_index_carries_the_fda_notice_for_an_external_root` (#12587).
pub(crate) async fn create_index_report(
    state: &Arc<SearchAppState>,
    mut req: CreateIndexRequest,
) -> Result<serde_json::Value, (axum::http::StatusCode, serde_json::Value)> {
    let id = IndexId::new(req.id.clone());
    // #8922: refused before anything is registered.
    super::index_config::reject_invalid_globs(req.exclude_globs.as_deref())?;
    // #11655: an out-of-range size cap is refused before anything registers.
    super::create_size_caps::reject_invalid(&req)?;
    // Issue #63: validate root_path is absolute and points at an existing
    // directory before registering. Previously the handler accepted any
    // `PathBuf` the client supplied, so a relative path (e.g. `claude-mpm`)
    // was silently resolved against the daemon's startup CWD by every
    // downstream walker / file reader — producing an index whose root
    // pointed at the wrong project on disk. Rejecting non-absolute or
    // non-directory paths up front gives the caller a clear error and
    // prevents the bleed described in #64.
    //
    // Issue (indexed-paths-mismatch): the validator also returns the
    // *canonical* (symlink-resolved) form. We replace `req.root_path` with
    // it so every downstream consumer — the persistence layer, the indexer's
    // root reference, `include_paths` joins, git-head probing, and the
    // registry handle — stores a single canonical identity for the project.
    // Without this, registering via `/Users/foo` when that's a symlink to
    // `/Volumes/Kemono/...` stored the symlink path and search queries from
    // the canonical mount returned zero hits.
    // Issue #829: validate_root_path is now async (uses tokio::fs::canonicalize
    // and tokio::fs::metadata to avoid blocking the executor thread).
    // #767: `validate_root_path` now also enforces the opt-in allowlist, so
    // this is the gate for every index created over HTTP, CLI, or MCP.
    let canonical_root = match validate_root_path(
        &req.root_path,
        req.allow_sensitive_path,
        &state.allowlist_paths,
    )
    .await
    {
        Ok(p) => p,
        Err(refusal) => return Err(refusal),
    };
    req.root_path = canonical_root;
    // #3049 round 3: hold this id's teardown-lock SHARED side across the whole
    // registration. `create_index` writes no existing index, but it registers a
    // SECOND GENERATION under the same id and therefore the same on-disk paths,
    // and the existence check below is the only thing that used to stand between
    // the two. `unregister_index` removes the hot registry entry partway through
    // its teardown, so a create landing in that window saw `None`, registered a
    // fresh handle, and started a reindex into a directory the delete was about
    // to `remove_dir_all`. Taking the lock here makes the check-and-register
    // atomic against teardown: the create parks until the delete finishes, then
    // re-reads a registry that tells the truth. Acquired BEFORE the embedder
    // readiness check further down so even a `503` answer is not issued about an
    // id whose fate is still being decided.
    let _teardown_guard = crate::service::reindex::acquire_index_teardown_read(&id).await;
    // #8499: held to the registry insert — per-id stores no longer collide in
    // redb, so this claim, not a failed corpus open, closes the #2336 race.
    // Taken before the id check below so a same-id racer sees the winner's
    // handle; it serializes only against the same id or an equal/nested root.
    let _create_claim = super::create_layout::claim_registration(&req.id, &req.root_path).await;
    // The id is already taken. Registration was ASYMMETRIC here: a request for a
    // registered TREE under a new id was refused (#2336, #3993), but a request
    // for a registered ID over a different tree was accepted with
    // `200 {created: false}` and the OLD tree kept serving every query. The
    // supplied `root_path` was canonicalized directly above and then never
    // compared to the registered one. An index identifies one directory tree, so
    // the two roots must name the same tree or this request has not been
    // satisfied.
    //
    // LIVE handles only. A COLD entry under this id at a different tree is the
    // recreate-after-move case #3993 round 3 decided deliberately: the stale
    // cold record is reaped and the id re-registers at the new tree, which is
    // how an index whose tree moved gets recreated at all. Nothing is serving
    // that tree, so there is no wrong answer to prevent — see
    // `create_index_reaps_stale_cold_entry_for_recreated_id`. A resident handle
    // IS serving, which is the whole difference.
    if let Some(registered) = state.registry.get(&id) {
        let registered_root = registered.root_path.clone();
        if !identifies_same_root(&registered_root, &req.root_path) {
            tracing::warn!(
                "create_index: refusing to re-register '{}' at {} — that id already \
                 identifies the tree at {}",
                req.id,
                req.root_path.display(),
                registered_root.display(),
            );
            return Err(root_path_mismatch_response(
                &id,
                &registered_root,
                &req.root_path,
            ));
        }
        // #8147: `colocated: false` never silently joins a colocated index.
        super::create_layout::refuse_layout_change(&req, Some(&*registered)).await?;
        // #7434: `roots` the index does not hold are refused, never dropped.
        super::indexes_roots::refuse_unapplied_roots(&req, &registered)?;
        let mut body = serde_json::json!({
            "id": req.id,
            "created": false,
            "reason": "already exists",
            // Reported so the caller can verify which tree it was joined to
            // rather than inferring success from a 2xx alone. Lossy for the
            // same reason as `root_path_mismatch_response` — serializing a raw
            // `Path` through `json!` panics on a non-UTF-8 path (#5827).
            "root_path": registered_root.display().to_string(),
        });
        // #11655: caps apply at registration; say so when these were ignored.
        super::create_size_caps::report_unapplied(&req, &registered, &mut body);
        // #12936: so do the extra extensions.
        super::create_extra_extensions::report_unapplied(&req, &registered, &mut body);
        // #12587: Full Disk Access is named only for an external root.
        crate::service::warm_boot::fda::attach_notice(&registered_root, &mut body);
        return Ok(body);
    }
    // Issue #2336: reject a second live index over the same canonical
    // root_path. Two registrations sharing one colocated root resolve to the
    // SAME on-disk redb corpus (`<root>/.trusty-search/index.redb`); redb is
    // single-open, so building this index's indexer would silently fail its
    // corpus open while this handler still returned `200 {"created": true}`
    // — recreating the #2305 double-registration hazard at runtime instead
    // of only at warm-boot. Checked before the (expensive) indexer build.
    //
    // Issue #3993 second round (adversarial BLOCK): also check
    // `state.cold_store` — a pre-existing but not-yet-restored cold entry's
    // root_path is just as claimed as a live handle's. Without this, a
    // `create_index` at a cold entry's root succeeded unchallenged with NO
    // race required (the cold entry just sat parked); the collision only
    // surfaced later, and on the wrong side, when the cold entry's first
    // query hit `restore_index_on_demand`'s live-handle check.
    //
    // #5827: read BELOW the id-already-registered early returns above, not
    // beside the teardown guard. `list_handles` Arc-clones every live handle
    // and `snapshot` deep-clones every cold `PersistedIndex` (tens to low
    // hundreds of entries), and an idempotent same-tree re-registration —
    // which every session launch performs — returns without reading either.
    // Reading them here also keeps the snapshot→use window as narrow as it
    // can be, which is what #2336/#3993 hardened.
    let handles = state.registry.list_handles();
    let cold_entries = state.cold_store.snapshot();
    if let Some(existing_id) =
        find_root_path_collision(&handles, &cold_entries, &req.root_path, Some(&id))
    {
        tracing::warn!(
            "create_index: refusing to register '{}' at {} — root_path already owned by \
             '{}' (issues #2336, #3993)",
            req.id,
            req.root_path.display(),
            existing_id,
        );
        return Err(root_path_collision_response(&existing_id, &req.root_path));
    }
    // #4289: the guard above is EXACT-match only. A candidate that sits inside
    // an existing index's root, or that encloses one, was accepted — and an
    // overlapping root is how #402 / #2178 let a reindex prune another index's
    // corpus. An unrunnable check is an error, never an implicit "no overlap".
    match super::root_overlap::find_root_overlap(&handles, &cold_entries, &req.root_path, Some(&id))
    {
        Ok(None) => {}
        Ok(Some(conflict)) => {
            tracing::warn!(
                "create_index: refusing to register '{}' at {} — that root overlaps \
                 index '{}' at {} (#4289)",
                req.id,
                req.root_path.display(),
                conflict.index_id,
                conflict.root_path.display(),
            );
            return Err(super::root_overlap::root_overlap_response(
                &conflict,
                &req.root_path,
            ));
        }
        Err(failure) => {
            tracing::warn!(
                "create_index: refusing to register '{}' — its root could not be \
                 checked against the registered roots: {} (#4289)",
                req.id,
                failure.reason,
            );
            return Err(super::root_overlap::overlap_check_failed_response(&failure));
        }
    }
    // #7434: create-time additional roots pass the add-roots gate; the
    // registration claims are held to the registry insert.
    let (additional_roots, _roots_claims) =
        super::indexes_roots::admit_create_roots(state, &id, &req).await?;
    // #8147: before the embedder check, so a warming embedder's `503` never
    // hides a layout `409` the caller cannot retry past.
    super::create_layout::refuse_layout_change(&req, None).await?;
    // Why (issue: 10s readiness timeout): the embedder may still be loading
    // when the daemon accepts its first request. Reject hybrid-index creation
    // with `503 Service Unavailable` so the caller (`trusty-search index`)
    // retries instead of producing a BM25-only index that will quietly miss
    // the vector lane forever.
    let Some(embedder) = state.current_embedder().await else {
        // Issue #121: distinguish "still warming up" from "init failed
        // permanently". When the background task has recorded an error,
        // surface it in the 503 so callers stop polling and operators see
        // a useful message in logs / dashboards.
        if let Some(err) = state.current_embedder_error() {
            return Err(embedder_error_response(&err));
        }
        return Err(embedder_initializing_response());
    };
    // Bug A fix: when an embedder is attached to the shared state, wire the
    // newly created indexer with both an `Embedder` and a `VectorStore` so
    // the HNSW lane actually contributes results. Previously every index
    // was BM25-only because `with_components` was never called, which is
    // why the benchmark observed `match_reason: "bm25"` for 100% of hits.
    //
    // Issue #85: if a previously-saved HNSW snapshot + chunks file exist for
    // this id, restore them so the daemon warm-boots without re-indexing.
    //
    // Fix #483/#485: use the entry-aware `build_indexer_from_entry` instead of
    // `build_indexer_with_persisted_state` (which hard-codes `colocated:
    // false`), so the corpus store follows the entry's layout (#8499 below).
    // #8438: every write path takes its layout from
    // `StorageLayout::for_entry(init_entry)`, carried on the indexer, so HNSW
    // and corpus writes follow the registry flag — never a probe of whether
    // `.trusty-search/` exists on disk.  Without the entry-aware builder the
    // writer used the app-data path while the loader used the colocated
    // path (because `indexes.toml` recorded `colocated = true`), producing 0
    // chunks and no corpus store after the first restart.  A missing corpus
    // store also causes `write_schema_version` to return
    // "cannot write schema_version: no durable corpus" (#485).
    // Issue #313 / #2984 (Phase 0 follow-up): compute `skip_kg` BEFORE
    // building `init_entry` (rather than at its historical spot further
    // down, alongside the other create-time flags) and set it on the entry
    // passed to `build_indexer_from_entry`. That builder synchronously
    // restores any previously-persisted corpus/graph for this `id` (issue
    // #85 warm-restore-on-create path) — if `skip_kg` weren't known until
    // after the indexer was already built, a `POST /indexes` with
    // `skip_kg=true` against an id that has a persisted symbol graph on
    // disk would still load it into memory during THIS call, defeating the
    // flag via the create/re-register door instead of the daemon-restart
    // door the Phase-0 fix closed. Setting it post-hoc on `indexer.skip_kg`
    // would be too late to prevent that already-synchronous load.
    let skip_kg: bool = req.skip_kg.unwrap_or_else(|| {
        let v = std::env::var("TRUSTY_NO_KG").unwrap_or_default();
        matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes")
    });
    // Issue #2984 Phase 1: mirrors `skip_kg` — no equivalent env-var default
    // (no `TRUSTY_NO_VECTOR`), so `None` on the wire simply maps to `false`.
    let skip_vector: bool = req.skip_vector.unwrap_or(false);
    // #8499: a new index lives in the data dir, outside the work tree —
    // `git clean -fdx` deletes ignored files too, so no `.gitignore` entry
    // protects an in-tree store, and editing the tracked `.gitignore` left an
    // uncommitted change that `reset --hard` reverted. An existing colocated
    // artifact is adopted and hides itself with its own `.gitignore`. A store
    // that would land in the repository is refused, never redirected. #8147:
    // `colocated: false` never adopts the in-repo corpus.
    let layout = super::create_layout::registration_layout(&req.id, &req.root_path, req.colocated)?;
    let colocated = layout == crate::service::storage_layout::StorageLayout::Colocated;
    // #8883: a create over an existing id (cold, or only in indexes.toml) keeps
    // its serve-only mark; the upsert below rewrites the whole record.
    let serve_only = crate::service::serve_only::prior_mark(state, &id);
    let init_entry = crate::service::persistence::PersistedIndex {
        id: req.id.clone(),
        root_path: req.root_path.clone(),
        additional_roots: additional_roots.clone(),
        colocated,
        skip_kg,
        skip_vector,
        ..Default::default()
    };
    // Issue #954: propagate HNSW alloc failure (OOM) as a 500 response
    // rather than a panic so the daemon continues serving other requests.
    let mut indexer =
        match crate::service::persistence_loader::build_indexer_from_entry(&init_entry, &embedder)
            .await
        {
            Ok(idx) => idx,
            Err(e) => {
                tracing::error!(
                    "create_index: HNSW allocator failed for '{}': {e} (closes #954)",
                    req.id
                );
                return Err((
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({
                        "error": format!("HNSW allocation failed (OOM): {e}")
                    }),
                ));
            }
        };
    // Issue #3748 slice B PR 1: wire the priority-lane pool so this newly
    // created index's query + catch-up embeds route through
    // Interactive/Background lanes instead of the raw embedder. Registers
    // the daemon's own slot so a boot-race window self-heals (PR #3784
    // review finding 1) instead of leaving this index poolless forever.
    indexer.set_embed_pool_source(Arc::clone(&state.embed_pool));

    // Issue #2336 defense-in-depth: the `find_root_path_collision` check
    // above is BEST-EFFORT ONLY — it is a check-then-act race (issue #2519
    // review, accepted as documented behavior rather than fixed with a
    // registration mutex): two concurrent `POST /indexes` calls for the same
    // root can both pass the guard before either has registered a handle.
    // `indexer.corpus_open_failed` is the GROUND TRUTH — redb's single-open
    // semantics mean at most one of the racing opens can ever succeed, so
    // this check catches every case the best-effort guard misses (the raced
    // collision above, or any unrelated open error) and must not be silently
    // registered as a healthy `200 {"created": true}` handle. Previously this
    // failure was swallowed: `indexer.corpus_open_failed` was set but never
    // checked here.
    if indexer.corpus_open_failed {
        // #8499: a store an earlier generation still holds is a retryable 503.
        return Err(super::create_layout::corpus_open_refusal(
            &req.id,
            &req.root_path,
            indexer.corpus_open_failure,
        ));
    }
    // #8777: a new, empty corpus is already current; unstamped, it migrated on
    // its first restart. A failed stamp only costs that migration, so it warns.
    if let Err(e) = crate::core::migration::stamp_new_index_schema(&indexer).await {
        tracing::warn!(index_id = %req.id, "create_index: schema stamp failed: {e:#}");
    }

    // Resolve repo-config filters (issue: trusty-search.yaml wiring). The
    // CLI sends `paths:` as relative strings; resolve them against `root_path`
    // here so the registry handle carries absolute subtrees ready for the
    // reindex walker. `domain_terms` is attached to the indexer so its
    // `classify_with_domain` lookup runs on every search without needing to
    // reach back into the handle.
    let include_paths: Vec<std::path::PathBuf> = req
        .include_paths
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.trim().is_empty() && p.trim() != ".")
        .map(|p| req.root_path.join(p.trim()))
        .collect();
    // #10532: explicit globs win; with none, the named profile (`std-v1` by
    // default) supplies the list, and its name and hash are stored.
    let resolved_profile =
        super::profile_apply::resolve_create(req.exclude_globs.as_deref(), req.profile.as_deref())?;
    let exclude_globs: Vec<String> = resolved_profile.globs.clone();
    let extensions: Vec<String> = req
        .extensions
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.trim_start_matches('.').to_string())
        .filter(|e| !e.is_empty())
        .collect();
    // #12936: opt-in extensions beyond the walker's built-in list.
    let extra_extensions =
        super::index_config::sanitize_extensions(req.extra_extensions.clone().unwrap_or_default());
    let domain_terms: Vec<String> = req.domain_terms.clone().unwrap_or_default();
    let path_filter: Vec<String> = req
        .path_filter
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect();
    indexer.set_domain_terms(domain_terms.clone());

    // Persist the registration so a daemon restart can re-register
    // automatically. Best-effort: a write failure is logged but doesn't fail
    // the request — the in-memory registry still has the index.
    // Issue #118: default `include_docs` is now `true` (was `false` through
    // v0.8.2). `mode=text` searches were silently empty because docs were
    // never indexed; the per-mode `is_allowed_for_mode` filter keeps
    // `mode=code` results clean even with docs in the index.
    let include_docs: bool = req.include_docs.unwrap_or(true);
    // Issue #100: honour `.gitignore` by default. `None` on the wire ⇒ `true`
    // so existing callers (CLI, MCP, integrators) get the fix automatically
    // without having to pass a new field.
    let respect_gitignore: bool = req.respect_gitignore.unwrap_or(true);
    // Symlink policy: `None` on the wire ⇒ `false` (do NOT follow). This is the
    // safe default for newly created indexes — a symlinked directory is a leaf,
    // so links escaping the root cannot bloat / corrupt the index. Existing
    // indexes keep following links via the persistence serde default; this
    // create-time `false` only governs new registrations.
    let follow_links: bool = req.follow_links.unwrap_or(false);
    // Issue #109, Phase 1: staged-pipeline opt-out. `None` on the wire ⇒
    // `false` (full pipeline) so existing callers see no behaviour change.
    let lexical_only: bool = req.lexical_only.unwrap_or(false);
    // Issue #313: KG-skip flag — computed earlier now (see the comment above
    // `init_entry`'s construction, issue #2984 Phase 0 follow-up) so
    // `build_indexer_from_entry` can honor it during THIS call, not just on
    // a later restart. `skip_kg` is already bound in scope here.
    // Issue #923: deferred-embedding mode. Default `true` — the fast-pass /
    // background-embed path. Callers opt out by passing `defer_embed: false`
    // to force synchronous full indexing. Has no effect on `lexical_only` indexes.
    let defer_embed: bool = req.defer_embed.unwrap_or(true);
    // Issue #1372: per-index indexing hygiene. `extra_skip_dirs` defaults to
    // the targeted data-export dir set when the caller omits it; an explicit
    // (possibly empty) list always wins. `data_file_max_bytes` is `Option<u64>`
    // on the wire; `None`/missing ⇒ the 64 KiB default. Both are resolved to
    // concrete values for the handle and persisted (the `Option` form) so the
    // value is discoverable and editable.
    let extra_skip_dirs: Vec<String> = req
        .extra_skip_dirs
        .clone()
        .unwrap_or_else(crate::service::walker::default_extra_skip_dirs);
    let data_file_max_bytes_opt: Option<u64> = req.data_file_max_bytes;
    let data_file_max_bytes: u64 =
        crate::service::persistence::resolve_data_file_max_bytes(data_file_max_bytes_opt);
    // Register the root in `roots.toml` so the startup scanner can find it on
    // the next daemon boot. #8499: the repository's `.gitignore` is never
    // edited; `colocated` was decided above.
    if let Err(e) = crate::service::roots_registry::upsert_root(req.root_path.clone()) {
        tracing::warn!("could not register root in roots.toml for {}: {e}", req.id);
    }
    // DOC-37 (issue #2611): derive the canonical repo identity from the
    // (already-canonical) root and store it alongside `id` so this index can
    // later be grouped/filtered with the other facets (live checkout, `.base`
    // clone, sibling worktrees) of the same repo. Best-effort — `None` for roots
    // with no git remote and no commits keeps the flat-index behaviour intact.
    let repo_identity =
        trusty_common::repo_identity::RepoIdentity::derive(&req.root_path).map(|r| r.canonical());
    if let Err(e) = crate::service::persistence::upsert_index_registry_entry(
        crate::service::persistence::PersistedIndex {
            id: req.id.clone(),
            root_path: req.root_path.clone(),
            additional_roots: additional_roots.clone(),
            include_paths: req.include_paths.clone().unwrap_or_default(),
            exclude_globs: exclude_globs.clone(),
            profile: Some(resolved_profile.name.clone()),
            profile_hash: Some(resolved_profile.hash.clone()),
            extensions: extensions.clone(),
            extra_extensions: extra_extensions.clone(),
            domain_terms: domain_terms.clone(),
            path_filter: path_filter.clone(),
            include_docs,
            respect_gitignore,
            follow_links,
            extra_skip_dirs: extra_skip_dirs.clone(),
            data_file_max_bytes: data_file_max_bytes_opt,
            source_file_max_bytes: req.source_file_max_bytes,
            office_file_max_bytes: req.office_file_max_bytes,
            lexical_only,
            skip_kg,
            skip_vector,
            defer_embed,
            colocated,
            // Issue #993: new indexes have no query/index history yet.
            last_queried_unix: None,
            last_indexed_unix: None,
            repo_identity: repo_identity.clone(),
            // #4095: a freshly-created index has an existing root by
            // construction, so no ambiguity clock is running.
            ambiguous_root_since_unix: None,
            // #4391: registration is not indexing — the corpus is empty until a
            // reindex runs, so claiming a HEAD SHA here would tell the next boot
            // this index is current when nothing has been walked. `finish_reindex`
            // writes the first genuine stamp.
            indexed_head_sha: None,
            // #4390: no deferred-embed pass has been queued for a new index.
            deferred_embed_pending: false,
            serve_only,
        },
    ) {
        tracing::warn!("could not persist index registry for {}: {e}", req.id);
    }

    // Issue #75: capture the current git HEAD SHA at registration; the search
    // response uses it to flag stale results when the working tree advances.
    let indexed_head_sha = crate::core::git::head_sha(&req.root_path);
    // Issue #4110: derive the stage state from what `build_indexer_from_entry`
    // ACTUALLY restored, instead of asserting `Pending` and ignoring the
    // outcome.
    //
    // Why: `POST /indexes` doubles as the "adopt an existing colocated corpus"
    // door — the builder above synchronously restores the redb corpus, the
    // HNSW snapshot and the symbol graph for `id` (the issue #85
    // warm-restore-on-create path). Hardcoding `pending()` threw that result
    // away, so a fully-intact index came up advertising no semantic lane:
    // `search_capabilities` is computed from `stages`, so semantic search
    // hard-errored with "requires Stage 2 (embeddings), which is not yet
    // ready" and `search_all` silently degraded to BM25-only — every hit
    // reporting `match_reason="bm25"`, indistinguishable from a genuinely dead
    // vector lane. Only a daemon restart cleared it, because the warm-boot
    // path (`commands/start_restore.rs`) already classified correctly.
    // What: reuse `derive_warm_boot_stages` — the same pure classifier
    // warm-boot and lazy-restore use — over the same signals read the same
    // way, so registration and warm-boot can no longer disagree about an
    // identical on-disk state. The `skip_*` / `lexical_only` config gates are
    // honoured inside the classifier (config intent wins over on-disk state),
    // so the pre-marking this replaces is preserved. `corpus_open_failed` is
    // read rather than hardcoded `false` so the classifier's input contract is
    // satisfied honestly — but note this is safe ONLY because the #2336 check
    // above already 500s on that flag, so it is always `false` by the time we
    // get here. It is NOT defensive: if that guard were moved or removed, the
    // classifier's rule 1 would return lexical `Failed`, and the
    // `restore_chunk_count == 0` override below would immediately clobber it
    // back to `Pending` (a failed open reports 0 chunks), reporting a broken
    // index as a healthy brand-new one. Moving that guard requires teaching
    // the override to exempt `corpus_open_failed`.
    // A genuinely brand-new index restores nothing: `chunk_count == 0` and no
    // snapshot ⇒ semantic/graph `Pending` exactly as before.
    let restore_chunk_count = indexer
        .corpus_store()
        .and_then(|c| c.chunk_count().ok())
        .unwrap_or(0);
    // Issue #2922: file existence alone is not proof the snapshot loaded —
    // `hnsw_load_failed` catches the truncated/corrupt case that would
    // otherwise report `semantic: ready` over an empty in-memory store.
    let restore_hnsw_ready = !indexer.hnsw_load_failed
        && crate::service::persistence::hnsw_path_for_entry(&init_entry)
            .map(|p| crate::service::persistence::has_persisted_hnsw(&p))
            .unwrap_or(false);
    let restore_graph_nodes = indexer.snapshot_symbol_graph().await.node_count();
    let mut stages = crate::service::warm_boot::derive_warm_boot_stages(
        crate::service::warm_boot::WarmBootInputs {
            chunk_count: restore_chunk_count,
            hnsw_snapshot_ready: restore_hnsw_ready,
            graph_node_count: restore_graph_nodes,
            lexical_only,
            skip_kg,
            skip_vector,
            corpus_open_failure: indexer.corpus_open_failure,
        },
    );
    // The one deliberate divergence from warm-boot's classification. With no
    // corpus restored, `derive_warm_boot_stages` calls lexical `InProgress`
    // ("registered, empty, a catch-up will populate it") — right for a
    // restart, wrong here: at registration nothing has started yet.
    // `IndexStages::lifecycle_status` maps `InProgress` → "walking" and
    // `Pending` → "created", so adopting it verbatim would make every
    // brand-new index report "walking" before its first walk ever ran. Only
    // the lexical stage is corrected; semantic/graph already agree (nothing
    // restored ⇒ `Pending`), which is what keeps a failed/absent restore
    // reporting `Pending` rather than a false-ready.
    if restore_chunk_count == 0 {
        stages.lexical = crate::core::registry::StageState::pending();
    }
    // #8134: vectors restored over an empty corpus are not a ready lane.
    let restore_vectors = indexer.vector_count().await.unwrap_or(0);
    crate::service::warm_boot::fail_semantic_over_empty_corpus(
        &mut stages,
        restore_chunk_count,
        restore_vectors,
    );
    tracing::info!(
        "create_index: '{}' registered — restored chunks={} hnsw_snapshot={} graph_nodes={} \
         lexical_only={} skip_kg={} skip_vector={} → stages(lexical={:?}, semantic={:?}, \
         graph={:?}) (issue #4110)",
        req.id,
        restore_chunk_count,
        restore_hnsw_ready,
        restore_graph_nodes,
        lexical_only,
        skip_kg,
        skip_vector,
        stages.lexical.status,
        stages.semantic.status,
        stages.graph.status,
    );
    let handle = IndexHandle {
        id: id.clone(),
        indexer: Arc::new(tokio::sync::RwLock::new(indexer)),
        root_path: req.root_path,
        additional_roots,
        include_paths,
        exclude_globs,
        extensions,
        extra_extensions,
        domain_terms,
        include_docs,
        respect_gitignore,
        follow_links,
        extra_skip_dirs,
        data_file_max_bytes,
        path_filter,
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
        size_caps: crate::service::size_caps::FileSizeCaps::resolve(
            req.source_file_max_bytes,
            req.office_file_max_bytes,
        ),
    };
    // Issue #3995 round 5 (CRITICAL): snapshot whatever cold-store entry is
    // parked under `id` right now, BEFORE registering the fresh handle below.
    // This is the "expected" half of the identity guard — see the
    // `mark_loaded_if` call after `register` for why an unguarded reap here
    // was proven (round 5 review) to sometimes delete a DIFFERENT writer's
    // (a concurrent residency-sweep park's) freshly-and-legitimately-inserted
    // cold entry instead of this id's own stale leftover.
    let cold_entry_before_register = state.cold_store.entry_token(&id);
    // #5827: capture the parked root alongside the identity token, because the
    // reap below is the one path that re-binds an id to a different tree
    // WITHOUT a 409. The mismatch guard above catches only a LIVE handle; an id
    // whose sole claim is a cold record is reaped and re-registered at the new
    // root by design (#3993 round 3's recreate-after-move path), and until now
    // it left no signal at all. `entry_token` returns an opaque `Arc<()>`, so
    // the root has to be read separately.
    let cold_root_before_register = state.cold_store.get_persisted(&id).map(|p| p.root_path);
    let registered = state.registry.register(handle);
    // Issue #3993 review round 3 (HIGH): `id` is now live at `req.root_path`
    // (which may be a BRAND NEW root, distinct from wherever `id` was last
    // parked cold — see the id-already-exists early return above, which only
    // catches an id that is currently LIVE, not one sitting cold). Without
    // this call, a stale `state.cold_store` record left over from before
    // `id` was (re)created here keeps claiming its old root_path forever:
    // `find_root_path_collision` would go on treating that old root as owned
    // by `id` even though nothing live or cold genuinely depends on it any
    // more, permanently blocking any OTHER id from ever registering there —
    // an availability regression discovered in the exact PR meant to make
    // registration safer. `mark_loaded_if` keys strictly off `IndexId`, so
    // this can only ever clear the record for the id just registered, never a
    // record that merely happens to share a root_path with someone else —
    // reaping by id, not by root, is what keeps this safe against the
    // inverse risk (deleting a cold record that still legitimately owns its
    // root). No-op when `id` had no cold record, which is the common case for
    // a genuinely brand-new id — mirrors the cleanup `get_or_load_index`
    // already performs after a normal cold→live promotion
    // (`lazy_loader/loader.rs`), just reached via the create-index door
    // instead.
    //
    // Issue #3995 round 5 (CRITICAL): unlike round 3's original `mark_loaded`
    // call, this is now identity-guarded against `cold_entry_before_register`
    // — it only removes the entry that was ALREADY there before this
    // handler's own `register` call above, never a fresh entry a concurrent
    // residency-sweep park may have inserted in the window between the
    // snapshot and here (see `ColdIndexStore::mark_loaded_if` and
    // `cold_park_index`'s "Concurrent-write guard" doc for the full race).
    state
        .cold_store
        .mark_loaded_if(&id, cold_entry_before_register);
    // #5827: the tree changed under a reused id and no 409 was raised, because
    // the record backing the old tree was cold rather than resident. That is
    // deliberate — nothing was serving the old tree, so there is no wrong
    // answer to prevent — but it is also the one case the mismatch guard does
    // not cover, so say so rather than leave it silent. Naming both roots is
    // what makes a wrongly-recreated index diagnosable after the fact.
    if let Some(cold_root) =
        cold_root_before_register.filter(|old| !identifies_same_root(old, &registered.root_path))
    {
        tracing::warn!(
            "create_index: '{}' was parked cold at {} and is now registered at {} — the id \
             was re-bound to a different tree (no live handle was serving the old root, so \
             this is the #3993 recreate-after-move path, not a refusal)",
            req.id,
            cold_root.display(),
            registered.root_path.display(),
        );
    }
    // Issue #1621 (epic #1619 WI-2): start the filesystem watcher for the
    // freshly-registered index so saves trigger incremental indexing without a
    // manual reindex. No-op when disabled (`TRUSTY_DISABLE_WATCHER=1`) or when
    // an entry already exists. Driven off the registered handle, so this is
    // inherently scoped to the opt-in allowlist (no handle ⇒ no watcher).
    state.watcher_manager.spawn_for_index(&registered).await;
    // Issue #41 Phase 1: refresh the index-count gauge so /metrics reflects
    // the registry size without a separate poll.
    crate::service::metrics::set_index_count(state.registry.list().len());
    // Push event so connected dashboards refresh their index list without a
    // page reload (mirrors the trusty-memory `palace_created` pattern).
    state.emit(DaemonEvent::IndexRegistered { id: req.id.clone() });
    let mut body = serde_json::json!({
        "id": req.id,
        "created": true,
        // DOC-37: echo the derived identity so a caller registering an index
        // learns its repo grouping key without a follow-up list round-trip.
        "repo_identity": repo_identity,
        // #10532: the resolved exclude profile, `name@hash`.
        "profile": resolved_profile.label(),
    });
    // #12587 AC3: a root on an external or network volume carries the one
    // conditional Full Disk Access notice; a local root carries none.
    crate::service::warm_boot::fda::attach_notice(&registered.root_path, &mut body);
    Ok(body)
}
