//! Query-idle eviction and resident-budget enforcement (#14094 C1-C3).
//!
//! Why: active-set pins kept 26 indexes resident against a cap of 16, and
//! watcher activity reset the idle clock the sweep read, so idle indexes
//! never left memory (brief ts-memory-growth-2026-12-22). This tick evicts an
//! index no real query has touched for the query-idle window, pins included,
//! and parks least-recently-queried indexes while the resident byte budget is
//! exceeded.
//! What: [`spawn_idle_budget_ticker`] runs [`run_idle_budget_tick_at`] every
//! [`IDLE_BUDGET_SWEEP_SECS`]. Each tick (1) refreshes the budget ledger from
//! the resident indexes' durable chunk counts, (2) evicts every index past
//! the query-idle window, (3) evicts LRQ indexes while over budget, then
//! (4) purges the allocator and samples RSS after a settle delay. Eviction is
//! a cold park ([`evict_index`]); an in-flight query, a running reindex or a
//! warm-all pin blocks it ([`never_evict`]).
//! Test: `query_idle_14094_tests`, `resident_budget_14094_tests`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use super::query_activity::{idle_since_unix, query_idle_evict_secs, query_idle_expired};
use super::resident_budget::estimate_resident_bytes;
use super::state::SearchAppState;
use crate::core::registry::IndexId;
use crate::service::persistence::PersistedIndex;

/// Cadence of the idle/budget tick. The query-idle window is hours by default,
/// so a minute of lag is immaterial; the bench sets the window to minutes.
pub(super) const IDLE_BUDGET_SWEEP_SECS: u64 = 60;

/// Delay before the post-eviction RSS sample.
///
/// Why (#14094 C3): the sweep's `rss_after_mb` was read straight after the
/// trim, before the macOS allocator returned freed regions, so it always read
/// before == after; the return lands 30-100 s later (brief section 3).
pub(super) const RSS_SETTLE_SECS: u64 = 100;

/// Why an index was evicted; the label is the logged `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EvictReason {
    /// No real query for the query-idle window.
    QueryIdle,
    /// The sweep found charges over the resident byte budget.
    BudgetSweep,
    /// A load needed room under the budget.
    BudgetAdmission,
}

impl EvictReason {
    pub(super) fn label(self) -> &'static str {
        match self {
            EvictReason::QueryIdle => "query_idle",
            EvictReason::BudgetSweep => "budget_sweep",
            EvictReason::BudgetAdmission => "budget_admission",
        }
    }
}

/// Why `id` must stay resident now, or `None` when it may be evicted.
///
/// What: an in-flight query, a `Running` reindex, or a warm-all pin (the
/// operator's explicit hold, the durable class of #14094 C1). An index whose
/// unsaved vector writes cannot be persisted is refused later by the park
/// itself (#6870).
/// Test: `an_in_flight_query_blocks_query_idle_eviction`,
/// `a_running_reindex_blocks_query_idle_eviction`.
pub(super) fn never_evict(state: &SearchAppState, id: &IndexId) -> Option<&'static str> {
    if state.query_activity.in_flight(&id.0) {
        Some("query_in_flight")
    } else if super::residency_sweep::reindex_running(state, id) {
        Some("reindex_running")
    } else if state.warm.is_pinned(&id.0) {
        Some("warm_pinned")
    } else {
        None
    }
}

/// The unix second `entry`'s query-idle clock runs from (see
/// [`idle_since_unix`]).
pub(super) fn idle_since(state: &SearchAppState, entry: &PersistedIndex, now_unix: u64) -> u64 {
    let resident_since = state.query_activity.note_resident(&entry.id, now_unix);
    idle_since_unix(
        entry.last_queried_unix,
        state.query_activity.last_query_unix(&entry.id),
        resident_since,
    )
}

