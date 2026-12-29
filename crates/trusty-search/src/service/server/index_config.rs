//! Per-index hygiene-config inspector + updater (issue #1372), extended in
//! issue #2984 Phase 1 with the runtime KG/vector component soft-toggle.
//!
//! Why: indexing hygiene (which directories to skip, the data-file size cap,
//! the extension allow-list, gitignore handling, doc inclusion) used to be
//! hardcoded constants. The product decision for #1372 is that these are
//! per-index config defaults that an operator can read and override at runtime
//! (and, in a follow-up, edit from the dashboard). These two handlers are the
//! daemon-side read/update surface: `GET /indexes/:id/config` returns the
//! current hygiene config + component state; `PATCH /indexes/:id/config`
//! updates the in-memory handle AND persists to `indexes.toml`. Hygiene edits
//! don't auto-trigger a reindex — the PATCH response carries
//! `reindex_required: true` so the caller knows the change takes effect on the
//! next reindex. The exception is a PATCH that releases a held index (#9059),
//! which starts a catch-up reindex itself. Component toggles (`kg`/`vector`) are different: turning a
//! component OFF is instantaneous (soft-disable); turning one ON spawns a
//! background catch-up job (issue #2984 Phase 1, see `super::components`).
//!
//! What: the transport-free cores `index_config_report` (GET) /
//! `patch_index_config_report` (PATCH)
//! — which `service::rpc` serves as `search.index.config.get` and
//! `search.index.config.set` (#6285 slices 2 and 5.5) — and the serde
//! request/response types. The component-toggle decision logic and catch-up
//! spawn live in the sibling `components` module to keep this file under the
//! 500-SLOC production cap.
//!
//! Test: `service::server::tests_index_config`, `service::server::tests_components`;
//! the socket halves in `service::rpc::admin`'s `admin_tests.rs`.

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::core::registry::{IndexHandle, IndexId};

use super::components;
use super::state::{DaemonEvent, SearchAppState};

/// JSON shape returned by `GET /indexes/:id/config` and accepted (all fields
/// optional) by `PATCH /indexes/:id/config`.
///
/// Why: a single typed struct keeps the read and update wire formats in sync —
/// the GET serialises every field; the PATCH deserialises the same names with
/// `Option` so a partial update only touches the fields the caller sends.
/// What: the per-index hygiene knobs. `extra_skip_dirs` / `extensions` /
/// `exclude_globs` are arrays; `data_file_max_bytes` is the resolved concrete
/// cap (bytes); the three booleans mirror the walker / staged-pipeline flags.
/// Test: `get_then_patch_then_get_round_trips` in
/// `service::server::tests_index_config`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IndexConfigView {
    /// Extra directory basenames pruned on top of the built-in `SKIP_DIRS`.
    pub extra_skip_dirs: Vec<String>,
    /// Tighter size cap (bytes) applied only to data-ish extensions
    /// (json/xml/txt/log). The resolved concrete value (never null on read).
    pub data_file_max_bytes: u64,
    /// Extension allow-list (without leading dot). Empty = all supported.
    pub extensions: Vec<String>,
    /// Glob patterns excluded on top of the built-in ignores.
    pub exclude_globs: Vec<String>,
    /// #8922: the `exclude_globs` entries that do not parse. Only a glob
    /// persisted before entry validation can land here. #9059: non-empty means
    /// the index is held — it indexes nothing until a PATCH fixes them.
    #[serde(default)]
    pub invalid_exclude_globs: Vec<String>,
    /// #10739: the subtrees the index is narrowed to, relative to its root
    /// (`.` for the root itself). Empty = the whole root. Reported so a caller
    /// can prove from this reply alone which paths the binding admits.
    #[serde(default)]
    pub include_paths: Vec<String>,
    /// #10739: the issue #111 immediate-subdirectory glob filter. Empty = off.
    #[serde(default)]
    pub path_filter: Vec<String>,
    /// Whether prose docs (`*.md`, CHANGELOG, …) are indexed.
    pub include_docs: bool,
    /// Whether the walk honours `.gitignore` / `.ignore` / `.rgignore`.
    pub respect_gitignore: bool,
    /// Whether the KG (symbol graph) component is enabled (issue #2984
    /// Phase 1). `!handle.skip_kg`.
    pub kg: bool,
    /// Whether the vector/semantic component is enabled (issue #2984
    /// Phase 1). `!handle.skip_vector`.
    pub vector: bool,
}

