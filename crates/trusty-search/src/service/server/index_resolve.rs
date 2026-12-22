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
//! that did not happen.
//!
//! Test: `service::server::tests_5349`.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::Json;

use crate::core::indexer::query_timings;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::lazy_loader::{
    cold_reload_timeout, get_or_load_index_with_gate_wait, GateWait, LazyLoadError,
    LazyRestoreOutcome,
};
use crate::service::lazy_restore::restore_index_on_demand;
use crate::service::warm_boot::reprobe::root_answers;
use crate::service::warm_boot::{
    restore_one_index_bounded, volume_probe_timeout, warmboot_index_timeout,
};

use super::budget_admit::LoadAdmission;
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
    resolve_or_load_index_with(state, index_id, LoadAdmission::Request).await
}

/// [`resolve_or_load_index`] with an explicit budget admission mode.
///
/// Why (#14094 C2): a cold load claims resident-budget bytes before it runs.
/// A request may evict least-recently-queried indexes to fit; an active-set
/// pre-wake may not, since a pin is not a query.
/// What: as [`resolve_or_load_index`], plus the admission step just before
/// the load. A capacity refusal is the retryable `503 index_capacity` and the
/// load never starts. The reservation moves into the restore and is committed
/// as the index's charge only when the restore registered the index;
/// otherwise it drops and releases its bytes. After the load,
/// `budget_admit::settle_loaded` re-measures it and unloads it with the same
/// retryable 503 if it landed over the budget.
/// Test: `an_index_larger_than_the_budget_is_refused_as_too_large`,
/// `a_prewake_never_evicts_to_fit`, `capacity_error_renders_a_retryable_503`,
/// `a_load_measured_over_the_budget_is_unloaded_and_refused`.
pub(super) async fn resolve_or_load_index_with(
    state: &Arc<SearchAppState>,
    index_id: &IndexId,
    admission: LoadAdmission,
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
            ));
        }
        return Err(super::degraded::residency_miss_response(
            &state.cold_store,
            index_id,
        ));
    }
    // #12819: answer before running a restore whose corpus open is refused.
    if let Some(retry_after) = super::corpus_refusal::corpus_open_refused(state, index_id).await {
        return Err(index_loading_response(index_id, retry_after));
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
            ));
        }
    }
    // #14094 C2: claim budget bytes before the load; a refusal never loads.
    let admitted = super::budget_admit::admit_cold_load(state, index_id, admission)
        .await
        .map_err(|e| {
            tracing::info!(index_id = %index_id.0, "budget-admit: load refused: {e}");
            super::budget_admit::capacity_response(&e)
        })?;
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
            LazyRestoreOutcome::from(
                restore_one_index_bounded(entry, move |en| async move {
                    let _in_flight = in_flight;
                    #[cfg(test)]
                    test_detached_restore_delay(&en.id);
                    let loaded_id = IndexId::new(en.id.clone());
                    restore_index_on_demand(&s, &e, en).await;
                    // #14094 C2: charge only a load that registered the index,
                    // at the charge formula over its loaded chunk count; a
                    // failed one drops the reservation and frees its bytes.
                    // Committed here, in the detached restore, so a dropped
                    // request still leaves the load charged.
                    if let Some(admitted) = admitted {
                        if let Some(loaded) = s.registry.get(&loaded_id) {
                            let bytes = super::idle_budget_sweep::measured_chunks(&loaded)
                                .map(super::resident_budget::estimate_resident_bytes)
                                .unwrap_or(admitted.needed_bytes);
                            admitted.reservation.commit(bytes);
                        }
                    }
                })
                .await,
            )
        },
    )
    .await;
    match load_result {
        // #14094 review: re-measure every load this call waited on, its own or
        // a shared one, and take it back out if it landed over the budget.
        Ok(handle) => {
            super::budget_admit::settle_loaded(state, index_id, &handle, None, admission)
                .await
                .map_err(|e| {
                    tracing::info!(
                        index_id = %index_id.0,
                        "budget-admit: loaded index over the budget, unloaded: {e}"
                    );
                    super::budget_admit::capacity_response(&e)
                })?;
            Ok(handle)
        }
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
        Err(LazyLoadError::Loading { retry_after_secs }) => {
            Err(index_loading_response(index_id, retry_after_secs))
        }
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

/// The `503 index_loading` body: the index is arriving, retry after the hint.
// #13265: `pub(super)` so a create during a restore answers the same body.
pub(super) fn index_loading_response(
    index_id: &IndexId,
    retry_after_secs: u64,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "index_loading",
            "index_id": index_id.0,
            "retryable": true,
            "retry_after_secs": retry_after_secs,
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