/// The last-query key LRQ ordering sorts by; `0` for never queried.
pub(super) fn last_query_key(state: &SearchAppState, entry: &PersistedIndex) -> u64 {
    entry
        .last_queried_unix
        .max(state.query_activity.last_query_unix(&entry.id))
        .unwrap_or(0)
}

/// Cold-park one index for `reason`; `true` only when the park completed.
///
/// What: refuses up front on [`never_evict`], and passes the same check as
/// the park's late re-check, so a query or reindex that starts during the
/// pre-park persist aborts it. On success: stops the watcher (as the residency
/// sweep does), releases the budget charge, forgets the residency start, and
/// logs `reason`. A refused or failed park logs and answers `false`; nothing
/// is released.
/// Test: `query_idle_eviction_parks_and_releases_the_charge`,
/// `an_in_flight_query_blocks_query_idle_eviction`.
pub(super) async fn evict_index(
    state: &Arc<SearchAppState>,
    entry: PersistedIndex,
    reason: EvictReason,
    idle_secs: Option<u64>,
) -> bool {
    let id = IndexId::new(entry.id.clone());
    if let Some(why) = never_evict(state, &id) {
        tracing::debug!(
            "evict: '{}' kept resident for {} ({why})",
            id.0,
            reason.label()
        );
        return false;
    }
    let parked = crate::service::lazy_loader::cold_park_index_inner(
        &id,
        &state.registry,
        &state.cold_store,
        entry,
        || never_evict(state, &id).is_some(),
        || {},
    )
    .await;
    if !parked {
        tracing::info!(
            index_id = %id.0,
            reason = reason.label(),
            "evict: park did not complete; the index stays resident and the next sweep retries"
        );
        return false;
    }
    state.watcher_manager.stop_for_index(&id).await;
    let freed_bytes = state.resident_budget.release(&id.0);
    state.query_activity.note_evicted(&id.0);
    tracing::info!(
        index_id = %id.0,
        reason = reason.label(),
        idle_secs,
        freed_bytes,
        "evict: index cold-parked (#14094)"
    );
    true
}

/// Resident registered entries, LRQ first (never-queried first of all).
pub(super) fn resident_entries_lrq(state: &SearchAppState) -> Vec<PersistedIndex> {
    let resident: HashSet<String> = state.registry.list().into_iter().map(|id| id.0).collect();
    let mut entries: Vec<PersistedIndex> = match crate::service::persistence::load_index_registry()
    {
        Ok(entries) => entries
            .into_iter()
            .filter(|e| resident.contains(&e.id))
            .collect(),
        Err(e) => {
            tracing::warn!("idle-budget: could not read indexes.toml: {e}");
            return Vec::new();
        }
    };
    entries.sort_by_key(|e| last_query_key(state, e));
    entries
}

/// Charge every resident index at its hydrated ceiling; drop gone ids.
///
/// What: reads the durable chunk count under a non-blocking indexer read; a
/// contended lock keeps the previous charge for one tick.
pub(super) fn refresh_charges(state: &SearchAppState) {
    let resident: HashSet<String> = state.registry.list().into_iter().map(|id| id.0).collect();
    for id in &resident {
        let Some(handle) = state.registry.get(&IndexId::new(id.clone())) else {
            continue;
        };
        let Ok(indexer) = handle.indexer.try_read() else {
            continue;
        };
        if let Some(chunks) = super::vector_health::corpus_chunk_count(&indexer) {
            state
                .resident_budget
                .charge(id, estimate_resident_bytes(chunks as u64));
        }
    }
    state
        .resident_budget
        .retain_charged(|id| resident.contains(id));
}

/// What one tick did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct TickOutcome {
    pub(super) idle_evicted: usize,
    pub(super) budget_evicted: usize,
    /// Bytes still over budget after the tick, with nothing evictable.
    pub(super) over_budget_bytes: u64,
}

