//! Session-based warming: the request, the bookkeeping and the status (#14194).
//!
//! Why: a session's first search pays for whatever idle eviction or cold
//! parking dropped. A session knows its index at its start, so the daemon can
//! ready that index in the background, without preloading every other one.
//! What: [`SessionWarm`] holds one row per requested id; [`session_start_report`]
//! answers `search.warm.start` when it carries `index_ids`; the work itself is
//! in `session_warm_run`. Nothing on the search path reads this state.
//! Off unless [`SESSION_WARM_ENV`] is on in the daemon's environment.
//! Test: `session_warm_tests.rs`.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use super::state::SearchAppState;

/// Env var: `1`, `true` or `on` enables session warming. Read at daemon start.
pub(crate) const SESSION_WARM_ENV: &str = "TRUSTY_SESSION_WARM";
/// Most indexes one request may warm, the vector sibling included.
pub(crate) const MAX_SESSION_WARM_IDS: usize = 2;
/// Most indexes warming at once, over all requests.
pub(crate) const SESSION_WARM_CONCURRENCY: usize = 2;
/// Finished rows kept for the status; the oldest go first.
const MAX_FINISHED_ROWS: usize = 64;

/// `true` for the spellings that switch session warming on.
/// Test: `the_switch_is_off_unless_spelled_on`.
pub(crate) fn switch_on(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
    })
}

/// Where one id stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionWarmState {
    /// Accepted, waiting for a free slot.
    Queued,
    /// Being restored or rehydrated, possibly past the wait.
    Loading,
    /// Ready for a search; the normal idle clock runs.
    Warmed,
    /// Deliberately not loaded; `reason` says why.
    Skipped,
    /// The load was tried and failed; `reason` says why.
    Failed,
}

#[derive(Debug)]
struct Row {
    state: SessionWarmState,
    reason: Option<String>,
    /// A task is following this id, so a repeated request joins it.
    active: bool,
    queued_at: Instant,
    started_at: Option<Instant>,
    finished_at: Option<Instant>,
}

