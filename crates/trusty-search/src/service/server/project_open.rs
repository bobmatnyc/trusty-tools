//! `search.project.open`: load the index at a project root and start nothing
//! else (#14528).
//!
//! Why: a session start needs its project's index in memory. The calls it used
//! instead — `search.project.ensure`, `search.project.unpark`,
//! `search.index.reindex` — create an index, queue a reindex, or start the file
//! watcher, whose first act is a full-tree check.
//! What: [`open_project_report`] finds the index registered at the root, clears
//! a decommission park, loads it with [`LoadMode::OpenOnly`], and answers its
//! status. Any other park stays and is refused as `index_parked`. It never
//! creates, reindexes, embeds or watches. [`settle_opened`] starts what the open
//! left out, once, on the index's first real use.
//! Test: `project_open_tests.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;

use super::helpers::{identifies_same_root, validate_root_path};
use super::index_resolve::resolve_or_load_index_as;
use super::state::SearchAppState;
use crate::core::project_map::ParkReason;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::persistence_loader::LoadMode;
use crate::service::project_map_state::{unpark_decision, MapContext, MapRefusal};

/// The params of `search.project.open`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenProjectRequest {
    /// Absolute path of the checkout the index is registered at.
    pub root: PathBuf,
}

/// The repairs an open-only load did not start (#14528).
#[derive(Debug, Clone, Copy)]
pub(crate) struct OwedRepairs {
    /// The registry row's `deferred_embed_pending` marker at load time.
    pub(crate) deferred_embed_pending: bool,
    /// Chunks in the durable corpus at load time.
    pub(crate) chunk_count: usize,
}

/// What the first real use of an opened index must still start (#14528).
///
/// What: every row owes a watcher; only a row from a load also owes repairs.
/// `running` is held by the one [`settle_opened`] that does the work, and it
/// identifies the row, so an older settle never removes a newer row.
/// Test: `a_first_use_that_fails_leaves_the_work_for_the_next_one`.
#[derive(Debug, Clone)]
pub(crate) struct OwedAfterOpen {
    repairs: Option<OwedRepairs>,
    running: Arc<tokio::sync::Mutex<()>>,
}

impl OwedAfterOpen {
    /// The row of an index an open just loaded.
    pub(crate) fn after_load(repairs: OwedRepairs) -> Self {
        Self {
            repairs: Some(repairs),
            running: Arc::default(),
        }
    }

    /// The row of an index an open found loaded and unwatched.
    fn watcher_only() -> Self {
        Self {
            repairs: None,
            running: Arc::default(),
        }
    }

    /// Whether repairs are still owed, not only a watcher.
    pub(crate) fn owes_repairs(&self) -> bool {
        self.repairs.is_some()
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.running, &other.running)
    }
}

/// Serialises "find the row, clear its park", so two opens of one parked index
/// cannot see it neither parked nor registered. Not held across the load.
static FIND_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A refusal body with a stable `error` tag.
fn refusal(
    status: StatusCode,
    error: &str,
    message: String,
    root: &Path,
) -> (StatusCode, serde_json::Value) {
    (
        status,
        serde_json::json!({
            "error": error,
            "message": message,
            "requested_root_path": root.display().to_string(),
        }),
    )
}

/// The refusal of an open whose only index at `root` is parked and stays so.
fn stays_parked(
    index_id: &str,
    reason: ParkReason,
    root: &Path,
) -> (StatusCode, serde_json::Value) {
    let message = format!(
        "index {index_id} is parked and a session start does not end that park; \
         run `trusty-search project unpark {index_id}` to use it again"
    );
    let (status, mut body) = refusal(StatusCode::CONFLICT, "index_parked", message, root);
    body["index_id"] = index_id.into();
    body["parked"] = true.into();
    body["reason"] = serde_json::json!(reason);
    body["retryable"] = false.into();
    (status, body)
}

