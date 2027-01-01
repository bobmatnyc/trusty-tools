//! The one place a request turns an index id into a live `IndexHandle`,
//! loading a cold-parked index on the way (#993, #5349).
//!
//! Why: this flow used to exist only inside `search_report`, so `search` was
//! the only endpoint that could bring a cold-parked index back. `index-file`
//! and `remove-file` did a bare hot-registry lookup and answered
//! `503 index_not_resident` against the identical daemon state (#5349) — the
//! caller was told to issue an unrelated `search` purely for its side effect,
//! then retry the write. On a network-mounted root those two endpoints are the
//! ONLY thing keeping the index current (#3408), so the endpoint that must
//! never stall was the one that could not help itself.
//!
//! What: [`resolve_or_load_index`] — hot registry, then the residency verdict,
//! then `get_or_load_index`. Every failure is an `Err`, so a caller written as
//! `resolve_or_load_index(..).await?` cannot advance its own state on a load
//! that did not happen. [`index_for_read`] is the same for the reads that are
//! not a search (#14545).
//!
//! Test: `service::server::tests_5349`, `service::server::unload_14545_tests`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Json;

use crate::core::indexer::query_timings;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::lazy_loader::{
    cold_reload_timeout, get_or_load_index_with_gate_wait, ColdReason, GateWait, LazyLoadError,
    LazyRestoreOutcome,
};
use crate::service::lazy_restore::restore_index_on_demand_as;
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::LoadMode;
use crate::service::query_timeout::with_query_deadline;
use crate::service::warm_boot::reprobe::root_answers;
use crate::service::warm_boot::{
    restore_one_index_bounded, volume_probe_timeout, warmboot_index_timeout,
};

use super::state::SearchAppState;

/// Resolve `index_id` to a live handle, restoring it from the cold store if it
/// is parked.
///
/// Why: see the module header. One implementation means a write and a read
/// against the same cold-parked index can never disagree about whether that
/// index is reachable.
///
/// What: (1) hot registry; (2) `503 index_restore_failed` / `404` for the two
/// verdicts reachable without attempting a load, via the shared
/// [`super::degraded::residency_miss_response`] builder; (3)
/// `503 embedder_initializing` when no embedder is installed yet, since
/// rebuilding the vector lane needs one; (4) `get_or_load_index`, whose
/// per-index loading gate serialises concurrent callers so N simultaneous
/// requests drive at most one restore — the losers re-check the hot registry
/// after the gate and get the handle the winner registered. Before (4), an
/// index parked by a warm-boot probe stall (#12365) must answer a bounded
/// re-probe; a still-stalled root renders `503 index_loading`. #12810: a
/// failed or unknown id whose restore is in flight renders `503 index_loading`
/// in place of (2), and a restore that outlasts its deadline is
/// `index_loading`, never a failure. #12827: a cold, not-failed id with a
/// restore in flight waits on the gate in (4) instead.
///
/// A failed load NEVER yields `Ok`: `RestoreFailed` and `NotFound` render the
/// residency verdict, and a load still in flight renders
/// `503 index_loading` with `retry_after_secs`. Callers propagate with `?`
/// before touching the index, so a write against an index that could not be
/// loaded is refused rather than reported as applied.
///
/// Test: `cold_parked_index_accepts_a_write_by_driving_the_load`,
/// `write_against_an_unloadable_cold_index_fails_loudly`,
/// `concurrent_writes_on_a_cold_index_both_land_in_one_loaded_index`,
/// `probe_skipped_index_waits_for_its_volume_then_loads`,
/// `restore_outlasting_the_deadline_answers_loading_then_serves`,
/// `concurrent_caller_waits_on_gate_while_restore_in_flight_12827`,
/// `query_behind_a_gate_holding_write_answers_loading_not_timeout_13392`.
pub(super) async fn resolve_or_load_index(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
) -> Result<Arc<IndexHandle>, (StatusCode, Json<serde_json::Value>)> {
    resolve_or_load_index_as(state, index_id, LoadMode::Full).await
}

/// [`resolve_or_load_index`] with an explicit [`LoadMode`] (#14528).
///
/// Why: a session start loads its index through the same gate, so concurrent
/// starts and a racing query share one load, but starts no repair with it.
/// Test: `concurrent_opens_load_once_and_queue_nothing`.
pub(super) async fn resolve_or_load_index_as(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    mode: LoadMode,
) -> Result<Arc<IndexHandle>, (StatusCode, Json<serde_json::Value>)> {
    resolve_or_load(state, index_id, None, mode).await
}

