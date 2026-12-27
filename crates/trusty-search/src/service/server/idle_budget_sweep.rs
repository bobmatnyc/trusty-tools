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
//! a cold park ([`evict_index`]); an in-flight query, a reindex, an embed job
//! or a config pin (`resident_pin`) blocks it ([`never_evict`]). A warm-all pin
//! is not durable and lapses on query idle like any other pin (#14094).
//! Test: `query_idle_14094_tests`, `resident_budget_14094_tests`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use super::query_activity::{idle_since_unix, query_idle_evict_secs, query_idle_expired};
use super::resident_budget::{estimate_resident_bytes, BYTES_PER_INDEX};
use super::state::SearchAppState;
use crate::core::registry::{IndexHandle, IndexId};
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::unload_hold;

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

/// Whether a recent refused save keeps `id` resident (#14094). A busy indexer
/// lock reads as no; the park then asks again under the lock.
/// Test: `an_index_whose_save_is_refused_is_never_unloaded`.
pub(super) fn save_refused(state: &SearchAppState, id: &IndexId) -> bool {
    let now = std::time::Instant::now();
    state.registry.get(id).is_some_and(|handle| {
        let indexer = handle.indexer.try_read();
        indexer.is_ok_and(|indexer| indexer.unload_save_on_hold(now))
    })
}

