//! Tabs an ended session opened and left open: the broker's orphan list (#12716).
//!
//! Why: an agent's session ends without closing every tab it opened, and its
//! owner token never returns, so no later session can tell those tabs from the
//! user's. Closing them at session end would destroy a page the user may be
//! reading, so the broker only remembers them and `browser_tabs` names them.
//! What: [`record`] adds a session's `opened` tabs to `Inner.orphans` at
//! session end and closes none; [`marked`] prunes the list against a live
//! `page_tabs` result and the connected workers' generations, then adds
//! `"orphaned": true` to the listed entries it still holds. The list is in
//! memory only: a broker restart loses it, as a browser restart loses the tab ids.
//! Test: `a_detached_sessions_opened_tab_is_listed_orphaned`,
//! `an_orphan_the_worker_no_longer_lists_is_pruned` in `tests/parity_pages.rs`;
//! `prune_drops_closed_tabs_and_ended_generations` in this file.

use crate::broker::{Core, Inner};
use crate::pyjson::Json;

/// A tab an ended session opened: worker generation and Chrome tab id.
pub(crate) type Orphan = (String, i64);

/// Record the tabs an ending session opened; no tab closes.
///
/// Test: `a_session_end_closes_no_tab`, `a_selected_user_tab_is_never_orphaned`
/// in `tests/parity_pages.rs`.
pub(crate) fn record(inner: &mut Inner, opened: &[Orphan]) {
    for tab in opened {
        if !inner.orphans.contains(tab) {
            inner.orphans.push(tab.clone());
        }
    }
}

/// Keep an orphan only while its worker is connected and, for `generation`,
/// while `live` still lists its tab.
///
/// Test: `prune_drops_closed_tabs_and_ended_generations`.
fn prune(orphans: &mut Vec<Orphan>, connected: &[String], generation: &str, live: &[i64]) {
    orphans.retain(|(g, t)| connected.contains(g) && (g != generation || live.contains(t)));
}

/// The `browser_tabs` entries with `"orphaned": true` on each recorded orphan
/// of `generation`; `entries` is the whole `page_tabs` list the worker sent.
///
/// Why: a later session must see which tabs an ended agent left behind without
/// any change to the other entries (#12716).
/// What: prunes `Inner.orphans` (see [`prune`]), then marks the matching
/// entries of `tabs`; every other entry is returned unchanged. Called only
/// after `page_tabs` answered, so a failed listing leaves the list untouched.
/// Test: `a_detached_sessions_opened_tab_is_listed_orphaned`,
/// `an_orphan_the_worker_no_longer_lists_is_pruned`,
/// `lease_expiry_with_the_session_alive_orphans_no_tab` in `tests/parity_pages.rs`.
pub(crate) fn marked(
    core: &Core,
    generation: &str,
    entries: &[Json],
    tabs: Vec<Json>,
) -> Vec<Json> {
    let tab_of = |e: &Json| match e.get("tab") {
        Some(Json::Int(t)) => Some(*t),
        _ => None,
    };
    let live: Vec<i64> = entries.iter().filter_map(tab_of).collect();
    let orphaned: Vec<i64> = {
        let mut inner = core.lock();
        let connected: Vec<String> = inner.peers.iter().map(|p| p.generation.clone()).collect();
        prune(&mut inner.orphans, &connected, generation, &live);
        inner
            .orphans
            .iter()
            .filter(|(g, _)| g == generation)
            .map(|(_, t)| *t)
            .collect()
    };
    tabs.into_iter()
        .map(|mut e| {
            if tab_of(&e).is_some_and(|t| orphaned.contains(&t)) {
                e.insert("orphaned", Json::Bool(true));
            }
            e
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orphan(g: &str, t: i64) -> Orphan {
        (g.to_owned(), t)
    }

    /// A tab the worker no longer lists, and every tab of a generation no
    /// connected worker carries (a browser restart), leave the list.
    #[test]
    fn prune_drops_closed_tabs_and_ended_generations() {
        let mut orphans = vec![
            orphan("g1", 12),
            orphan("g1", 13),
            orphan("g0", 12),
            orphan("g2", 5),
        ];
        let connected = ["g1".to_owned(), "g2".to_owned()];
        prune(&mut orphans, &connected, "g1", &[7, 13]);
        assert_eq!(orphans, vec![orphan("g1", 13), orphan("g2", 5)]);
        prune(&mut orphans, &["g3".to_owned()], "g3", &[13, 5]);
        assert!(orphans.is_empty(), "{orphans:?}");
    }
}
