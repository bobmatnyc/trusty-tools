//! The work behind a session warm: ready one index at a time per slot (#14194).
//!
//! Why: split from `session_warm` so the bookkeeping and the loading each stay
//! readable. Loading goes through the paths a search uses
//! (`resolve_or_load_index`, `warm_corpus`), so a search that arrives midway
//! joins the same restore or rehydrate and keeps its own deadline.
//! What: [`spawn`] starts one task per id; each checks the memory ceiling and
//! the resident cap, loads, rehydrates, starts the embedder and stamps the
//! index as used. It never reindexes, creates, unparks or evicts anything.
//! Test: `session_warm_tests.rs`.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use serde_json::Value;

use super::index_resolve::resolve_or_load_index;
use super::session_warm::SessionWarmState;
use super::state::SearchAppState;
use super::warm_all::{WarmConfig, WarmStartRequest};
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::persistence::PersistedIndex;

/// How often a task re-checks a restore that outlasted the load wait.
const RESTORE_POLL: Duration = Duration::from_millis(250);
/// How long a parked index waits for the daemon's embedder to be installed; its
/// restore needs one, and a session often starts just after the daemon.
const EMBEDDER_INSTALL_WAIT: Duration = Duration::from_secs(60);
/// Bound on the embed that starts the sidecar.
const EMBED_TIMEOUT: Duration = Duration::from_secs(120);

/// A verdict other than "warmed".
type Verdict = (SessionWarmState, String);

fn skipped(why: impl Into<String>) -> Verdict {
    (SessionWarmState::Skipped, why.into())
}

fn failed(why: impl Into<String>) -> Verdict {
    (SessionWarmState::Failed, why.into())
}

/// Warm `ids` in the background, plus the vector sibling when allowed.
///
/// What: the requested ids start first. The sibling is resolved after them,
/// off the caller's path: that reads the registry file and may wait on a busy
/// sibling's lock, which must not hold up the session's own index.
/// Test: `a_vectorless_pin_warms_its_sibling_and_no_third_index`,
/// `a_busy_sibling_does_not_hold_up_the_pin`,
/// `a_second_request_adds_its_ids`.
pub(super) fn spawn(state: &Arc<SearchAppState>, ids: Vec<String>, may_add_sibling: bool) {
    let pin = ids.first().filter(|_| may_add_sibling).cloned();
    for id in ids {
        tokio::spawn(follow(Arc::clone(state), id));
    }
    let Some(pin) = pin.map(IndexId::new) else {
        return;
    };
    let state = Arc::clone(state);
    tokio::spawn(async move {
        if let Some(sibling) = super::facet_route::sibling_to_warm(&state, &pin).await {
            if state.warm.session.enqueue(&sibling.0) {
                follow(state, sibling.0).await;
            }
        }
    });
}

/// Run one id to a verdict; a panic is a failed row, never a stuck one.
async fn follow(state: Arc<SearchAppState>, id: String) {
    let worker = tokio::spawn({
        let (state, id) = (Arc::clone(&state), id.clone());
        async move { warm_in_slot(&state, &id).await }
    });
    let (verdict, reason) = match worker.await {
        Ok(Ok(())) => (SessionWarmState::Warmed, None),
        Ok(Err((verdict, why))) => (verdict, Some(why)),
        Err(e) => (
            SessionWarmState::Failed,
            Some(format!("the warm task ended abnormally: {e}")),
        ),
    };
    match &reason {
        None => tracing::info!("session-warm: index '{id}' is ready"),
        Some(why) => tracing::info!("session-warm: index '{id}' {verdict:?}: {why}"),
    }
    state.warm.session.finish(&id, verdict, reason);
}

/// Wait for a slot, check the limits, then load within the per-index bound.
///
/// What: the slot is held until the load really ended or the bound passed, so
/// a restore that outlives its wait still counts as one of the two. Past the
/// bound the verdict is `Loading`: the detached load goes on by itself.
/// Test: `a_slow_restore_is_loading_then_warmed`,
/// `at_most_two_indexes_load_at_once`,
/// `a_load_past_the_bound_stays_loading`.
async fn warm_in_slot(state: &Arc<SearchAppState>, id: &str) -> Result<(), Verdict> {
    let index_id = IndexId::new(id.to_string());
    let session = &state.warm.session;
    await_embedder_install(state, &index_id).await;
    let _slot = Arc::clone(&session.slots)
        .acquire_owned()
        .await
        .map_err(|e| failed(format!("no warm slot: {e}")))?;
    let config = WarmConfig::resolve(&WarmStartRequest::default()).map_err(failed)?;
    check_memory(config.max_rss_mb, state.warm.rss_mb()).map_err(skipped)?;
    admit(state, &index_id).map_err(skipped)?;
    match tokio::time::timeout(config.index_timeout, make_ready(state, &index_id)).await {
        Ok(verdict) => verdict,
        Err(_) => Err((
            SessionWarmState::Loading,
            format!(
                "still loading after {}s; the load goes on, the warm no longer follows it",
                config.index_timeout.as_secs()
            ),
        )),
    }
}