/// The id registered at `root` and whether this call cleared its park.
///
/// Why: a decommission parks an index without anyone choosing it, so a session
/// start may end that park. `project park` writes every other reason, on an
/// operator's command, so those parks stay (#14528).
/// What: picks a resident unparked index, then a decommission-parked one, then
/// a cold or stored unparked one. The decommission-parked row is registered
/// cold and its park row removed; the corpus is not touched. When only another
/// park is left, the answer is 409 `index_parked` and nothing changes. A map
/// that cannot be read is an error: it may hold such a park. No row is 404
/// `project_not_indexed`, and nothing is written.
/// Test: `opening_a_decommissioned_index_clears_the_park_and_queues_nothing`,
/// `an_open_leaves_an_operator_park_and_reports_it`,
/// `opening_a_root_with_no_index_creates_nothing`.
async fn find_and_unpark(
    state: &Arc<SearchAppState>,
    root: &Path,
) -> Result<(String, bool), (StatusCode, serde_json::Value)> {
    let internal = |e: String| refusal(StatusCode::INTERNAL_SERVER_ERROR, "open_failed", e, root);
    let _one = FIND_LOCK.lock().await;
    let ctx = MapContext::capture(state).map_err(|e| internal(e.to_string()))?;
    let same = |candidate: &Path| identifies_same_root(candidate, root);
    // #14528: an unread map may hold an operator's park, so it opens nothing.
    let map = crate::core::project_map_io::load(&ctx.map_path)
        .map_err(|e| internal(e.to_string()))?
        .unwrap_or_default();
    let parked = |reason: fn(ParkReason) -> bool| {
        let mut rows = map.parked.iter();
        rows.find(|r| reason(r.reason) && same(&r.root_path))
    };
    // The primary root only: an index that merely includes this tree is not it.
    let mut handles = state.registry.list_handles().into_iter();
    let cold = state.cold_store.snapshot();
    let resident = handles
        .find(|h| same(&h.root_path) && !map.is_parked(&h.id.0))
        .map(|h| h.id.0.clone());
    if let Some(index_id) = resident {
        return Ok((index_id, false));
    }
    let ended = parked(|reason| reason == ParkReason::Decommissioned);
    let unparked = || {
        let mut rows = cold.iter().chain(&ctx.persisted);
        rows.find(|e| same(&e.root_path) && !map.is_parked(&e.id))
            .map(|e| e.id.clone())
    };
    let found = ended.map(|r| r.index_id.clone()).or_else(unparked);
    let Some(index_id) = found else {
        if let Some(row) = parked(|_| true) {
            return Err(stays_parked(&row.index_id, row.reason, root));
        }
        return Err(refusal(
            StatusCode::NOT_FOUND,
            "project_not_indexed",
            format!("no index is registered at {}", root.display()),
            root,
        ));
    };
    if ended.is_none() {
        return Ok((index_id, false));
    }
    let id = IndexId::new(index_id.clone());
    if state.registry.get(&id).is_none() && !state.cold_store.contains(&id) {
        let Some(row) = ctx.persisted.iter().find(|e| e.id == index_id).cloned() else {
            return Err(internal(format!("no indexes.toml row for {index_id}")));
        };
        state.cold_store.register_cold_entries(vec![row]);
    }
    let (path, parked) = (ctx.map_path.clone(), index_id.clone());
    let cleared = tokio::task::spawn_blocking(move || unpark_decision(&path, &parked))
        .await
        .map_err(|e| internal(e.to_string()))?;
    match cleared {
        // An operator's unpark can win the race; the index is not parked then.
        Ok(_) | Err(MapRefusal::NotParked(_)) => Ok((index_id, true)),
        Err(e) => Err(internal(e.to_string())),
    }
}

/// The body `search.project.open` serves.
///
/// Why: see the module doc. Fail-Open Check: every failure is an error naming
/// the state; none answers as opened.
/// What: `{index_id, root_path, loaded, unparked, reindex_queued: false,
/// status | status_error}`. `loaded` is true when this call found the index not
/// resident. `status` is the body of `search.index.status`. A load that fails
/// is the loader's own refusal; a stored row this daemon has not reached yet is
/// 503 `index_not_loaded`. An index found loaded with no watcher is recorded as
/// owing one, so its first use by any route starts it.
/// Test: `opening_an_unloaded_index_queues_nothing_and_starts_no_watcher`,
/// `an_open_that_cannot_load_is_an_error`,
/// `any_first_use_after_an_open_restarts_a_stopped_watcher`,
/// `concurrent_opens_load_once_and_queue_nothing`.
pub(crate) async fn open_project_report(
    state: &Arc<SearchAppState>,
    req: OpenProjectRequest,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    let root = validate_root_path(&req.root, false, &state.allowlist_paths).await?;
    let (index_id, unparked) = find_and_unpark(state, &root).await?;
    let id = IndexId::new(index_id.clone());
    let resident = state.registry.get(&id).is_some();
    let handle = resolve_or_load_index_as(state, &id, LoadMode::OpenOnly)
        .await
        .map_err(|(status, Json(body))| {
            tracing::warn!("project.open[{index_id}]: not loaded ({status}): {body} (#14528)");
            if status != StatusCode::NOT_FOUND {
                return (status, body);
            }
            let message = format!("index {index_id} is registered but not loaded yet");
            let (status, mut body) = refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "index_not_loaded",
                message,
                &root,
            );
            body["index_id"] = index_id.clone().into();
            body["retryable"] = true.into();
            (status, body)
        })?;
    // #14528: a loaded index can have a stopped watcher; only search restarted it.
    if state.watcher_manager.can_watch(&handle)
        && state.watcher_manager.needs_root_resync(&handle).await
    {
        let row = state.opened_idle.entry(id);
        row.or_insert_with(OwedAfterOpen::watcher_only);
    }
    let mut body = serde_json::json!({
        "index_id": index_id,
        "root_path": handle.root_path.display().to_string(),
        "loaded": !resident,
        "unparked": unparked,
        "reindex_queued": false,
    });
    match super::status::index_status_report(state, &index_id).await {
        Ok(status) => body["status"] = status,
        Err((status, refused)) => {
            body["status_error"] =
                serde_json::json!({ "status": status.as_u16(), "body": refused });
        }
    }
    tracing::info!(
        %index_id,
        loaded = !resident,
        unparked,
        "project.open: opened, no reindex queued (#14528)"
    );
    Ok(body)
}

