//! Which index gives way when a session warm meets the resident cap (#14194).
//!
//! Why: a warm is a guess, so it should not cost an index that is still inside
//! its idle window its place. The memory limit wins over that: where the
//! warmed index itself cannot be parked, one warm holds the sweep back once.
//! What: [`check_room`] refuses a warm that would push such an index out;
//! [`ids_to_park`] is the sweep's selection, which parks a warmed index nobody
//! has searched yet before it parks one in use, and lets each warm defer at
//! most one sweep. After that the resident count returns to the cap. With no session warm on record
//! the selection is the plain one.
//! Test: `session_warm_tests.rs`.

use std::collections::{HashMap, HashSet};

use super::state::SearchAppState;
use crate::core::registry::IndexId;
use crate::service::lazy_loader;
use crate::service::persistence::PersistedIndex;

/// Would warming `id` make the sweep park an index inside its idle window?
///
/// What: `Ok` at once for an index already in use, one that is not loadable
/// anyway, and while everything resident or loading fits the cap. Otherwise
/// `id`, and every other index loading now, is ranked as used now, and the
/// selection's choices must all be past their idle window. A resident index
/// is checked too: over the cap, warming a long-idle one displaces another.
/// Test: `a_cap_full_of_active_indexes_skips_and_parks_nothing`,
/// `a_cap_with_an_idle_index_admits_the_warm`,
/// `an_idle_resident_index_over_the_cap_is_not_warmed`.
pub(super) fn check_room(state: &SearchAppState, id: &IndexId) -> Result<(), String> {
    let resident: HashSet<String> = state.registry.list().into_iter().map(|i| i.0).collect();
    if resident.contains(&id.0) && !is_past_idle_window(state, &id.0) {
        return Ok(());
    }
    let cap = lazy_loader::resolve_max_resident_indexes_for(state.machine_tier).cap;
    let Some(cap) = cap else {
        return Ok(());
    };
    let mut warming = state.warm.session.loading_ids();
    warming.insert(id.0.clone());
    let incoming: Vec<PersistedIndex> = warming
        .iter()
        .filter(|w| !resident.contains(*w))
        .filter_map(|w| state.cold_store.get_persisted(&IndexId::new(w.clone())))
        .collect();
    if resident.len() + incoming.len() <= cap {
        return Ok(());
    }
    let full = format!("no room: the resident cap of {cap} is full");
    let mut ranked = super::facet_route::registry_entries(state)
        .ok_or_else(|| format!("{full} and the index registry could not be read"))?;
    ranked.retain(|e| resident.contains(&e.id));
    ranked.extend(incoming);
    let now = crate::core::project_map::now_unix();
    let unused = unused_warmed(state);
    for entry in &mut ranked {
        if warming.contains(&entry.id) {
            entry.last_queried_unix = Some(now);
        } else if let Some(at) = unused.get(&entry.id) {
            entry.last_queried_unix = entry.last_queried_unix.max(Some(*at));
        }
    }
    let members = members(state);
    for victim in lazy_loader::ids_to_park(ranked, cap, &members) {
        if warming.contains(&victim.id) {
            return Err(full);
        }
        if !is_past_idle_window(state, &victim.id) {
            return Err(format!("{full} and '{}' is still in use", victim.id));
        }
    }
    Ok(())
}

fn members(state: &SearchAppState) -> HashSet<String> {
    let registered = super::residency_pins::registered_in(state);
    state
        .residency_pins
        .members(std::time::Instant::now(), &registered)
        .unwrap_or_default()
}

