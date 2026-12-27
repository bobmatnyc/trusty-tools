//! What the daemon owes an index after refusing a change with
//! `503 index_loading` (#14185).
//!
//! Why: a caller of the write, remove and unpark methods may exit long before
//! a load of minutes ends, and none of them sent the change again, so an
//! uncommitted edit stayed out of the index.
//! What: [`loaded_or_deferred`] owes the index one non-forced reindex when
//! that reindex brings the refused change in: a pushed content the file on
//! disk already holds, a removal of files proven deleted, an unpark. That is
//! `reindex_deferred: true`. Any other change is answered `false` and must be
//! sent again; no refused change is remembered. At most one [`run`] task per
//! index id waits for the load; it holds no strong state reference between
//! attempts and ends on a bound.
//! Limits: the mark is in memory, so a daemon restart during the load drops it.
//! A pushed file the index config excludes is promised, and stays out of the
//! index, as it does when a loaded index refuses it.
//! Test: `deferred_reindex_tests.rs`, `project_park_tests.rs`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::http::StatusCode;
use axum::Json;
use tokio::time::Instant;

use super::remove_files::names_a_whole_root;
use super::remove_path::remove_keys;
use super::router::IndexFileRequest;
use super::state::SearchAppState;
use crate::core::index_roots::IndexRoots;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::deletion_proof::{for_key, Presence};
use crate::service::lazy_loader::RestoreInFlight;
use crate::service::persistence::{self, PersistedIndex};
use crate::service::warm_boot::{reprobe::root_answers, volume_probe_timeout};
use crate::service::watch_roots::WatchedRoot;

/// A change that needs a loaded index.
#[derive(Clone, Copy)]
pub(super) enum Change<'a> {
    /// An unpark's own reindex.
    Reindex,
    Put(&'a IndexFileRequest),
    /// The removed files, or the one removed prefix.
    Remove(&'a [String]),
}

/// How long a task waits between attempts, and when it stops trying.
#[derive(Debug, Clone, Copy)]
pub(super) struct Backoff {
    pub(super) first: Duration,
    pub(super) max: Duration,
    pub(super) give_up_after: Duration,
}

/// First attempt soon after the refusal, then at most one every 30 s. Six
/// hours is far past any load; it only stops a task that can never finish.
const BACKOFF: Backoff = Backoff {
    first: Duration::from_millis(250),
    max: Duration::from_secs(30),
    give_up_after: Duration::from_secs(6 * 60 * 60),
};

/// What one attempt came to; the refusals carry their body for the log.
#[derive(Debug)]
pub(super) enum Step {
    /// The reindex is queued, or another task owes it.
    Done,
    /// Waiting can still succeed.
    Retry(serde_json::Value),
    /// Waiting cannot succeed.
    Stop(serde_json::Value),
}

/// Why a [`run`] task ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Queued,
    Refused,
    GaveUp,
    DaemonGone,
}

/// The loaded index `change` may be applied to, or its refusal.
///
/// Why: see the module doc. The refusal stays the same retryable 503, because
/// the change is not in the index yet.
/// What: a refusal other than `index_loading` is returned unchanged. Otherwise
/// the body gains `reindex_deferred`: `true` when [`covered`] and a [`run`]
/// task owes the index its reindex, else `false`, with a `message` that a write
/// or removal must be repeated. A serve-only index refuses every reindex, so
/// it is never promised one and adds `reason: "serve_only"`.
/// Test: `only_index_loading_owes_a_reindex_14185`,
/// `a_second_refusal_starts_no_second_task_14185`,
/// `a_serve_only_index_is_promised_no_reindex_14185`.
pub(super) async fn loaded_or_deferred(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    change: Change<'_>,
) -> Result<Arc<IndexHandle>, (StatusCode, serde_json::Value)> {
    let resolved = super::index_resolve::resolve_or_load_index(state, index_id).await;
    let (status, Json(mut body)) = match resolved {
        Ok(handle) => return Ok(handle),
        Err(refused) => refused,
    };
    if body["error"] != "index_loading" {
        return Err((status, body));
    }
    let promised = match persisted_entry(state, index_id) {
        Some(entry) if entry.serve_only => {
            body["reason"] = "serve_only".into();
            false
        }
        // Bounded: a volume that stalls under a `stat` must not hold the answer.
        Some(entry) => {
            let known = covered(state, index_id, entry, change);
            let answer = tokio::time::timeout(volume_probe_timeout(), known).await;
            answer.unwrap_or(false)
        }
        None => false,
    };
    if promised {
        if let Some(owed) = state.cold_store.begin_deferred_reindex(index_id) {
            tracing::info!(%index_id, "reindex deferred until the index has loaded (#14185)");
            tokio::spawn(run(Arc::downgrade(state), index_id.clone(), owed, BACKOFF));
        }
    }
    body["reindex_deferred"] = promised.into();
    if !promised && !matches!(change, Change::Reindex) {
        // #14256: the refusal's own message names the cause; keep it.
        let cause = body["message"].as_str().unwrap_or_default();
        let message = format!(
            "the write or removal was not applied and must be repeated once the index has \
             loaded. {cause}"
        );
        body["message"] = message.into();
    }
    Err((status, body))
}