/// Give a cold-parked index's restore the embedder it needs (bounded).
async fn await_embedder_install(state: &SearchAppState, id: &IndexId) {
    if state.registry.get(id).is_none() && state.cold_store.contains(id) {
        let mut ready = state.embedder_ready.clone();
        let _ = tokio::time::timeout(EMBEDDER_INSTALL_WAIT, ready.wait_for(|r| *r)).await;
    }
}

/// The memory ceiling, checked before every index. Unreadable RSS is refused;
/// `None` is an operator who disabled the ceiling.
/// Test: `the_memory_ceiling_skips_and_loads_nothing`.
pub(super) fn check_memory(max: Option<u64>, rss: Option<u64>) -> Result<(), String> {
    match (max, rss) {
        (None, _) => Ok(()),
        (Some(max), Some(now)) if now < max => Ok(()),
        (Some(max), Some(now)) => Err(format!(
            "memory: daemon RSS {now} MB is at or past the warm ceiling {max} MB"
        )),
        (Some(max), None) => Err(format!(
            "memory: daemon RSS could not be read to check the warm ceiling {max} MB"
        )),
    }
}

/// Admit `id` under the resident cap and mark it loading, as one step.
///
/// Why: a warm must not make the residency sweep park an index someone uses.
/// What: a resident id, and one that cannot be loaded anyway, is admitted at
/// once; the resolver reports the latter. A parked id is admitted when it fits
/// the cap, counting the other parked ids loading now, or when every index the
/// sweep would then park is past its own idle window.
/// Test: `a_cap_full_of_active_indexes_skips_and_parks_nothing`,
/// `a_cap_with_an_idle_index_admits_the_warm`.
fn admit(state: &SearchAppState, id: &IndexId) -> Result<(), String> {
    let session = &state.warm.session;
    let _one = session.admission.lock().unwrap_or_else(|e| e.into_inner());
    if state.registry.get(id).is_none() {
        if let Some(entry) = state.cold_store.get_persisted(id) {
            check_room(state, entry)?;
        }
    }
    session.loading(&id.0, None);
    Ok(())
}

/// Would loading `entry` push out an index inside its idle window?
///
/// What: runs the sweep's own selection (`ids_to_park`) over the resident
/// indexes plus the ones being warmed, each stamped as used now.
fn check_room(state: &SearchAppState, entry: PersistedIndex) -> Result<(), String> {
    let cap = crate::service::lazy_loader::resolve_max_resident_indexes_for(state.machine_tier).cap;
    let Some(cap) = cap else {
        return Ok(());
    };
    let mut incoming = vec![entry];
    for id in state.warm.session.loading_ids() {
        let id = IndexId::new(id);
        if state.registry.get(&id).is_none() {
            incoming.extend(state.cold_store.get_persisted(&id));
        }
    }
    let resident = state.registry.list();
    if resident.len() + incoming.len() <= cap {
        return Ok(());
    }
    let full = format!("no room: the resident cap of {cap} is full");
    let entries = super::facet_route::registry_entries(state)
        .ok_or_else(|| format!("{full} and the index registry could not be read"))?;
    let mut ranked: Vec<PersistedIndex> = entries
        .into_iter()
        .filter(|e| resident.iter().any(|id| id.0 == e.id))
        .collect();
    let now = crate::core::project_map::now_unix();
    ranked.extend(incoming.into_iter().map(|mut e| {
        e.last_queried_unix = Some(now);
        e
    }));
    let members = state
        .residency_pins
        .members(
            std::time::Instant::now(),
            &super::residency_pins::registered_in(state),
        )
        .unwrap_or_default();
    for victim in crate::service::lazy_loader::ids_to_park(ranked, cap, &members) {
        if !is_past_idle_window(state, &victim.id) {
            return Err(format!("{full} and '{}' is still in use", victim.id));
        }
    }
    Ok(())
}

/// Is resident `id` past the idle window the eviction ticker applies to it?
///
/// What: `false`, so not evictable, when it is not resident, is warm-pinned,
/// has its lock held, or idle eviction is off.
fn is_past_idle_window(state: &SearchAppState, id: &str) -> bool {
    let base = crate::core::indexer::idle_evict_secs();
    if base == 0 || state.warm.is_pinned(id) {
        return false;
    }
    let Some(handle) = state.registry.get(&IndexId::new(id.to_string())) else {
        return false;
    };
    let past = match handle.indexer.try_read() {
        Ok(indexer) => indexer.idle_duration() >= indexer.cost_scaled_idle_threshold(base),
        Err(_) => false,
    };
    past
}