impl IndexConfigView {
    /// Build the view from a live handle.
    ///
    /// Why: both GET and the PATCH echo-back need the same projection of the
    /// handle's hygiene + component fields.
    /// What: clones the relevant handle fields into the wire struct.
    /// Test: `get_returns_current_config` in `tests_index_config`,
    /// `config_get_reports_include_paths_and_path_filter`.
    fn from_handle(handle: &IndexHandle) -> Self {
        Self {
            extra_skip_dirs: handle.extra_skip_dirs.clone(),
            data_file_max_bytes: handle.data_file_max_bytes,
            extensions: handle.extensions.clone(),
            exclude_globs: handle.exclude_globs.clone(),
            invalid_exclude_globs: crate::core::repo_config::invalid_exclude_globs(
                &handle.exclude_globs,
            ),
            include_paths: relative_include_paths(handle),
            path_filter: handle.path_filter.clone(),
            include_docs: handle.include_docs,
            respect_gitignore: handle.respect_gitignore,
            kg: !handle.skip_kg,
            vector: !handle.skip_vector,
        }
    }
}

/// Partial-update body for `PATCH /indexes/:id/config`. Every field is optional;
/// only the fields present in the request are applied.
///
/// Why: a partial PATCH lets the dashboard send just the field the user edited
/// without having to round-trip the whole config first.
/// What: each field maps to one `IndexConfigView` field. `data_file_max_bytes`
/// of `Some(0)` is rejected as invalid (a zero cap would skip every data file).
/// Test: `patch_updates_only_supplied_fields`, `patch_rejects_zero_cap`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchIndexConfigRequest {
    #[serde(default)]
    pub extra_skip_dirs: Option<Vec<String>>,
    #[serde(default)]
    pub data_file_max_bytes: Option<u64>,
    #[serde(default)]
    pub extensions: Option<Vec<String>>,
    #[serde(default)]
    pub exclude_globs: Option<Vec<String>>,
    /// #10532: apply a named exclude profile (`std-v1`) as the whole list.
    /// Refused together with `exclude_globs`. Files the new list excludes are
    /// removed from the index in place; nothing is rebuilt.
    #[serde(default)]
    pub profile: Option<String>,
    /// #10739: replace the subtree allowlist, root-relative. `Some([])` clears
    /// it, so the whole root is admitted again. Files the new list refuses are
    /// removed in place; files it newly admits are indexed by the next reindex
    /// (or a watcher event for that file), never by this PATCH.
    #[serde(default)]
    pub include_paths: Option<Vec<String>>,
    #[serde(default)]
    pub include_docs: Option<bool>,
    #[serde(default)]
    pub respect_gitignore: Option<bool>,
    /// Runtime KG soft-toggle (issue #2984 Phase 1). `Some(true)` enables
    /// (triggering a background catch-up if currently disabled); `Some(false)`
    /// soft-disables (in-memory graph dropped, on-disk KG tables untouched).
    /// `None` leaves the current state unchanged.
    #[serde(default)]
    pub kg: Option<bool>,
    /// Runtime vector/semantic soft-toggle (issue #2984 Phase 1). `Some(true)`
    /// enables (triggering a background embedding catch-up if currently
    /// disabled); `Some(false)` soft-disables (embedder/HNSW no longer used
    /// for new content; the on-disk `hnsw.usearch` snapshot is untouched).
    /// `None` leaves the current state unchanged.
    #[serde(default)]
    pub vector: Option<bool>,
    /// #12936: read only to refuse it — the list is set at registration
    /// (`create_extra_extensions::reject_patch`), never silently dropped.
    #[serde(default)]
    pub extra_extensions: Option<serde_json::Value>,
}