/// `index_id`'s registry row. A warm-boot restore is in no cold entry yet, so
/// `indexes.toml` answers for it.
/// Test: `a_refused_batch_removal_owes_a_reindex_and_its_dry_run_does_not_14185`.
fn persisted_entry(state: &SearchAppState, index_id: &IndexId) -> Option<PersistedIndex> {
    if let Some(entry) = state.cold_store.get_persisted(index_id) {
        return Some(entry);
    }
    let rows = match &state.registry_path_override {
        Some(path) => persistence::load_index_registry_at(path),
        None => persistence::load_index_registry(),
    };
    rows.ok()?.into_iter().find(|row| row.id == index_id.0)
}

/// Whether a non-forced reindex, which reads the disk, ends with `change`
/// applied.
///
/// What: a put needs a file that holds exactly its content. A removal needs
/// [`proven_deleted`] for every path it names, or its whole prefix: the walk
/// skips an unchanged file and keeps its chunks. A path a loaded index would
/// refuse, one whose state cannot be read, or one under a root that is away or
/// empty is not covered.
/// Test: `pushed_content_that_is_not_on_disk_is_not_promised_14185`,
/// `a_refused_removal_naming_a_file_on_disk_is_not_promised_14185`,
/// `a_path_outside_the_index_is_not_promised_14185`,
/// `a_removal_is_not_promised_while_the_root_is_away_14185`,
/// `a_removal_is_not_promised_while_its_root_is_empty_14185`.
async fn covered(
    state: &SearchAppState,
    index_id: &IndexId,
    entry: PersistedIndex,
    change: Change<'_>,
) -> bool {
    // #12365: a stalled volume answers nothing, so nothing is known.
    if state.cold_store.is_probe_skipped(index_id) && !root_answers(&entry.root_path).await {
        return false;
    }
    for root in std::iter::once(&entry.root_path).chain(&entry.additional_roots) {
        if tokio::fs::metadata(root).await.is_err() {
            return false;
        }
    }
    let roots = IndexRoots::new(entry.root_path, entry.additional_roots);
    let valid = |path: &str| remove_keys(&index_id.0, &roots, path).is_ok();
    match change {
        Change::Reindex => true,
        Change::Put(req) => {
            valid(&req.path) && holds(&roots.resolve_absolute(&req.path), &req.content).await
        }
        Change::Remove(paths) => {
            // #14185: the proof reads folders, so it runs off the async workers.
            let (id, paths) = (index_id.0.clone(), paths.to_vec());
            let proof = move || proven_deleted(&id, &roots, &paths);
            tokio::task::spawn_blocking(proof).await.unwrap_or(false)
        }
    }
}

/// Whether the reindex's own deletion proof answers `Deleted` for every path
/// in `paths`, each a file or a prefix. Blocking.
///
/// What: a deleted folder proves every file under it deleted. The key is
/// rebuilt from its components, because `file.rs/` fails its stat as a missing
/// file does. A path a loaded index would refuse is `false`.
/// Test: `a_removal_is_not_promised_while_its_root_is_empty_14185`,
/// `a_refused_removal_naming_a_file_on_disk_is_not_promised_14185`.
fn proven_deleted(index_id: &str, roots: &IndexRoots, paths: &[String]) -> bool {
    let table = WatchedRoot::table(roots.primary(), roots.additional());
    paths.iter().all(|path| {
        // The first key is the stored one; a second is the same file's old key.
        let keys = remove_keys(index_id, roots, path).unwrap_or_default();
        keys.first().is_some_and(|key| {
            let file: PathBuf = Path::new(key).components().collect();
            // #14185: the prune removes nothing on any other answer (#14432).
            !names_a_whole_root(key) && for_key(&table, &file).1 == Presence::Deleted
        })
    })
}

