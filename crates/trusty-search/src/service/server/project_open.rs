//! `search.project.open`: load the index at a project root and start nothing
//! else (#14528).
//!
//! Why: a session start needs its project's index in memory. The calls it used
//! instead — `search.project.ensure`, `search.project.unpark`,
//! `search.index.reindex` — create an index, queue a reindex, or start the file
//! watcher, whose first act is a full-tree check.
//! What: [`open_project_report`] finds the index registered at the root, clears
//! a park, loads it with [`LoadMode::OpenOnly`], and answers its status. It
//! never creates, reindexes, embeds or watches. [`settle_opened`] starts what
//! the open left out, once, on the index's first real use.
//! Test: `project_open_tests.rs`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;

use super::helpers::{identifies_same_root, validate_root_path};
use super::index_resolve::resolve_or_load_index_as;
use super::state::SearchAppState;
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
pub(crate) struct OwedAfterOpen {
    /// The registry row's `deferred_embed_pending` marker at load time.
    pub(crate) deferred_embed_pending: bool,
    /// Chunks in the durable corpus at load time.
    pub(crate) chunk_count: usize,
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

/// The id registered at `root` and whether this call cleared its park.
///
/// What: looks at resident, map-parked, cold and stored rows, in that order. A
/// parked row is registered cold and its park row removed; the corpus is not
/// touched. No row is 404 `project_not_indexed`, and nothing is written.
/// Test: `opening_a_parked_index_clears_the_park_and_queues_nothing`,
/// `opening_a_root_with_no_index_creates_nothing`.
async fn find_and_unpark(
    state: &Arc<SearchAppState>,
    root: &Path,
) -> Result<(String, bool), (StatusCode, serde_json::Value)> {
    let internal = |e: String| refusal(StatusCode::INTERNAL_SERVER_ERROR, "open_failed", e, root);
    let _one = FIND_LOCK.lock().await;
    let ctx = MapContext::capture(state).map_err(|e| internal(e.to_string()))?;
    let same = |candidate: &Path| identifies_same_root(candidate, root);
    // The primary root only: an index that merely includes this tree is not it.
    let mut handles = state.registry.list_handles().into_iter();
    let cold = state.cold_store.snapshot();
    let found = handles
        .find(|h| same(&h.root_path))
        .map(|h| h.id.0.clone())
        .or_else(|| super::project_ensure_unpark::parked_id_at_root(state, root))
        .or_else(|| {
            let mut rows = cold.iter().chain(&ctx.persisted);
            rows.find(|e| same(&e.root_path)).map(|e| e.id.clone())
        });
    let Some(index_id) = found else {
        return Err(refusal(
            StatusCode::NOT_FOUND,
            "project_not_indexed",
            format!("no index is registered at {}", root.display()),
            root,
        ));
    };
    if !super::project_ensure_unpark::is_map_parked(&ctx, &index_id) {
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
/// 503 `index_not_loaded`.
/// Test: `opening_an_unloaded_index_queues_nothing_and_starts_no_watcher`,
/// `an_open_that_cannot_load_is_an_error`,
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
/// never searches must not cause that work; the first search must.
/// What: a no-op unless `state.opened_idle` holds the id. The row is removed
/// first, so concurrent first queries start the work once: the snapshot
/// compaction, a rebuild the embedder mismatch is due, the embed backfill, and
/// the watcher with its catch-up check.
/// Test: `the_first_search_after_an_open_wakes_the_watcher_and_finds_missed_edits`,
/// `the_first_use_after_an_open_queues_the_owed_embedding`.
pub(super) async fn settle_opened(state: &Arc<SearchAppState>, handle: &Arc<IndexHandle>) {
    let Some((_, owed)) = state.opened_idle.remove(&handle.id) else {
        return;
    };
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
            owed.deferred_embed_pending,
            owed.chunk_count,
        )
        .await;
    }
    super::residency_pull::resume_watcher(state, handle).await;
}

#[cfg(test)]
#[path = "project_open_tests.rs"]
mod project_open_tests;