/// The view `GET /indexes/{id}/config` serves, without the transport
/// (#6285 slice 2).
///
/// Why: `search.index.config.get` reads the same hygiene knobs over the socket,
/// and a second projection of the handle would drift from the PATCH echo-back
/// that shares [`IndexConfigView`].
/// What: the handle lookup plus [`IndexConfigView::from_handle`]. Returns the
/// typed view rather than a `Value` so both transports serialise one struct.
/// Test: `get_returns_current_config`, `get_unknown_index_404`,
/// `index_config_over_the_socket_matches_the_http_body`.
pub(crate) fn index_config_report(
    state: &Arc<SearchAppState>,
    id: &str,
) -> Result<IndexConfigView, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    let Some(handle) = state.registry.get(&index_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            // Byte-identical to the body this route already served — this slice
            // moves the read onto the socket and changes no HTTP response.
            serde_json::json!({ "error": format!("unknown index '{}'", index_id.0) }),
        ));
    };
    Ok(IndexConfigView::from_handle(&handle))
}

/// Refuse an `exclude_globs` list holding a pattern that does not parse (#8922).
///
/// Why: at runtime such a glob is skipped, so accepting it would index what it
/// was written to exclude. `POST /indexes` and this PATCH share it.
/// What: `400 invalid_exclude_glob` naming the pattern; `None` passes.
/// Test: `create_and_patch_reject_an_invalid_exclude_glob`.
pub(crate) fn reject_invalid_globs(
    globs: Option<&[String]>,
) -> Result<(), (StatusCode, serde_json::Value)> {
    let Some(globs) = globs else { return Ok(()) };
    crate::core::repo_config::validate_exclude_globs(globs).map_err(|message| {
        (
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": "invalid_exclude_glob", "message": message }),
        )
    })
}