/// The embed that starts the sidecar, once per burst.
#[derive(Debug, Default)]
struct EmbedKick {
    /// The current burst has asked for its embed.
    asked: bool,
    outcome: Option<(&'static str, Option<String>, u64)>,
}

/// Per-id progress of every session warm.
///
/// Why: concurrent sessions ask for the same ids, so one shared object decides
/// what is already under way.
/// What: std `Mutex`es, never held across an await, plus the semaphore that
/// bounds the loads. `admission` serialises the resident-cap decision.
/// Test: `session_warm_tests.rs`.
pub(crate) struct SessionWarm {
    enabled: AtomicBool,
    rows: Mutex<BTreeMap<String, Row>>,
    embed: Mutex<EmbedKick>,
    pub(super) admission: Mutex<()>,
    pub(super) slots: Arc<Semaphore>,
}

impl Default for SessionWarm {
    fn default() -> Self {
        Self {
            enabled: AtomicBool::new(switch_on(std::env::var(SESSION_WARM_ENV).ok().as_deref())),
            rows: Mutex::new(BTreeMap::new()),
            embed: Mutex::new(EmbedKick::default()),
            admission: Mutex::new(()),
            slots: Arc::new(Semaphore::new(SESSION_WARM_CONCURRENCY)),
        }
    }
}

impl SessionWarm {
    fn rows(&self) -> MutexGuard<'_, BTreeMap<String, Row>> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn embed(&self) -> MutexGuard<'_, EmbedKick> {
        self.embed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set the switch without touching the environment (tests only).
    #[cfg(test)]
    pub(crate) fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// Queue `id` unless a task already follows it; `true` when queued.
    /// Test: `ten_requests_for_one_id_do_one_rehydrate`.
    pub(super) fn enqueue(&self, id: &str) -> bool {
        let mut rows = self.rows();
        if rows.get(id).is_some_and(|r| r.active) {
            return false;
        }
        rows.insert(
            id.to_string(),
            Row {
                state: SessionWarmState::Queued,
                reason: None,
                active: true,
                queued_at: Instant::now(),
                started_at: None,
                finished_at: None,
            },
        );
        true
    }

    /// `true` while `id` is being loaded. The idle and residency tickers skip
    /// such an index, so a load is not undone midway; there is no pin after it.
    /// Test: `a_warmed_index_is_evicted_after_its_idle_window`.
    pub(crate) fn is_loading(&self, id: &str) -> bool {
        self.rows()
            .get(id)
            .is_some_and(|r| r.active && r.state == SessionWarmState::Loading)
    }

    /// Every id a task is loading now.
    pub(super) fn loading_ids(&self) -> HashSet<String> {
        self.rows()
            .iter()
            .filter(|(_, r)| r.active && r.state == SessionWarmState::Loading)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Mark `id` loading; the first call starts its clock.
    pub(super) fn loading(&self, id: &str, reason: Option<String>) {
        if let Some(row) = self.rows().get_mut(id) {
            row.state = SessionWarmState::Loading;
            row.reason = reason;
            row.started_at.get_or_insert_with(Instant::now);
        }
    }

    /// Stop following `id` with its verdict. `Loading` is a legal verdict: the
    /// detached load outlasted the time a task follows it.
    ///
    /// What: a no-op when `id` is no longer active, so the panic guard cannot
    /// overwrite a verdict. The last active id ends the burst.
    /// Test: `the_embedder_starts_once_per_burst`.
    pub(super) fn finish(&self, id: &str, state: SessionWarmState, reason: Option<String>) {
        let mut rows = self.rows();
        let Some(row) = rows.get_mut(id).filter(|r| r.active) else {
            return;
        };
        row.active = false;
        row.state = state;
        row.reason = reason;
        row.finished_at = Some(Instant::now());
        if rows.values().all(|r| !r.active) {
            self.embed().asked = false;
        }
        while rows.values().filter(|r| !r.active).count() > MAX_FINISHED_ROWS {
            let oldest = rows
                .iter()
                .filter(|(_, r)| !r.active)
                .min_by_key(|(_, r)| r.finished_at)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else { break };
            rows.remove(&oldest);
        }
    }

    /// `true` for the first caller in a burst: that one does the embed.
    pub(super) fn claim_embed(&self) -> bool {
        !std::mem::replace(&mut self.embed().asked, true)
    }

    pub(super) fn embed_done(&self, error: Option<String>, took_ms: u64) {
        let state = if error.is_some() { "failed" } else { "ready" };
        self.embed().outcome = Some((state, error, took_ms));
    }

    /// The `session` object of `search.warm.status`.
    ///
    /// What: the switch, one row per id, and the last embedder start. `took_ms`
    /// runs from the load's start to its end, or to now while it loads;
    /// `waited_ms` is the time spent queued.
    /// Test: `the_status_names_each_outcome_with_its_reason_and_time`.
    pub(super) fn status(&self) -> Value {
        let ms = |from: Instant, to: Instant| {
            u64::try_from(to.saturating_duration_since(from).as_millis()).unwrap_or(u64::MAX)
        };
        let now = Instant::now();
        let rows: Vec<Value> = self
            .rows()
            .iter()
            .map(|(id, r)| {
                let end = r.finished_at.unwrap_or(now);
                json!({
                    "index_id": id,
                    "state": r.state,
                    "reason": r.reason,
                    "waited_ms": ms(r.queued_at, r.started_at.unwrap_or(end)),
                    "took_ms": r.started_at.map(|s| ms(s, end)),
                })
            })
            .collect();
        let embedder =
            self.embed().outcome.as_ref().map(
                |(state, error, took)| json!({ "state": state, "error": error, "took_ms": took }),
            );
        json!({
            "enabled": self.enabled.load(Ordering::Relaxed),
            "indexes": rows,
            "embedder": embedder,
        })
    }
}

/// `search.warm.start` with an id list: queue those ids and answer at once.
///
/// Why: see the module doc.
/// What: `400 invalid_warm_request` for an empty list, a blank id or more than
/// [`MAX_SESSION_WARM_IDS`] distinct ids, or `extras` (a window or concurrency
/// sent along) — an empty list must never fall
/// through to the warm-everything form. With the switch off nothing is queued
/// and the body says `enabled: false`. Otherwise each id not already under way
/// is queued; `queued` and `joined` name them. Unknown ids are accepted here
/// and reported as skipped in the status.
/// Test: `a_list_is_validated_before_anything_runs`,
/// `the_switch_off_queues_nothing`, `a_second_request_adds_its_ids`.
pub(super) fn session_start_report(
    state: &Arc<SearchAppState>,
    ids: Vec<String>,
    extras: bool,
) -> Result<Value, (StatusCode, Value)> {
    let mut seen = HashSet::new();
    let ids: Vec<String> = ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    if extras
        || ids.is_empty()
        || ids.len() > MAX_SESSION_WARM_IDS
        || ids.iter().any(|i| i.trim().is_empty())
    {
        return Err((
            StatusCode::BAD_REQUEST,
            json!({
                "error": "invalid_warm_request",
                "retryable": false,
                "max_index_ids": MAX_SESSION_WARM_IDS,
                "message": format!(
                    "index_ids takes 1 to {MAX_SESSION_WARM_IDS} non-empty index ids; \
                     without window_secs or concurrency; leave it out to warm every index"
                ),
            }),
        ));
    }
    let session = &state.warm.session;
    let enabled = session.enabled.load(Ordering::Relaxed);
    let (queued, joined): (Vec<String>, Vec<String>) = if enabled {
        ids.into_iter().partition(|id| session.enqueue(id))
    } else {
        (Vec::new(), Vec::new())
    };
    let body = json!({
        "enabled": enabled,
        "queued": queued,
        "joined": joined,
        "max_index_ids": MAX_SESSION_WARM_IDS,
        "status_route": "/warm/status",
    });
    if !queued.is_empty() {
        let may_add_sibling = queued.len() + joined.len() < MAX_SESSION_WARM_IDS;
        super::session_warm_run::spawn(state, queued, may_add_sibling);
    }
    Ok(body)
}

#[cfg(test)]
#[path = "session_warm_tests.rs"]
mod session_warm_tests;