/// Why `entry` must stay resident now, or `None` when it may be evicted.
///
/// What: a `Running` reindex, a live job's hold (`reindex::unload_hold`: an
/// embed pass queued, paused or running, a claimed reindex, a restore), an
/// in-flight query, or a config pin (`resident_pin`, the durable class (a) of
/// #14094). Every eviction reason honours all of them: an over-budget load is
/// refused before it registers
/// (`budget_admit::admit_at_register`), so no eviction ever needs to override
/// a reader. Durable class (b), an index whose unsaved vectors cannot be
/// persisted, is refused by the park itself (#6870); after a refused save it
/// is skipped here until the save may be tried again. A warm-all pin does not
/// block.
/// Test: `an_in_flight_query_blocks_query_idle_eviction`,
/// `a_running_reindex_blocks_query_idle_eviction`,
/// `a_queued_embed_job_blocks_query_idle_eviction`,
/// `a_config_pinned_index_is_never_idle_evicted_but_is_charged`,
/// `a_warm_all_pinned_index_is_evicted_after_12h_without_a_query`,
/// `an_over_budget_restore_never_parks_an_index_with_a_reader_in_flight`.
pub(super) fn never_evict(state: &SearchAppState, entry: &PersistedIndex) -> Option<&'static str> {
    let id = IndexId::new(entry.id.clone());
    if super::residency_sweep::reindex_running(state, &id) {
        Some("reindex_running")
    } else if let Some(held) = unload_hold(&id) {
        // #14094: unloading here strands the job on a handle nothing reads.
        Some(held.reason)
    } else if state.query_activity.in_flight(&id.0) {
        Some("query_in_flight")
    } else if entry.resident_pin {
        Some("resident_pin")
    } else if save_refused(state, &id) {
        Some("save_refused")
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
    state: &SearchAppState,
    entry: PersistedIndex,
    reason: EvictReason,
    idle_secs: Option<u64>,
) -> bool {
    let id = IndexId::new(entry.id.clone());
    if let Some(why) = never_evict(state, &entry) {
        // #14094: a held index is due but kept, so say for what and how long.
        if let Some(held) = unload_hold(&id) {
            tracing::info!(
                index_id = %id.0,
                reason = reason.label(),
                held_by = held.reason,
                held_secs = held.held_for.map(|d| d.as_secs()),
                "evict: index kept resident by a live job (#14094)"
            );
            return false;
        }
        tracing::debug!(
            "evict: '{}' kept resident for {} ({why})",
            id.0,
            reason.label()
        );
        return false;
    }
    let recheck = entry.clone();
    let parked = crate::service::lazy_loader::cold_park_index_inner(
        &id,
        &state.registry,
        &state.cold_store,
        entry,
        || never_evict(state, &recheck).is_some(),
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

/// [`evict_index`] on its own task, awaited.
///
/// Why (#14094 review): an admission eviction ran inside the request future;
/// a client that dropped the request mid-park could leave the index parked
/// with its charge held and its watcher running. A spawned task runs to the
/// end whatever happens to the caller. A task that panics answers `false`.
pub(super) async fn evict_detached(
    state: &Arc<SearchAppState>,
    entry: PersistedIndex,
    reason: EvictReason,
    idle_secs: Option<u64>,
) -> bool {
    let s = Arc::clone(state);
    let id = entry.id.clone();
    match tokio::spawn(async move { evict_index(&s, entry, reason, idle_secs).await }).await {
        Ok(parked) => parked,
        Err(e) => {
            tracing::warn!(
                index_id = %id,
                reason = reason.label(),
                "evict: the eviction task failed ({e}); the index is treated as not evicted"
            );
            false
        }
    }
}

/// Resident indexes a live job holds, as `id (embedding for 12s)`, joined by
/// commas; empty when none is held (#14094).
///
/// Test: `budget_sweep_keeps_embedding_indexes_and_reports_the_overshoot`.
pub(super) fn held_summary(state: &SearchAppState) -> String {
    let held = state.registry.list().into_iter();
    held.filter_map(|id| unload_hold(&id).map(|h| format!("{} ({h})", id.0)))
        .collect::<Vec<_>>()
        .join(", ")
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

/// The durable chunk count of a loaded index, without waiting on its lock.
///
/// What: `None` when the indexer is write-locked or its corpus failed to open.
pub(super) fn measured_chunks(handle: &IndexHandle) -> Option<u64> {
    let indexer = handle.indexer.try_read().ok()?;
    super::vector_health::corpus_chunk_count(&indexer).map(|c| c as u64)
}

/// Drop the charge of every id no longer resident (#14094 review).
///
/// Why: the cap sweep (#2161/#10533), a project park and a delete unload an
/// index without [`evict_index`]; a charge left behind reads as a false
/// `budget_full` and drives phantom evictions.
pub(super) fn drop_stale_charges(state: &SearchAppState) {
    let resident: HashSet<String> = state.registry.list().into_iter().map(|id| id.0).collect();
    state
        .resident_budget
        .retain_charged(|id| resident.contains(id));
}

/// Charge every resident index at its hydrated ceiling; drop gone ids.
///
/// What: the formula over the durable chunk count, read under a non-blocking
/// indexer read. A busy indexer keeps its charge; one with no charge yet gets
/// the estimate (the last known charge, else its persisted `resident_chunks`,
/// else [`BYTES_PER_INDEX`]) rather than none. A measured count that differs
/// from `entries`' `resident_chunks` is persisted.
/// Test: `a_warm_booted_set_over_budget_then_a_cold_load_never_overshoots`.
pub(super) async fn refresh_charges(state: &SearchAppState, entries: &[PersistedIndex]) {
    drop_stale_charges(state);
    let budget = &state.resident_budget;
    let mut changed = Vec::new();
    for id in state.registry.list() {
        let Some(handle) = state.registry.get(&id) else {
            continue;
        };
        let persisted = entries.iter().find(|e| e.id == id.0);
        match measured_chunks(&handle) {
            Some(chunks) => {
                budget.charge(&id.0, estimate_resident_bytes(chunks));
                if persisted.is_some_and(|e| e.resident_chunks != Some(chunks)) {
                    changed.push((id.0.clone(), chunks));
                }
            }
            None => {
                let estimate = budget
                    .known_bytes(&id.0)
                    .or_else(|| {
                        persisted
                            .and_then(|e| e.resident_chunks)
                            .map(estimate_resident_bytes)
                    })
                    .unwrap_or(BYTES_PER_INDEX);
                budget.charge_if_absent(&id.0, estimate);
            }
        }
    }
    persist_resident_chunks(changed).await;
}

/// Write each `(id, chunks)` into `indexes.toml` `resident_chunks`.
///
/// What: one blocking task, awaited; a failed write is logged at debug and
/// the next tick retries it.
pub(super) async fn persist_resident_chunks(changed: Vec<(String, u64)>) {
    if changed.is_empty() {
        return;
    }
    let task = tokio::task::spawn_blocking(move || {
        for (id, chunks) in changed {
            if let Err(e) = crate::service::persistence::update_resident_chunks(&id, chunks) {
                tracing::debug!("idle-budget: could not persist resident_chunks for '{id}': {e}");
            }
        }
    });
    if let Err(e) = task.await {
        tracing::debug!("idle-budget: resident_chunks write task failed: {e}");
    }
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
    let entries = resident_entries_lrq(state);
    refresh_charges(state, &entries).await;
    let mut remaining = Vec::new();
    for entry in entries {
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
    // #14094 review: an index unloaded outside `evict_index` holds no bytes.
    drop_stale_charges(state);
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
    drop_stale_charges(state);
    outcome.over_budget_bytes = state.resident_budget.over_by();
    if outcome.over_budget_bytes > 0 {
        tracing::warn!(
            over_budget_bytes = outcome.over_budget_bytes,
            held = %held_summary(state),
            "idle-budget: resident indexes exceed the byte budget and nothing more is \
             evictable now (queued or running embedding, reindexes, in-flight queries \
             or config pins)"
        );
    }
    outcome
}

/// Spawn the idle/budget ticker; it stops when the state drops.
///
/// What: `TRUSTY_QUERY_IDLE_EVICT_SECS` is re-read each tick; with the window
/// off and the budget off the tick only refreshes charges. The ledger is
/// filled once at start (#14094 review), so the indexes warm boot loaded are
/// charged before the first full tick a minute later.
/// Test: thin wrapper over [`run_idle_budget_tick_at`].
pub(super) fn spawn_idle_budget_ticker(state: Arc<SearchAppState>) {
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        refresh_charges(&state, &resident_entries_lrq(&state)).await;
        drop(state);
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