/// The update `PATCH /indexes/{id}/config` applies, without the transport
/// (#6285 slice 5.5).
///
/// Why: `search.index.config.set` is the socket's most consequential write —
/// it re-registers the handle, rewrites the `indexes.toml` row, and can start a
/// background component catch-up. Every one of those steps has a guard that a
/// second implementation would have to restate: the zero-cap rejection, the
/// per-index mutual-exclusion permit taken BEFORE any mutation (#2984 Phase 1
/// CRITICAL finding 2), the #3049 teardown read-guard, and the 500 that refuses
/// to claim success when the persist failed. This is the one body both
/// transports run, so none of them can be skipped by dialling the socket.
///
/// # Errors
///
/// `400` for a zero `data_file_max_bytes`, `404` for an unknown index, `409`
/// when this index already has a reindex or catch-up running, and `500` when the
/// change applied in memory but could not be persisted — the same four the route
/// answered before this extraction. The 500 body also carries `components`: a
/// catch-up the PATCH asked for starts even when the persist fails, because the
/// in-memory config it serves is live (#8148 review).
///
/// Hygiene fields do not auto-reindex: the body's `reindex_required: true`
/// tells the caller a reindex is needed for the new filters to reach files
/// already indexed. `kg`/`vector` toggle the components at runtime (#2984
/// Phase 1): off is instantaneous, on spawns a catch-up (`catch_up_started`),
/// and a PATCH that releases a held index starts a catch-up reindex (#9059).
/// #10739: `include_paths` reconciles like `exclude_globs` (#10532): files the
/// new list refuses are purged in place; newly admitted files wait for the
/// next reindex.
///
/// Test: `config_set_clears_include_paths_and_refused_paths_become_admissible`,
/// `setting_include_paths_purges_newly_refused_files`,
/// `a_valid_patch_catches_up_what_the_hold_refused`,
/// `patch_updates_only_supplied_fields`, `patch_rejects_zero_cap`,
/// `a_config_patch_naming_extra_extensions_is_refused` (#12936),
/// `patch_persists_to_toml`, `patch_persist_failure_returns_500`,
/// `patch_unknown_index_404` (hygiene); `service::server::tests_components`
/// for the component-toggle paths;
/// `index_config_set_over_the_socket_matches_the_http_body`,
/// `service::server::tests_8148::a_persist_failure_still_runs_the_rearm_and_a_retry_succeeds`,
/// `a_zero_data_cap_is_refused_and_changes_no_config_on_either_transport`,
/// `a_config_set_against_an_unknown_index_is_refused_and_registers_nothing`.
pub(crate) async fn patch_index_config_report(
    state: &Arc<SearchAppState>,
    id: &str,
    req: PatchIndexConfigRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let index_id = IndexId::new(id);
    // #12936: refused before anything mutates; see `reject_patch`.
    super::create_extra_extensions::reject_patch(req.extra_extensions.as_ref())?;
    reject_invalid_globs(req.exclude_globs.as_deref())?;
    // #10532: resolved before anything mutates, so a refusal changes nothing.
    let sanitized_globs = req.exclude_globs.clone().map(sanitize_dirs);
    let stamp =
        super::profile_apply::resolve_patch(sanitized_globs.as_deref(), req.profile.as_deref())?;

    // Validate: a zero (or absurd) data cap would prune every data file.
    if matches!(req.data_file_max_bytes, Some(0)) {
        return Err((
            StatusCode::BAD_REQUEST,
            serde_json::json!({
                "error": "data_file_max_bytes must be greater than zero"
            }),
        ));
    }

    let Some(existing) = state.registry.get(&index_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            serde_json::json!({ "error": format!("unknown index '{}'", index_id.0) }),
        ));
    };
    // #10739: resolved before anything mutates, so a refusal changes nothing.
    let new_include_paths = req
        .include_paths
        .as_deref()
        .map(|paths| resolve_include_paths(&existing.root_path, paths))
        .transpose()?;

    // #3049 round 3: hold this id's teardown-lock SHARED side across the whole
    // PATCH, then hand it to the catch-up task exactly as `permit` is handed
    // over. Round 2's writer table claimed this path took the read side and it
    // did not: round 1 quiesced on `index_semaphore`, which this handler DOES
    // hold, so moving quiescence onto the teardown lock silently un-guarded both
    // the `indexes.toml` upsert below (which would otherwise resurrect an entry a
    // concurrent delete had just removed) and the catch-up's corpus writes.
    let teardown_guard = crate::service::reindex::acquire_index_teardown_read(&index_id).await;
    // #9059: a PATCH that releases a hold starts a catch-up reindex below.
    let was_held = crate::service::exclude_hold::hold(&existing).is_some();

    // Issue #2984 Phase 1 CRITICAL finding 2: resolve the component
    // transition and, if it needs a catch-up, acquire THIS index's
    // per-index mutual-exclusion semaphore BEFORE mutating any state — a
    // busy permit returns 409 with nothing half-applied. This is scoped
    // per-`IndexId` (not the process-global `background_reindex_semaphore`,
    // which throttles unrelated indexes' background embeds and must never
    // gate an unrelated index's toggle) and is the SAME semaphore
    // `runner::run_reindex` and `defer_embed::spawn_deferred_embed_pass`
    // acquire for this index, so a genuinely concurrent reindex on the SAME
    // index also correctly conflicts here.
    let transition = components::resolve_component_toggle(
        req.kg,
        req.vector,
        existing.skip_kg,
        existing.skip_vector,
    );
    // #8148: an explicit `vector: true` against an ALREADY-enabled lane whose
    // semantic stage never got built is the embed-only trigger. It is queued on
    // the deferred-embed queue (see `components::spawn_semantic_rearm`), not
    // run as a component catch-up, so it waits for the background permit.
    let semantic_status = existing.stages.read().await.semantic.status;
    let mut rearm =
        components::should_rearm_vector_catch_up(&transition, req.vector, semantic_status);
    // The per-index permit is still the 409 guard for a re-arm: a reindex in
    // flight on this index answers 409 exactly as for a toggle.
    // #10532: a changed exclude list takes the permit too, so a reindex walking
    // with the old globs cannot re-add the files the purge below removes.
    // #10739: so does a changed include_paths list, for the same reason.
    let reconcile = stamp.is_some() || new_include_paths.is_some();
    let permit = if transition.needs_catch_up() || rearm || reconcile {
        match crate::service::reindex::index_semaphore(&index_id).try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                return Err((
                    StatusCode::CONFLICT,
                    serde_json::json!({
                        "error": format!(
                            "a reindex or component catch-up is already in progress for \
                             index '{}' — retry once it completes",
                            index_id.0,
                        ),
                        "index_id": index_id.0,
                    }),
                ));
            }
        }
    } else {
        None
    };

    // Merge: start from the current handle values, overlay the supplied
    // fields.
    let extra_skip_dirs = req
        .extra_skip_dirs
        .map(sanitize_dirs)
        .unwrap_or_else(|| existing.extra_skip_dirs.clone());
    let data_file_max_bytes = req
        .data_file_max_bytes
        .unwrap_or(existing.data_file_max_bytes);
    let extensions = req
        .extensions
        .map(sanitize_extensions)
        .unwrap_or_else(|| existing.extensions.clone());
    let exclude_globs = stamp
        .as_ref()
        .map(|s| s.globs.clone())
        .unwrap_or_else(|| existing.exclude_globs.clone());
    let include_docs = req.include_docs.unwrap_or(existing.include_docs);
    let respect_gitignore = req.respect_gitignore.unwrap_or(existing.respect_gitignore);

    // Apply the immediate (synchronous) half of the component transition:
    // flip the shared `stages` Arc and, on a KG turn-off, drop the in-memory
    // symbol graph. Safe to do before the handle rebuild below — `stages` and
    // `indexer` are the same `Arc`s the rebuilt handle will carry.
    components::apply_component_transition(&existing, &transition).await;

    // Rebuild the handle, preserving the live indexer + all Arc-shared state
    // (stages, context, SHA, …). Mirrors the reindex/relocate rebuild pattern.
    let new_handle = IndexHandle {
        id: index_id.clone(),
        indexer: Arc::clone(&existing.indexer),
        root_path: existing.root_path.clone(),
        // #7434: a config PATCH does not touch the root table.
        additional_roots: existing.additional_roots.clone(),
        // #10739: config.set can now replace or clear the allowlist.
        include_paths: new_include_paths
            .clone()
            .unwrap_or_else(|| existing.include_paths.clone()),
        exclude_globs,
        extensions,
        extra_extensions: existing.extra_extensions.clone(),
        domain_terms: existing.domain_terms.clone(),
        include_docs,
        respect_gitignore,
        // The symlink policy is a create-time setting, not part of the
        // hygiene PATCH surface; preserve the existing value across the
        // rebuild so an unrelated config edit never flips it.
        follow_links: existing.follow_links,
        extra_skip_dirs,
        data_file_max_bytes,
        path_filter: existing.path_filter.clone(),
        context_embedding: Arc::clone(&existing.context_embedding),
        context_summary: Arc::clone(&existing.context_summary),
        indexed_head_sha: Arc::clone(&existing.indexed_head_sha),
        last_indexed_at: Arc::clone(&existing.last_indexed_at),
        lexical_only: existing.lexical_only,
        skip_kg: transition.new_skip_kg,
        skip_vector: transition.new_skip_vector,
        // #8883: a config edit never lifts or sets the serve-only mark.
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

    // Snapshot the owned fields we need for persistence + the response view.
    let view = IndexConfigView::from_handle(&new_handle);
    let root_path = new_handle.root_path.clone();

    // Apply the in-memory change (shard write-lock).
    let registered = state.registry.register(new_handle);

    // #8148: claim the stage (check-and-set) so a concurrent PATCH that also
    // saw `Pending` cannot queue a second pass.
    if rearm {
        rearm = components::claim_semantic_rearm(&registered).await;
        if rearm {
            tracing::info!(
                "patch_index_config[{}]: vector lane already enabled but semantic is {:?} — \
                 queueing the embed catch-up over the existing corpus (issue #8148)",
                index_id.0,
                semantic_status,
            );
        }
    }

    // Persist: load the existing entry (to preserve fields the handle doesn't
    // carry — colocated, LRU timestamps), overlay the hygiene + component
    // fields, upsert. A failure here means the in-memory change took but
    // `indexes.toml` did not — surface it as 500 so the caller does NOT
    // report success and revert on the next daemon restart (review #1372).
    let persisted = persist_hygiene_update(
        &index_id.0,
        &root_path,
        &view.extra_skip_dirs,
        view.data_file_max_bytes,
        &view.extensions,
        &view.exclude_globs,
        new_include_paths
            .as_ref()
            .map(|_| view.include_paths.as_slice()),
        view.include_docs,
        view.respect_gitignore,
        transition.new_skip_kg,
        transition.new_skip_vector,
        existing.serve_only,
        stamp.as_ref(),
    );

    // #10532: files the new globs exclude leave the index now, through the batch removal; no reindex runs. Before the
    // catch-up below, which takes over the teardown guard.
    // Whenever the request names the list, not only when it changed: the new
    // globs are already stored, so a retry after a failed purge sees no change.
    // #10739: a named include_paths list purges the files outside it the same way.
    let mut include_skip: Option<String> = None;
    let purge = if reconcile {
        let roots = (new_include_paths.is_some() && !registered.include_paths.is_empty())
            .then(|| crate::service::index_admission::configured_roots(&registered))
            .transpose();
        // #10739: an unresolvable include root skips include-list pruning
        // entirely; the reply reports the skip and nothing is deleted for it.
        let roots = match roots {
            Ok(roots) => roots,
            Err(err) => {
                include_skip = Some(err.to_string());
                None
            }
        };
        Some(
            super::profile_apply::purge_newly_excluded(
                &registered,
                &index_id,
                &view.exclude_globs,
                roots.as_deref(),
            )
            .await,
        )
    } else {
        None
    };
    let include_named = new_include_paths.is_some();

    // Issue #2984 Phase 1: spawn the background catch-up. `permit` (held since
    // the semaphore acquisition above) moves into the task and is released
    // when it finishes. #8148 review: this runs whether or not the persist
    // succeeded. The in-memory config is live either way and the stage is
    // already `InProgress`; a 500 that spawned nothing left the stage
    // `InProgress` forever, and every retry was refused as "already running".
    let catch_up_started = transition.needs_catch_up() || rearm;
    // #9059: work refused while held is caught up once the hold lifts. The
    // reindex waits on this index's permit, so it queues behind a component
    // catch-up started below. Like that catch-up, it starts even when the
    // persist fails: the in-memory config it serves is live.
    let catch_up_reindex = if was_held && crate::service::exclude_hold::hold(&registered).is_none()
    {
        Some(
            super::reindex_handlers::start_release_catch_up(
                state,
                Arc::clone(&registered),
                permit.is_some(),
            )
            .await,
        )
    } else {
        None
    };
    // #14094: held from before the permit drops until the re-arm is queued.
    let _hold = rearm.then(|| components::hold_for_embedding(&registered));
    if let Some(permit) = permit {
        if transition.needs_catch_up() {
            // #3049: the teardown guard moves with the permit, so the catch-up's
            // corpus writes stay covered after this handler returns.
            components::spawn_component_catch_up(
                Arc::clone(&registered),
                transition,
                permit,
                teardown_guard,
            );
        } else {
            // A pure re-arm: the queue takes its own permits, background first.
            drop(permit);
        }
    }
    if rearm {
        components::spawn_semantic_rearm(registered).await;
    }

    if let Err(e) = persisted {
        tracing::error!(
            "patch_index_config[{}]: persistence failed: {e}",
            index_id.0
        );
        // The handle was re-registered so the live daemon honours the new
        // config until restart; still emit the event so subscribers stay in
        // sync with in-memory state.
        state.emit(DaemonEvent::IndexRegistered {
            id: index_id.0.clone(),
        });
        let mut body = serde_json::json!({
            "error": format!(
                "config applied in memory but could not be persisted to indexes.toml: {e}. \
                 The change will be lost on the next daemon restart."
            ),
            "config": view,
            "persisted": false,
            "components": {
                "kg": view.kg,
                "vector": view.vector,
                "catch_up_started": catch_up_started,
            },
        });
        with_profile(
            &mut body,
            stamp.as_ref(),
            include_named,
            purge.as_ref(),
            include_skip.as_deref(),
        );
        with_catch_up_reindex(&mut body, catch_up_reindex);
        return Err((StatusCode::INTERNAL_SERVER_ERROR, body));
    }

    state.emit(DaemonEvent::IndexRegistered {
        id: index_id.0.clone(),
    });

    let mut body = serde_json::json!({
        "id": index_id.0,
        "config": view,
        "reindex_required": true,
        "persisted": true,
        "components": {
            "kg": view.kg,
            "vector": view.vector,
            "catch_up_started": catch_up_started,
        },
    });
    with_profile(
        &mut body,
        stamp.as_ref(),
        include_named,
        purge.as_ref(),
        include_skip.as_deref(),
    );
    with_catch_up_reindex(&mut body, catch_up_reindex);
    Ok(body)
}