/// [`resolve_or_load_index`] for a session warm (#14194).
///
/// Why: same gate, same restore, so a search joins it; but a warm is a guess
/// and must leave no failed mark behind. It also runs at a session start, so it
/// starts no repair (#14528).
/// What: a restore this call starts raises `failed` instead of marking the id
/// failed, and answers `index_loading` with the cold entry kept. An index with
/// no corpus file on disk is not restored: a restore would create an empty one,
/// for example under the empty mount point of an absent volume.
/// The load is [`LoadMode::OpenOnly`]: the first real use starts the rest.
/// Test: `a_warm_that_cannot_restore_leaves_a_later_search_its_try`,
/// `a_broken_corpus_during_a_warm_is_not_latched`,
/// `a_warm_restore_leaves_the_owed_work_to_the_first_use_14528`.
pub(super) async fn resolve_or_load_for_warm(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    failed: &Arc<AtomicBool>,
) -> Result<Arc<IndexHandle>, (StatusCode, Json<serde_json::Value>)> {
    let failed = Some(Arc::clone(failed));
    resolve_or_load(state, index_id, failed, LoadMode::OpenOnly).await
}

/// Restore `entry` for a session warm; a failure raises `failed` (#14194).
///
/// Why: one failure must still latch. An open that finds a damaged corpus
/// moves the file aside (#4227), so a later search would create an empty one
/// and answer from it as healthy. A search's own restore latches there too.
/// What: with the file there before and gone after, in a storage directory that
/// still exists, the id is marked failed. Any other failure keeps the entry.
/// Test: `a_damaged_corpus_found_by_a_warm_is_refused_not_emptied`,
/// `a_broken_corpus_during_a_warm_is_not_latched`.
async fn restore_for_warm(
    state: &Arc<SearchAppState>,
    embedder: &Arc<dyn crate::core::embed::Embedder>,
    entry: PersistedIndex,
    failed: Arc<AtomicBool>,
    mode: LoadMode,
) {
    let Some(corpus) = corpus_on_disk(&entry) else {
        failed.store(true, Ordering::Relaxed);
        return;
    };
    let id = IndexId::new(entry.id.clone());
    {
        let _mark = state
            .cold_store
            .begin_warm_restore(&id, Arc::clone(&failed));
        restore_index_on_demand_as(state, embedder, entry, mode).await;
    }
    let moved_aside = !corpus.exists() && corpus.parent().is_some_and(|dir| dir.exists());
    if failed.load(Ordering::Relaxed) && moved_aside {
        state.cold_store.mark_failed(&id);
    }
}

/// `entry`'s corpus file when root and file exist. Creates nothing under the
/// root.
fn corpus_on_disk(entry: &PersistedIndex) -> Option<std::path::PathBuf> {
    let path = if entry.colocated {
        let dir = crate::service::colocated_storage::COLOCATED_DIR_NAME;
        let file = crate::service::storage_layout::REDB_FILE;
        Some(entry.root_path.join(dir).join(file))
    } else {
        crate::service::persistence::corpus_redb_path_for_entry(entry).ok()
    };
    path.filter(|p| entry.root_path.exists() && p.exists())
}