/// The residency sweep's cap selection, corrected for session warms.
///
/// Why: admission alone cannot promise anything about a sweep two minutes
/// later; the promise is kept where the choice is made.
/// What: `lazy_loader::ids_to_park` over `entries`, with a warmed index nobody
/// used since ranked by its warm time while it is inside its idle window. A
/// chosen index that is in use is replaced by such a warmed one. When the
/// warmed one cannot be parked now (it is still loading, or tm pins it) the
/// index in use is spared, one per such warm, in one sweep only: that uses up
/// the deferral of every warm it met, and from the next sweep on the index in
/// use is parked. A new warm of the same index counts as a new one. A loading
/// index takes its slot like a pinned one, since the sweep cannot park it.
/// Without session warms the result is the plain selection.
/// Test: `a_warm_defers_the_sweep_only_once`, `a_sweep_parks_the_unused_warmed_index_before_one_in_use`,
/// `a_sweep_spares_an_index_in_use_while_a_warm_loads`,
/// `a_searched_warmed_index_ranks_like_any_other`.
pub(super) fn ids_to_park(
    state: &SearchAppState,
    entries: Vec<PersistedIndex>,
    cap: usize,
    pinned: &HashSet<String>,
) -> Vec<PersistedIndex> {
    let unused = unused_warmed(state);
    let loading = state.warm.session.loading_ids();
    if unused.is_empty() && loading.is_empty() {
        return lazy_loader::ids_to_park(entries, cap, pinned);
    }
    // #14194: chosen, a loading index would be dropped again by the sweep, which
    // is one more deferral.
    let held: HashSet<String> = pinned.union(&loading).cloned().collect();
    let mut ranked = entries.clone();
    for entry in &mut ranked {
        if let Some(at) = unused.get(&entry.id) {
            if !is_past_idle_window(state, &entry.id) {
                entry.last_queried_unix = entry.last_queried_unix.max(Some(*at));
            }
        }
    }
    let victims: Vec<String> = lazy_loader::ids_to_park(ranked, cap, &held)
        .into_iter()
        .map(|e| e.id)
        .collect();
    let (mut spare, mut deferrers) = (Vec::new(), Vec::new());
    for entry in entries.iter().filter(|e| !victims.contains(&e.id)) {
        let cannot_park = state.warm.is_pinned(&entry.id) || held.contains(&entry.id);
        if !loading.contains(&entry.id) && !unused.contains_key(&entry.id) {
            continue;
        }
        if !cannot_park {
            spare.push(entry.id.clone());
        } else if state.warm.session.may_defer(&entry.id) {
            deferrers.push(entry.id.clone());
        }
    }
    let mut deferrals = 0usize;
    let mut chosen = HashSet::new();
    for victim in victims {
        let expendable = unused.contains_key(&victim) || is_past_idle_window(state, &victim);
        if expendable {
            chosen.insert(victim);
        } else if let Some(warmed) = spare.pop() {
            chosen.insert(warmed);
        } else if deferrals < deferrers.len() {
            deferrals += 1;
        } else {
            chosen.insert(victim);
        }
    }
    if deferrals > 0 {
        state.warm.session.spend_deferrals(deferrers);
    }
    entries
        .into_iter()
        .filter(|e| chosen.contains(&e.id))
        .collect()
}

/// Resident indexes a warm readied that nothing has used since, with the unix
/// time of that warm. Records of used or unloaded indexes are dropped here.
///
/// What: used means a query stamp from the warm's start on, or a move of the
/// idle clock after the warm's end. A held indexer lock counts as used.
/// Test: `a_searched_warmed_index_ranks_like_any_other`.
fn unused_warmed(state: &SearchAppState) -> HashMap<String, u64> {
    state.warm.session.retain_unused(|id, warmed| {
        let id = IndexId::new(id);
        let Some(handle) = state.registry.get(&id) else {
            return false;
        };
        let queried = state
            .last_queried_write_cache
            .get(&id)
            .is_some_and(|stamp| *stamp >= warmed.started_unix);
        if queried {
            return false;
        }
        // The clock's own resolution is 1 ms on each side.
        let since = warmed.ended.elapsed();
        let untouched = match handle.indexer.try_read() {
            Ok(indexer) => indexer.idle_duration() + std::time::Duration::from_millis(5) >= since,
            Err(_) => false,
        };
        untouched
    })
}

/// Is a warm of `id` a guess, rather than a refresh of an index in use?
///
/// What: `true` when it is not resident, is past its idle window, or was only
/// ever used by an earlier warm.
pub(super) fn is_speculative(state: &SearchAppState, id: &IndexId) -> bool {
    state.registry.get(id).is_none()
        || is_past_idle_window(state, &id.0)
        || unused_warmed(state).contains_key(&id.0)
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