/// Add `profile` and `profile_purge` to a PATCH body when it changed the excludes (#10532).
///
/// What: a PATCH that touched neither leaves the body as it was. #10739: a
/// PATCH naming `include_paths` reports the same purge as `include_paths_purge`,
/// or `{skipped: true, reason}` when `include_skip` says the include-list
/// pruning did not run.
fn with_profile(
    body: &mut serde_json::Value,
    stamp: Option<&crate::core::profile::ResolvedProfile>,
    include_named: bool,
    purge: Option<&Result<(usize, usize), String>>,
    include_skip: Option<&str>,
) {
    let Some(map) = body.as_object_mut() else {
        return;
    };
    if let Some(stamp) = stamp {
        map.insert("profile".into(), stamp.label().into());
    }
    let Some(purge) = purge else { return };
    if stamp.is_some() {
        map.insert(
            "profile_purge".into(),
            super::profile_apply::purge_body(purge),
        );
    }
    if include_named {
        // #10739: a skipped include-list pruning is reported, not shown as 0 removed.
        let body = match include_skip {
            Some(reason) => serde_json::json!({
                "skipped": true, "reason": reason, "rebuilt": false,
            }),
            None => super::profile_apply::purge_body(purge),
        };
        map.insert("include_paths_purge".into(), body);
    }
}