/// The one resolver behind both entry points; `warm` is the warm's flag.
async fn resolve_or_load(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    warm: Option<Arc<AtomicBool>>,
    mode: LoadMode,
) -> Result<Arc<IndexHandle>, (StatusCode, Json<serde_json::Value>)> {
    // #9169: a parked id is refused even while still resident, never redirected.
    if let Some(refusal) = super::project_park::parked_refusal_json(state, &index_id.0).await {
        return Err(refusal);
    }
    // Hot path first — a warm index never pays for the embedder check.
    if let Some(handle) = state.registry.get(index_id) {
        return Ok(handle);
    }
    // #1106 / #5061: permanently-failed and genuinely-unknown are the two
    // residency verdicts reachable without attempting a load. The remaining
    // verdict (`index_not_resident`) is unreachable from here by construction:
    // a cold-but-not-failed index falls through to the lazy load below.
    if state.cold_store.is_failed(index_id) || !state.cold_store.contains(index_id) {
        // #12810: a restore still running (a warm-boot restore not yet parked,
        // or one detached past its deadline) is arriving, not absent or failed.
        // #12827: checked only here; a cold, not-failed id waits on the loading
        // gate below and takes the in-flight restore's handle.
        if state.cold_store.is_restore_in_flight(index_id) {
            return Err(index_loading_response(
                index_id,
                warmboot_index_timeout().as_secs(),
                RESTORE_RUNNING,
            ));
        }
        return Err(super::degraded::residency_miss_response(
            &state.cold_store,
            index_id,
        ));
    }
    // #14256: read once; a load that finishes later removes the entry.
    let parked_by = state.cold_store.park_reason(index_id);
    // #14194: before the refusal check below, whose path helper creates the
    // storage directory. Bounded, since the volume may be stalled.
    if let (Some(failed), Some(entry)) = (&warm, state.cold_store.get_persisted(index_id)) {
        let wait = volume_probe_timeout();
        let probe = tokio::task::spawn_blocking(move || corpus_on_disk(&entry).is_some());
        if !matches!(tokio::time::timeout(wait, probe).await, Ok(Ok(true))) {
            failed.store(true, Ordering::Relaxed);
            return Err(index_loading_response(
                index_id,
                wait.as_secs(),
                &parked_and(parked_by, "its volume does not answer"),
            ));
        }
    }
    // #12819: answer before running a restore whose corpus open is refused.
    if let Some(retry_after) = super::corpus_refusal::corpus_open_refused(state, index_id).await {
        return Err(index_loading_response(
            index_id,
            retry_after,
            &parked_and(
                parked_by,
                "an earlier open of its corpus is still running (a slow open, or a \
                 repair after an unclean shutdown)",
            ),
        ));
    }
    let Some(embedder) = state.current_embedder().await else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "embedder_initializing",
                // #5061: every 5xx on this path carries `retryable` and
                // `index_id`. A client branching on `retryable` must never meet
                // a body that omits it — absent reads as undefined, and both
                // interpretations are wrong for some state.
                "index_id": index_id.0,
                "retryable": true,
                "message": "embedder not yet ready — retry after /health reports embedder:ready",
            })),
        ));
    };
    // #12365: a probe-skipped index loads only once its root answers a stat;
    // a still-stalled volume gets a retryable 503 and stays parked.
    if let Some(entry) = state.cold_store.get_persisted(index_id) {
        if state.cold_store.is_probe_skipped(index_id) && !root_answers(&entry.root_path).await {
            return Err(index_loading_response(
                index_id,
                volume_probe_timeout().as_secs(),
                &parked_and(parked_by, "its volume still does not answer"),
            ));
        }
    }
    let s = Arc::clone(state);
    // #13392: inside a query the gate wait shares that budget; a write or
    // reload (no query deadline) keeps the unbounded gate wait.
    let gate_wait = if query_timings::remaining().is_some() {
        GateWait::SharesTimeout
    } else {
        GateWait::Unbounded
    };
    let load_result = get_or_load_index_with_gate_wait(
        index_id,
        &state.registry,
        &state.cold_store,
        // #13387: answer `index_loading` before the query deadline fires.
        lazy_load_wait(),
        gate_wait,
        move |entry| async move {
            #[cfg(test)]
            test_cold_load_delay(&entry.id).await;
            let e = Arc::clone(&embedder);
            // #12810: one restore per id. The guard moves into the blocking
            // closure, so it is held until a restore detached past its
            // deadline really ends; a caller meanwhile gets `index_loading`.
            let id = IndexId::new(entry.id.clone());
            let Some(in_flight) = s.cold_store.begin_restore(&id) else {
                return LazyRestoreOutcome::StillRunning;
            };
            // #12810: a timeout maps to `StillRunning` (retryable), a panic to
            // `Failed`; see `LazyRestoreOutcome`'s `From` impl.
            let warm_flag = warm.clone();
            let outcome = LazyRestoreOutcome::from(
                restore_one_index_bounded(entry, move |en| async move {
                    let _in_flight = in_flight;
                    #[cfg(test)]
                    test_detached_restore_delay(&en.id);
                    match warm_flag {
                        Some(failed) => restore_for_warm(&s, &e, en, failed, mode).await,
                        None => restore_index_on_demand_as(&s, &e, en, mode).await,
                    }
                })
                .await,
            );
            match (outcome, warm) {
                // #14194: a panic would latch in the loader, past the mark.
                (LazyRestoreOutcome::Failed, Some(failed)) => {
                    failed.store(true, Ordering::Relaxed);
                    LazyRestoreOutcome::StillRunning
                }
                (outcome, _) => outcome,
            }
        },
    )
    .await;
    match load_result {
        Ok(handle) => Ok(handle),
        // #5061: both terminal load outcomes are residency verdicts and go
        // through the shared builder. `RestoreFailed` lands on its
        // `index_restore_failed` arm rather than a 404 because BOTH paths that
        // produce this variant guarantee the entry is in the failed set —
        // `loader.rs` returns it *because* `is_failed` is already true, or
        // calls `mark_failed` immediately before returning it.
        Err(LazyLoadError::NotFound) | Err(LazyLoadError::RestoreFailed) => Err(
            super::degraded::residency_miss_response(&state.cold_store, index_id),
        ),
        // A load in flight is not a residency miss — the index is neither
        // absent nor failed, it is arriving. Its own body carries the same
        // `retryable` / `index_id` contract.
        Err(LazyLoadError::Loading { retry_after_secs }) => Err(index_loading_response(
            index_id,
            retry_after_secs,
            &parked_and(parked_by, "it is not loaded yet"),
        )),
    }
}