/// Whether the file at `path` holds exactly `content`. Compared by length
/// first, so a large file that differs is never read.
async fn holds(path: &Path, content: &str) -> bool {
    let len = tokio::fs::metadata(path).await.map(|m| m.len());
    len.is_ok_and(|len| len == content.len() as u64)
        && tokio::fs::read(path)
            .await
            .is_ok_and(|bytes| bytes == content.as_bytes())
}

/// Attempt the owed reindex until it is queued, refused for good, or `backoff`
/// gives up. Every end but success and shutdown logs an error with the remedy.
///
/// Test: `an_owed_reindex_gives_up_at_its_bound_14185`,
/// `an_owed_reindex_ends_with_the_daemon_14185`.
pub(super) async fn run(
    state: Weak<SearchAppState>,
    index_id: IndexId,
    owed: RestoreInFlight,
    backoff: Backoff,
) -> Ended {
    let mut owed = Some(owed);
    let give_up_at = Instant::now() + backoff.give_up_after;
    let mut wait = backoff.first;
    loop {
        tokio::time::sleep(wait).await;
        let Some(live) = state.upgrade() else {
            return Ended::DaemonGone;
        };
        let step = attempt(&live, &index_id, &mut owed).await;
        drop(live);
        let (refusal, ended) = match step {
            Step::Done => return Ended::Queued,
            Step::Stop(refusal) => (refusal, Ended::Refused),
            Step::Retry(refusal) if Instant::now() >= give_up_at => (refusal, Ended::GaveUp),
            Step::Retry(_) => {
                wait = (wait * 2).min(backoff.max);
                continue;
            }
        };
        tracing::error!(
            %index_id,
            "a change refused while this index loaded was not applied ({refusal}); \
             run `trusty-search reindex` in the project (#14185)"
        );
        return ended;
    }
}

/// One attempt: load the index, start its watcher, queue the reindex.
///
/// Why: `owed` is released before the reindex is queued, so a change refused
/// after that walk starts gets a task of its own instead of being missed.
/// What: a retryable refusal of the load is [`Step::Retry`]. A retryable
/// refusal of the reindex (one is already running and may have passed the
/// changed file) takes `owed` back first; if another task holds it, that task
/// finishes the job. Anything else is [`Step::Stop`].
/// Test: `an_owed_reindex_waits_for_the_load_and_stops_on_an_unknown_index_14185`,
/// `an_owed_reindex_waits_for_a_running_one_14185`.
pub(super) async fn attempt(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    owed: &mut Option<RestoreInFlight>,
) -> Step {
    let loaded = super::index_resolve::resolve_or_load_index(state, index_id).await;
    let handle = match loaded {
        Ok(handle) => handle,
        Err((status, Json(body))) if can_retry(status, &body) => return Step::Retry(body),
        Err((_, Json(body))) => return Step::Stop(body),
    };
    // A park stopped the watcher and the refused unpark could not restart it.
    state.watcher_manager.spawn_for_index(&handle).await;
    drop(handle);
    *owed = None;
    let Err((status, body)) =
        super::reindex_handlers::reindex_for(state, &index_id.0, "deferred-after-load").await
    else {
        return Step::Done;
    };
    // Parked again between the load and the reindex: load it once more.
    let reparked = status == StatusCode::NOT_FOUND && state.cold_store.contains(index_id);
    if !reparked && !can_retry(status, &body) {
        return Step::Stop(body);
    }
    *owed = state.cold_store.begin_deferred_reindex(index_id);
    match owed {
        Some(_) => Step::Retry(body),
        None => Step::Done,
    }
}

/// Whether waiting can clear this refusal. The reindex cooldown (429) carries
/// no `retryable` field; an absent field is otherwise not retried.
/// Test: `only_a_retryable_refusal_is_retried_14185`.
pub(super) fn can_retry(status: StatusCode, body: &serde_json::Value) -> bool {
    body["retryable"] == true || status == StatusCode::TOO_MANY_REQUESTS
}