/// The root-relative form of an index's `include_paths` (#10739).
///
/// What: strips the primary root; the root itself is `.`; a subtree outside
/// the root (a relocated pre-#10739 row) is reported absolute.
fn relative_include_paths(handle: &IndexHandle) -> Vec<String> {
    handle
        .include_paths
        .iter()
        .map(|p| match p.strip_prefix(&handle.root_path) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
            Ok(rel) => rel.to_string_lossy().into_owned(),
            Err(_) => p.to_string_lossy().into_owned(),
        })
        .collect()
}

/// Resolve a PATCH's root-relative `include_paths` to absolute subtrees (#10739).
///
/// Why: create resolves the list the same way (`indexes.rs`); a `..` segment
/// or an absolute path outside the root would let a binding admit files the
/// index root does not hold.
/// What: trims, drops blanks and `.` (both mean the whole root), joins the
/// rest to `root`, de-duplicates. `400 invalid_include_path` names the first
/// entry that escapes the root.
/// Test: `config_set_refuses_an_include_path_outside_the_root`,
/// `config_set_refuses_an_include_path_symlinked_outside_the_root`.
fn resolve_include_paths(
    root: &std::path::Path,
    paths: &[String],
) -> Result<Vec<std::path::PathBuf>, (StatusCode, serde_json::Value)> {
    let mut out: Vec<std::path::PathBuf> = Vec::new();
    for raw in paths {
        let p = raw.trim();
        if p.is_empty() || p == "." {
            continue;
        }
        let given = std::path::Path::new(p);
        // #10739: also refuse a path whose real target leaves the root.
        let abs = root.join(given);
        let escapes = given
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
            || (given.is_absolute() && !given.starts_with(root))
            || !really_inside(root, &abs);
        if escapes {
            return Err((
                StatusCode::BAD_REQUEST,
                serde_json::json!({
                    "error": "invalid_include_path",
                    "message": format!("include path '{p}' is outside the index root"),
                }),
            ));
        }
        if !out.contains(&abs) {
            out.push(abs);
        }
    }
    Ok(out)
}