/// One idle/budget tick at an injected clock and window.
///
/// Test: `query_idle_boundary_evicts_at_and_after_12h_not_before`,
/// `pins_and_watcher_activity_do_not_hold_an_idle_index`,
/// `budget_sweep_evicts_least_recently_queried_first`.
pub(super) async fn run_idle_budget_tick_at(
    state: &Arc<SearchAppState>,
    now_unix: u64,
    idle_window_secs: u64,
) -> TickOutcome {
    let mut outcome = TickOutcome::default();
    refresh_charges(state);
    let mut remaining = Vec::new();
    for entry in resident_entries_lrq(state) {
        let since = idle_since(state, &entry, now_unix);
        if query_idle_expired(since, now_unix, idle_window_secs) {
            let idle = now_unix.saturating_sub(since);
            if evict_index(state, entry.clone(), EvictReason::QueryIdle, Some(idle)).await {
                outcome.idle_evicted += 1;
                continue;
            }
        }
        remaining.push(entry);
    }
    for entry in remaining {
        if state.resident_budget.over_by() == 0 {
            break;
        }
        if state.resident_budget.charged_bytes(&entry.id).is_none() {
            continue;
        }
        if evict_index(state, entry, EvictReason::BudgetSweep, None).await {
            outcome.budget_evicted += 1;
        }
    }
    outcome.over_budget_bytes = state.resident_budget.over_by();
    if outcome.over_budget_bytes > 0 {
        tracing::warn!(
            over_budget_bytes = outcome.over_budget_bytes,
            "idle-budget: resident indexes exceed the byte budget and nothing more is \
             evictable now (in-flight queries, reindexes or warm pins)"
        );
    }
    outcome
}

/// Spawn the idle/budget ticker; it stops when the state drops.
///
/// What: `TRUSTY_QUERY_IDLE_EVICT_SECS` is re-read each tick; with the window
/// off and the budget off the tick only refreshes charges.
/// Test: thin wrapper over [`run_idle_budget_tick_at`].
pub(super) fn spawn_idle_budget_ticker(state: Arc<SearchAppState>) {
    let weak = Arc::downgrade(&state);
    drop(state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(IDLE_BUDGET_SWEEP_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            let Some(state) = weak.upgrade() else {
                break;
            };
            let rss_before = crate::core::memguard::current_rss_mb();
            let now = crate::core::project_map::now_unix();
            let outcome = run_idle_budget_tick_at(&state, now, query_idle_evict_secs()).await;
            if outcome.idle_evicted + outcome.budget_evicted > 0 {
                purge_allocator_then_sample("idle-budget", rss_before);
            }
        }
    });
}

/// Purge the allocator now, then log RSS after [`RSS_SETTLE_SECS`].
///
/// Why (#14094 C3): freed heap reaches the OS only after the purge, and on
/// macOS only some seconds after it; an immediate re-sample misreports the
/// reclaim. The sample is delayed rather than dropped so the log still shows
/// what an eviction returned.
/// What: detached; `memguard::trim_heap` on the blocking pool, then a sleep,
/// then one `info` line with `rss_before_mb`, `rss_settled_mb` and
/// `settle_secs`.
/// Test: `test_trim_heap_does_not_panic` covers the purge; the delay is a constant.
pub(super) fn purge_allocator_then_sample(label: &'static str, rss_before_mb: Option<u64>) {
    tokio::spawn(async move {
        if let Err(e) = tokio::task::spawn_blocking(crate::core::memguard::trim_heap).await {
            tracing::warn!("{label}: allocator purge task failed: {e}");
        }
        tokio::time::sleep(Duration::from_secs(RSS_SETTLE_SECS)).await;
        let rss_settled_mb = tokio::task::spawn_blocking(crate::core::memguard::current_rss_mb)
            .await
            .unwrap_or(None);
        tracing::info!(
            rss_before_mb,
            rss_settled_mb,
            settle_secs = RSS_SETTLE_SECS,
            "{label}: post-eviction RSS after the allocator settled"
        );
    });
}
