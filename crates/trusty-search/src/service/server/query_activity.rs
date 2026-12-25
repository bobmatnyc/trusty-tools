//! The real-query clock and in-flight query count of each index (#14094).
//!
//! Why: the residency sweep read the indexer's activity clock, which watcher
//! ingest, hygiene passes and active-set pins also advance, so an index nobody
//! queried never reached an idle window (brief ts-memory-growth-2026-12-22,
//! section 1). Query-idle eviction needs a clock that only a real query moves,
//! and it must never evict an index a query is using.
//! What: [`QueryActivity`] keeps, per index id, the unix second of the last
//! real query, the count of queries in flight, and the second this daemon
//! first saw the index resident. [`QueryActivity::begin`] returns an RAII
//! [`InFlightQuery`]; [`QueryActivity::stamp`] records a real query.
//! [`query_idle_expired`] is the pure eviction rule and
//! [`query_idle_evict_secs`] reads `TRUSTY_QUERY_IDLE_EVICT_SECS`.
//! Test: `query_idle_14094_tests`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use dashmap::DashMap;

use crate::core::registry::IndexId;

/// The env var naming the query-idle eviction window, in seconds.
pub const QUERY_IDLE_EVICT_SECS_ENV: &str = "TRUSTY_QUERY_IDLE_EVICT_SECS";

/// The default query-idle window: 12 hours (#14094 C1, owner request).
pub const DEFAULT_QUERY_IDLE_EVICT_SECS: u64 = 12 * 60 * 60;

#[derive(Default)]
struct Slot {
    /// Unix second of the last real query; `0` means none in this process.
    last_query_unix: AtomicU64,
    /// Queries holding an [`InFlightQuery`] right now.
    in_flight: AtomicUsize,
    /// Unix second the sweep first saw the index resident; `0` when not.
    resident_since_unix: AtomicU64,
}

/// Per-index real-query clock and in-flight count.
///
/// Why: see the module doc.
/// What: a `DashMap` of per-id atomic slots. No method holds a map guard
/// across an `.await`; [`InFlightQuery`] holds an `Arc` to its slot, never a
/// guard.
/// Test: `in_flight_guard_counts_and_releases`,
/// `only_a_stamp_moves_the_query_clock`.
#[derive(Default)]
pub struct QueryActivity {
    slots: DashMap<String, Arc<Slot>>,
}

/// A query in flight against one index; dropping it ends the query.
///
/// Why (#14094 C1): an index a query is using is never evicted.
/// Test: `in_flight_guard_counts_and_releases`.
#[must_use = "the query counts as in flight only while this guard lives"]
pub struct InFlightQuery {
    slot: Arc<Slot>,
}

impl Drop for InFlightQuery {
    fn drop(&mut self) {
        self.slot.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl QueryActivity {
    fn slot(&self, id: &str) -> Arc<Slot> {
        if let Some(slot) = self.slots.get(id) {
            return Arc::clone(&slot);
        }
        let entry = self
            .slots
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Slot::default()));
        Arc::clone(&entry)
    }

    /// Mark one query in flight against `id` until the guard drops.
    pub fn begin(&self, id: &IndexId) -> InFlightQuery {
        let slot = self.slot(&id.0);
        slot.in_flight.fetch_add(1, Ordering::AcqRel);
        InFlightQuery { slot }
    }

    /// Record a real query of `id` at `now_unix`. The clock never moves back.
    pub fn stamp(&self, id: &IndexId, now_unix: u64) {
        self.slot(&id.0)
            .last_query_unix
            .fetch_max(now_unix, Ordering::AcqRel);
    }

    /// The last real query this process saw, or `None`.
    pub fn last_query_unix(&self, id: &str) -> Option<u64> {
        self.slots
            .get(id)
            .map(|s| s.last_query_unix.load(Ordering::Acquire))
            .filter(|v| *v > 0)
    }

    /// Whether any query of `id` is in flight.
    pub fn in_flight(&self, id: &str) -> bool {
        self.slots
            .get(id)
            .is_some_and(|s| s.in_flight.load(Ordering::Acquire) > 0)
    }

    /// Record that `id` is resident at `now_unix`; answers the first second
    /// it was seen resident since its last eviction.
    pub fn note_resident(&self, id: &str, now_unix: u64) -> u64 {
        let slot = self.slot(id);
        match slot.resident_since_unix.compare_exchange(
            0,
            now_unix,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => now_unix,
            Err(seen) => seen,
        }
    }

    /// Forget the residency start of an evicted index.
    pub fn note_evicted(&self, id: &str) {
        if let Some(slot) = self.slots.get(id) {
            slot.resident_since_unix.store(0, Ordering::Release);
        }
    }
}

/// The unix second the query-idle clock of an index runs from.
///
/// Why (#14094 C1): only a real query resets the clock. The persisted
/// `last_queried_unix` carries it across a restart; the live stamp is fresher
/// within one process. An index never queried runs from when this daemon first
/// saw it resident, so a load is not mistaken for a query and a never-queried
/// index still lapses.
/// Test: `idle_clock_prefers_a_query_and_falls_back_to_residency`.
pub fn idle_since_unix(persisted: Option<u64>, live: Option<u64>, resident_since: u64) -> u64 {
    match persisted.max(live) {
        Some(q) if q > 0 => q,
        _ => resident_since,
    }
}

/// Has an index idled out its query window?
///
/// What: `true` when `threshold_secs > 0` and at least `threshold_secs` have
/// passed since `idle_since_unix`. Exactly at the threshold counts as expired.
/// `0` disables the rule.
/// Test: `query_idle_boundary_just_before_at_and_after_12h`.
pub fn query_idle_expired(idle_since_unix: u64, now_unix: u64, threshold_secs: u64) -> bool {
    threshold_secs > 0 && now_unix.saturating_sub(idle_since_unix) >= threshold_secs
}

/// Parse a `TRUSTY_QUERY_IDLE_EVICT_SECS` value.
///
/// What: unset or empty is [`DEFAULT_QUERY_IDLE_EVICT_SECS`]; `off` or `0`
/// disables; a `u64` is seconds; anything else warns and uses the default.
/// Test: `query_idle_evict_secs_parses_default_off_and_value`.
pub fn parse_query_idle_evict_secs(raw: Option<&str>) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_QUERY_IDLE_EVICT_SECS;
    };
    if raw.eq_ignore_ascii_case("off") {
        return 0;
    }
    raw.parse::<u64>().unwrap_or_else(|_| {
        tracing::warn!(
            "{QUERY_IDLE_EVICT_SECS_ENV}={raw:?} is not a number of seconds or `off`; \
             using the default ({DEFAULT_QUERY_IDLE_EVICT_SECS}s)"
        );
        DEFAULT_QUERY_IDLE_EVICT_SECS
    })
}

/// The live query-idle window from `TRUSTY_QUERY_IDLE_EVICT_SECS`.
pub fn query_idle_evict_secs() -> u64 {
    parse_query_idle_evict_secs(std::env::var(QUERY_IDLE_EVICT_SECS_ENV).ok().as_deref())
}