/// A handle to read from, for typeahead, similar code, call chain and chat.
///
/// Why: these answered "not resident, retryable" for an unloaded index and
/// never started the load, so a retry failed until somebody searched. They
/// also read a corpus that did not open, or that migrates, as an empty one.
/// What: a resident handle at once; otherwise [`load_for_read`]. Then
/// [`refuse_if_unreadable`].
/// Test: `repeating_typeahead_loads_a_parked_index`,
/// `repeating_similar_loads_a_parked_index`,
/// `repeating_call_chain_loads_a_parked_index`,
/// `repeating_chat_loads_a_parked_index`,
/// `every_read_refuses_an_index_whose_corpus_did_not_open`.
pub(crate) async fn index_for_read(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
) -> Result<Arc<IndexHandle>, (StatusCode, serde_json::Value)> {
    let handle = match state.registry.get(index_id) {
        Some(handle) => handle,
        None => load_for_read(state, index_id).await?,
    };
    refuse_if_unreadable(index_id, &handle).await?;
    Ok(handle)
}

/// Load a parked index for one read, always within a limit.
///
/// Why: call chain and chat run without the admission slot and the deadline
/// that a query method has, and a load outside a query waits for the loading
/// gate without a limit.
/// What: inside a query, [`resolve_or_load_index`] shares its budget. Outside
/// one, the load takes an admission slot and runs under the same query
/// deadline; an expiry is `503 index_loading`, and the restore goes on. A
/// loaded index gets its watcher, as after a search.
/// Test: `chat_does_not_wait_out_a_slow_load`,
/// `repeating_call_chain_loads_a_parked_index`.
async fn load_for_read(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
) -> Result<Arc<IndexHandle>, (StatusCode, serde_json::Value)> {
    // #14256: read before the load; a load that finishes removes the entry.
    let parked_by = state.cold_store.park_reason(index_id);
    let load = async {
        let handle = resolve_or_load_index(state, index_id)
            .await
            .map_err(|(status, body)| (status, body.0))?;
        if !super::degraded::is_corpus_failed(&handle).await {
            super::residency_pull::resume_watcher(state, &handle).await;
        }
        Ok::<_, (StatusCode, serde_json::Value)>(handle)
    };
    if query_timings::remaining().is_some() {
        return load.await;
    }
    let _permit = crate::service::concurrency::admit(&state.query_limiter).await?;
    with_query_deadline(&state.query_timeout, load)
        .await
        .unwrap_or_else(|_expired| {
            let hint = state.query_timeout.timeout.as_secs().max(1);
            // #14545: an expired load is still arriving, as the `Loading` arm says.
            let why = parked_and(parked_by, "it is not loaded yet");
            let (status, body) = index_loading_response(index_id, hint, &why);
            Err((status, body.0))
        })
}

/// `Err` when the corpus of `handle` did not open or a migration rebuilds it.
///
/// Why: both leave empty maps, which read as "nothing found".
/// What: the two `503` bodies that search answers.
/// Test: `every_read_refuses_an_index_whose_corpus_did_not_open`,
/// `every_read_refuses_an_index_during_a_migration`.
pub(super) async fn refuse_if_unreadable(
    index_id: &IndexId,
    handle: &IndexHandle,
) -> Result<(), (StatusCode, serde_json::Value)> {
    let failed = super::degraded::corpus_failure_response(&index_id.0, handle).await;
    let refusal = match failed {
        Some(refusal) => Some(refusal),
        None => super::degraded::migration_refusal(&index_id.0, handle).await,
    };
    match refusal {
        Some((status, body)) => Err((status, body.0)),
        None => Ok(()),
    }
}

/// How long before the query deadline a lazy load gives up waiting, so the
/// `index_loading` answer is rendered before the deadline cancels the query.
const LOADING_ANSWER_MARGIN: Duration = Duration::from_secs(1);