/// Does an existing include path `abs` really resolve under `root` (#10739)?
///
/// What: a path that does not exist yet passes (the walk re-checks it); one
/// that exists, even as a dangling link, must canonicalise under the root.
/// Any other I/O error refuses.
/// Test: `config_set_refuses_an_include_path_symlinked_outside_the_root`.
fn really_inside(root: &std::path::Path, abs: &std::path::Path) -> bool {
    // #10739: the lexical check alone admitted a symlink to outside the root.
    match std::fs::symlink_metadata(abs) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
        Ok(_) => crate::service::index_admission::resolves_inside_root(root, abs).unwrap_or(false),
    }
}

/// Add `catch_up_reindex` to a PATCH body when the PATCH released a hold (#9059).
///
/// What: `Some` inserts the object [`super::reindex_handlers::start_release_catch_up`]
/// returned; `None` leaves the body unchanged, so a PATCH of an unheld index
/// answers exactly as before.
fn with_catch_up_reindex(body: &mut serde_json::Value, catch_up: Option<serde_json::Value>) {
    if let (Some(map), Some(catch_up)) = (body.as_object_mut(), catch_up) {
        map.insert("catch_up_reindex".into(), catch_up);
    }
}

/// Trim empties from a directory / glob list and drop blank entries.
///
/// Why: an operator pasting a list may leave trailing blanks; storing them
/// would never match anything and clutter the persisted config.
/// What: trims each entry and drops the empty ones.
/// Test: covered by `patch_updates_only_supplied_fields`.
fn sanitize_dirs(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Normalise an extension allow-list: strip a leading dot and drop blanks.
///
/// Why: callers write `.rs` or `rs` interchangeably; the walker matches on the
/// bare extension.
/// What: trims, strips a leading `.`, drops empties.
/// Test: covered by `patch_updates_only_supplied_fields` and, for the
/// `extra_extensions` create field (#12936), `create_index_stores_extra_extensions`.
pub(super) fn sanitize_extensions(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .map(|e| e.trim().trim_start_matches('.').to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

/// Load the persisted entry for `id`, overlay the hygiene fields, and upsert.
///
/// Why: `indexes.toml` carries fields the in-memory handle does not (colocated,
/// LRU timestamps); a blind rebuild would lose them. Loading-then-overlaying
/// preserves everything else. The write is NOT best-effort: a failed `upsert`
/// is returned to the caller so the PATCH response can report 500 rather than
/// claim success while the on-disk registry silently diverges (review #1372).
/// A load failure is still tolerated (the registry file may not exist yet) —
/// we log it and seed a minimal entry, because that path still produces a
/// correct persisted record.
/// What: reads the registry file, finds the matching entry (or seeds a minimal
/// one), updates the hygiene fields plus the `skip_kg`/`skip_vector` component
/// flags (issue #2984 Phase 1), and writes back via
/// `upsert_index_registry_entry`, propagating any write error.
/// Test: `patch_persists_to_toml` drives the success path against a tempfile;
/// `patch_persist_failure_returns_500` forces an unwritable registry path and
/// asserts the error surfaces; `service::server::tests_components` covers the
/// component-flag persistence.
#[allow(clippy::too_many_arguments)]
fn persist_hygiene_update(
    id: &str,
    root_path: &std::path::Path,
    extra_skip_dirs: &[String],
    data_file_max_bytes: u64,
    extensions: &[String],
    exclude_globs: &[String],
    include_paths: Option<&[String]>,
    include_docs: bool,
    respect_gitignore: bool,
    skip_kg: bool,
    skip_vector: bool,
    serve_only: bool,
    stamp: Option<&crate::core::profile::ResolvedProfile>,
) -> anyhow::Result<()> {
    use crate::service::persistence::{
        load_index_registry, upsert_index_registry_entry, PersistedIndex,
    };
    let mut entry = match load_index_registry() {
        Ok(entries) => entries
            .into_iter()
            .find(|e| e.id == id)
            .unwrap_or_else(|| PersistedIndex {
                id: id.to_string(),
                root_path: root_path.to_path_buf(),
                // #8883: a rebuilt record keeps the handle's serve-only mark.
                serve_only,
                ..Default::default()
            }),
        Err(e) => {
            tracing::warn!("patch_index_config[{id}]: could not load registry to persist: {e}");
            PersistedIndex {
                id: id.to_string(),
                root_path: root_path.to_path_buf(),
                // #8883: a rebuilt record keeps the handle's serve-only mark.
                serve_only,
                ..Default::default()
            }
        }
    };
    entry.extra_skip_dirs = extra_skip_dirs.to_vec();
    entry.data_file_max_bytes = Some(data_file_max_bytes);
    entry.extensions = extensions.to_vec();
    entry.exclude_globs = exclude_globs.to_vec();
    // #10739: only a PATCH that names the list rewrites the stored allowlist.
    if let Some(include_paths) = include_paths {
        entry.include_paths = include_paths.to_vec();
    }
    entry.include_docs = include_docs;
    entry.respect_gitignore = respect_gitignore;
    entry.skip_kg = skip_kg;
    entry.skip_vector = skip_vector;
    if let Some(stamp) = stamp {
        entry.profile = Some(stamp.name.clone());
        entry.profile_hash = Some(stamp.hash.clone());
    }
    upsert_index_registry_entry(entry)
}