/// Start what an open-only load left out, on the index's first real use.
///
/// Why: an opened index has no watcher and may owe a repair. A session that
/// never searches must not cause that work; the first search must. A request
/// that is cancelled, or work that fails, must not lose it.
/// What: a no-op unless `state.opened_idle` holds the id. The work runs on its
/// own task, so a dropped request does not stop it, and the row stays until the
/// work is done. While one use runs it, another does not wait. The caller must
/// hold no guard on `handle.indexer`: the work reads it.
/// Test: `the_first_search_after_an_open_wakes_the_watcher_and_finds_missed_edits`,
/// `the_first_use_after_an_open_queues_the_owed_embedding`,
/// `a_cancelled_first_use_still_starts_the_watcher`,
/// `a_first_use_that_fails_leaves_the_work_for_the_next_one`,
/// `a_chunk_page_after_an_open_does_not_deadlock_behind_a_writer`.
pub(super) async fn settle_opened(state: &Arc<SearchAppState>, handle: &Arc<IndexHandle>) {
    let Some(row) = state.opened_idle.get(&handle.id).map(|r| r.value().clone()) else {
        return;
    };
    let Ok(turn) = Arc::clone(&row.running).try_lock_owned() else {
        return;
    };
    let (state, handle) = (Arc::clone(state), Arc::clone(handle));
    let id = handle.id.clone();
    let work = tokio::spawn(async move {
        let _turn = turn;
        start_owed(&state, &handle, &row).await;
    });
    if let Err(e) = work.await {
        tracing::warn!(index_id = %id, "work owed after an open failed, the next use retries it: {e}");
    }
}

/// The work of [`settle_opened`]: the snapshot compaction, a rebuild the
/// embedder mismatch is due, the embed backfill, then the watcher with its
/// catch-up check.
///
/// What: the repairs leave the row as soon as they are started. The row goes
/// when every root is watched, or when this index is never watched
/// ([`crate::service::watcher_manager::WatcherManager::can_watch`]).
async fn start_owed(state: &Arc<SearchAppState>, handle: &Arc<IndexHandle>, row: &OwedAfterOpen) {
    let current = state.opened_idle.get(&handle.id).map(|r| r.value().clone());
    // Another use can finish the work between this one's read and its turn.
    let Some(owed) = current.filter(|r| r.is(row)) else {
        return;
    };
    if let Some(repairs) = owed.repairs {
        {
            let indexer = handle.indexer.read().await;
            indexer.spawn_heal_on_load();
            if indexer.vector_gate.is_blocked() {
                crate::service::auto_rebuild::enqueue(&handle.id);
            }
        }
        if !crate::service::vector_gap::reconcile_semantic_vector_gap(handle).await {
            crate::service::boot_markers::rearm_deferred_embed_if_pending(
                handle,
                repairs.deferred_embed_pending,
                repairs.chunk_count,
            )
            .await;
        }
        if let Some(mut now) = state.opened_idle.get_mut(&handle.id) {
            if now.is(row) {
                now.repairs = None;
            }
        }
    }
    super::residency_pull::resume_watcher(state, handle).await;
    let watchers = &state.watcher_manager;
    if !watchers.can_watch(handle) || !watchers.needs_root_resync(handle).await {
        state.opened_idle.remove_if(&handle.id, |_, r| r.is(row));
    }
}

#[cfg(test)]
#[path = "project_open_tests.rs"]
mod project_open_tests;