/// How long one request waits on a lazy load before answering `index_loading`.
///
/// Why (#13387): the wait was `cold_reload_timeout()` alone. When the restore
/// bound exceeded the query deadline, the deadline fired first and the query
/// ended `query_timeout` at stage=resolve instead of the retryable 503.
/// What: `cold_reload_timeout()`, capped inside an interactive query at the
/// time left before its deadline minus [`LOADING_ANSWER_MARGIN`]. The restore
/// bound is not folded in here: `restore_one_index_bounded` already applies it
/// inside the load, and a second timer of the same length would race it and
/// drop its slow-volume warning. The effective wait is the minimum of all
/// three. Outside a query (the write endpoints) the wait is unchanged. On
/// expiry the detached restore keeps running and registers the index.
/// Test: `first_query_past_the_deadline_answers_loading_not_timeout_13387`.
fn lazy_load_wait() -> Duration {
    let wait = cold_reload_timeout();
    match query_timings::remaining() {
        Some(left) => wait.min(left.saturating_sub(LOADING_ANSWER_MARGIN)),
        None => wait,
    }
}

/// Why an id with a restore running and no usable cold entry cannot answer.
// #14256: no park reason applies to it.
pub(super) const RESTORE_RUNNING: &str = "a load of it is already running";

/// `now` after the rule that parked the index, when one is recorded (#14256).
fn parked_and(parked_by: Option<ColdReason>, now: &str) -> String {
    match parked_by {
        Some(reason) => format!("{}, and {now}", reason.describe()),
        None => now.to_owned(),
    }
}

/// The `503 index_loading` body: the index is arriving, retry after the hint.
///
/// What: `why` is the clause the `message` gives as the cause (#14256). The
/// MCP bridge shows `message` as its text.
/// Test: `a_refused_search_names_the_park_reason_and_the_retry_time`,
/// `the_mcp_text_of_a_refused_search_names_the_park_reason_and_the_retry_time`.
// #13265: `pub(super)` so a create during a restore answers the same body.
pub(super) fn index_loading_response(
    index_id: &IndexId,
    retry_after_secs: u64,
    why: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_loading",
            "index_id": index_id.0,
            "retryable": true,
            "retry_after_secs": retry_after_secs,
            // #14256: names the actual cause of this refusal.
            "message": format!(
                "index '{}' cannot answer yet: {why}. Retry after {retry_after_secs} s.",
                index_id.0
            ),
        })),
    )
}

/// #10195 test hook: an extra cold-load cost for one index id, so a test can
/// prove `latency_ms` spans the load without a slow fixture.
#[cfg(test)]
pub(super) static TEST_COLD_LOAD_DELAY: std::sync::Mutex<Option<(String, std::time::Duration)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
async fn test_cold_load_delay(id: &str) {
    let delay = TEST_COLD_LOAD_DELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(armed, _)| armed == id)
        .map(|(_, d)| *d);
    if let Some(d) = delay {
        tokio::time::sleep(d).await;
    }
}

/// #12810 test hook: a blocking cost INSIDE the bounded (detached) restore for
/// one index id, so a test can make the restore outlast the warm-boot deadline.
#[cfg(test)]
pub(super) static TEST_DETACHED_RESTORE_DELAY: std::sync::Mutex<
    Option<(String, std::time::Duration)>,
> = std::sync::Mutex::new(None);

/// #12810 test hook: how many detached restores started for the armed id.
#[cfg(test)]
pub(super) static TEST_DETACHED_RESTORE_STARTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// An armed index id and the receiver its restore blocks on.
#[cfg(test)]
pub(super) type RestoreHold = Option<(String, std::sync::mpsc::Receiver<()>)>;

/// #13387 test hook: holds the detached restore for one index id until the
/// test sends on, or drops, the paired sender, so no sleep sets the timing.
#[cfg(test)]
pub(super) static TEST_DETACHED_RESTORE_HOLD: std::sync::Mutex<RestoreHold> =
    std::sync::Mutex::new(None);

/// Runs on the blocking-pool thread, so it blocks with `std::thread::sleep`.
#[cfg(test)]
fn test_detached_restore_delay(id: &str) {
    let held = {
        let mut slot = TEST_DETACHED_RESTORE_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(armed, _)| armed == id) {
            slot.take().map(|(_, release)| release)
        } else {
            None
        }
    };
    if let Some(release) = held {
        TEST_DETACHED_RESTORE_STARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // A send or a dropped sender both release the restore.
        let _ = release.recv();
    }
    let delay = TEST_DETACHED_RESTORE_DELAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(armed, _)| armed == id)
        .map(|(_, d)| *d);
    if let Some(d) = delay {
        TEST_DETACHED_RESTORE_STARTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(d);
    }
}