/// Load, rehydrate, start the embedder, stamp as used.
///
/// Test: `a_requested_evicted_index_becomes_resident_without_a_search`,
/// `a_requested_parked_index_is_restored_without_a_search`,
/// `an_unreadable_corpus_is_a_failed_row`.
async fn make_ready(state: &Arc<SearchAppState>, id: &IndexId) -> Result<(), Verdict> {
    let handle = load(state, id).await?;
    let corpus_error = {
        let refusal = super::degraded::corpus_failure_response(&id.0, &handle).await;
        refusal.map(|(_, Json(body))| error_code(&body))
    };
    if let Some(code) = corpus_error {
        return Err(failed(format!("the index has no readable corpus: {code}")));
    }
    start_embedder_once(state, id, &handle).await;
    crate::core::indexer::warm_corpus(&handle.indexer)
        .await
        .map_err(failed)?;
    // #14194: neither step above moves the idle clock, so without these the
    // next eviction tick or residency sweep would undo the warm.
    handle.indexer.read().await.touch_activity();
    super::query_stamp::record_query_stamp(state, id).await;
    Ok(())
}

fn error_code(body: &Value) -> String {
    body.get("error")
        .and_then(Value::as_str)
        .unwrap_or("load_failed")
        .to_string()
}

/// Resolve `id`, following a restore that outlasts the load wait.
///
/// What: `index_loading` with a restore in flight keeps the row `loading` and
/// polls until that restore ends; the caller owns the overall bound. With no
/// restore in flight (a stalled volume, a refused corpus open) it is skipped:
/// retrying is the first search's decision. A permanent restore failure is
/// `failed`; every other refusal (unknown, parked, no embedder) is `skipped`.
/// Test: `a_slow_restore_is_loading_then_warmed`,
/// `unknown_and_failed_ids_say_why_and_do_not_stop_the_other`,
/// `a_deliberately_parked_index_stays_parked`.
async fn load(state: &Arc<SearchAppState>, id: &IndexId) -> Result<Arc<IndexHandle>, Verdict> {
    let code = match resolve_or_load_index(state, id).await {
        Ok(handle) => return Ok(handle),
        Err((_, Json(body))) => error_code(&body),
    };
    if code == "index_restore_failed" {
        return Err(failed(code));
    }
    if code != "index_loading" {
        return Err(skipped(code));
    }
    let mut followed = false;
    while state.cold_store.is_restore_in_flight(id) {
        if !followed {
            followed = true;
            let why = "the restore outlasted the load wait and is still running";
            state.warm.session.loading(&id.0, Some(why.to_string()));
        }
        tokio::time::sleep(RESTORE_POLL).await;
    }
    match state.registry.get(id) {
        Some(handle) => Ok(handle),
        None if followed || state.cold_store.is_failed(id) => {
            Err(failed("the restore ended without loading the index"))
        }
        None => Err(skipped("index_loading: it cannot be restored right now")),
    }
}

/// Embed one short text so the sidecar runs before the first search.
///
/// Why: the sidecar shuts down when idle, and a query pays its start.
/// What: only for an index whose vector lane can answer, and once per burst.
/// Detached and bounded: a slow or failing embedder never holds up the index.
/// The text is unique, so no cache answers it without the sidecar.
/// Test: `the_embedder_starts_once_per_burst`,
/// `a_failing_embedder_leaves_the_index_warmed`.
async fn start_embedder_once(state: &Arc<SearchAppState>, id: &IndexId, handle: &IndexHandle) {
    let stages = handle.stages.read().await.clone();
    if super::degraded::vector_lane_unavailable(&id.0, handle, &stages).is_some()
        || !state.warm.session.claim_embed()
    {
        return;
    }
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let started = tokio::time::Instant::now();
        let text = format!("warm {}", uuid::Uuid::new_v4());
        let embed = async {
            if let Some(pool) = state.current_embed_pool().await {
                let lane = crate::service::embed_pool::RequestPriority::Background;
                return pool.embed(vec![text], lane).await.map(|_| ());
            }
            match state.current_embedder().await {
                Some(embedder) => embedder.embed(&text).await.map(|_| ()),
                None => Err(anyhow::anyhow!("no embedder is installed")),
            }
        };
        let error = match tokio::time::timeout(EMBED_TIMEOUT, embed).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(_) => Some(format!("no answer within {}s", EMBED_TIMEOUT.as_secs())),
        };
        if let Some(why) = &error {
            tracing::debug!("session-warm: the embedder did not start: {why}");
        }
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        state.warm.session.embed_done(error, took);
    });
}
