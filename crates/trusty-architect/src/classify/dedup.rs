//! Alert dedup: `fleet-poll.py`'s `dedup` and its `REEMIT` table.
//!
//! Why: the poller runs every cycle; without dedup the Architect is woken for
//! the same open dialog every poll.
//! What: [`dedup()`] keys each candidate by `session|pane|kind|fingerprint`.
//! A key absent this cycle is forgotten, so its next appearance is new; a kind
//! in [`REEMIT`] re-emits after its interval, and a `swap` alert also re-emits
//! when its figure moved [`SWAP_CHANGE`] or more from the last alerted one
//! (#11826). [`DedupState`] keeps keys in insertion order so it serializes
//! like the Python dict.
//! Test: `test_dedup_suppresses_until_cleared_for_one_cycle`,
//! `test_dedup_reemits_ctx_every_30_minutes_but_not_idle_or_dialog`,
//! `dedup_matches_python_goldens`,
//! `swap_repeat_within_four_hours_under_a_fifth_change_is_held`,
//! `swap_figure_change_of_a_fifth_reemits_early`, `swap_repeat_after_four_hours_reemits`.

use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};

use super::Alert;

/// Kinds that re-emit while still present, and their interval in seconds.
/// `band` is absent on purpose: it fires once per change. `idle` is absent
/// too: it fires once per idle screen (its fingerprint carries the screen
/// hash), as the deployed `fleet-poll.py` REEMIT has it (MB1595).
// #9171: fleet-poll.py's table, which adds the architect_* and token kinds.
pub const REEMIT: [(&str, f64); 9] = [
    ("ctx", 1800.0),
    ("load", 1800.0),
    ("disk", 1800.0),
    // #11826: fleet-poll.py REEMIT, a 4 h interval; see SWAP_CHANGE.
    ("swap", 14400.0),
    ("self_ctx", 1800.0),
    ("architect_dead", 1800.0),
    ("architect_silent", 1800.0),
    ("architect_frozen", 1800.0),
    ("token", 3600.0),
];

/// `SWAP_CHANGE`: a `swap` alert whose figure moved this fraction or more
/// from the last alerted figure re-emits inside its interval (#11826).
pub const SWAP_CHANGE: f64 = 0.20;

/// When a dedup key was first and last emitted.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// First emission of the current stretch.
    pub first: f64,
    /// Latest emission.
    pub last: f64,
    /// A `swap` alert's figure at its latest emission, in MB (#11826).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mb: Option<f64>,
}

/// `state["alerts"]`: dedup keys in insertion order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DedupState {
    alerts: Vec<(String, Seen)>,
}

impl DedupState {
    /// The record for `key`, if it was active last cycle.
    pub fn get(&self, key: &str) -> Option<Seen> {
        self.alerts.iter().find(|(k, _)| k == key).map(|(_, s)| *s)
    }

    /// Active keys in insertion order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.alerts.iter().map(|(k, _)| k.as_str())
    }

    /// True when no key is active.
    pub fn is_empty(&self) -> bool {
        self.alerts.is_empty()
    }

    /// Every `(key, seen)` pair in insertion order (#9171 A3a: the state file).
    pub(crate) fn entries(&self) -> &[(String, Seen)] {
        &self.alerts
    }

    /// A state holding `entries` in the given order.
    pub(crate) fn from_entries(entries: Vec<(String, Seen)>) -> Self {
        Self { alerts: entries }
    }
}

/// Serializes as `{"alerts": {key: {"first": …, "last": …}, …}}`.
impl Serialize for DedupState {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Ordered<'a>(&'a [(String, Seen)]);
        impl Serialize for Ordered<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut map = s.serialize_map(Some(self.0.len()))?;
                for (k, v) in self.0 {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
        let mut map = s.serialize_map(Some(1))?;
        map.serialize_entry("alerts", &Ordered(&self.alerts))?;
        map.end()
    }
}

/// `_swap_mb(a)`: the figure of `swap in use: <n>[.<n>] MB` in a `swap`
/// alert's detail, at its first match.
fn swap_mb(a: &Alert) -> Option<f64> {
    if a.kind != "swap" {
        return None;
    }
    let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    const LEAD: &str = "swap in use: ";
    a.detail.match_indices(LEAD).find_map(|(i, _)| {
        let rest = &a.detail[i + LEAD.len()..];
        let mut end = digits(rest);
        if end == 0 {
            return None;
        }
        if let Some(frac) = rest[end..].strip_prefix('.') {
            let n = digits(frac);
            if n > 0 {
                end += 1 + n;
            }
        }
        if !rest[end..].starts_with(" MB") {
            return None;
        }
        rest[..end].parse().ok()
    })
}

/// `_swap_moved(a, prev)`: the figure differs from the last alerted one by
/// [`SWAP_CHANGE`] or more; false with no figure or no nonzero baseline.
fn swap_moved(a: &Alert, prev: &Seen) -> bool {
    match (swap_mb(a), prev.mb) {
        (Some(mb), Some(old)) if old != 0.0 => (mb - old).abs() / old >= SWAP_CHANGE,
        _ => false,
    }
}

fn reemit_interval(kind: &str) -> Option<f64> {
    // #11826: no `owner_answer` re-raise; fleet-poll.py's dedup never re-raises it.
    REEMIT.iter().find(|(k, _)| *k == kind).map(|(_, v)| *v)
}

impl DedupState {
    /// The `(key, seen)` pairs whose key starts with `prefix` (#11474: a
    /// failed answer read keeps its keys, as `fleet-poll.py` does).
    pub fn prefixed(&self, prefix: &str) -> Vec<(String, Seen)> {
        let keep = |(k, _): &&(String, Seen)| k.starts_with(prefix);
        self.alerts.iter().filter(keep).cloned().collect()
    }

    /// Puts back each of `kept` whose key this cycle did not set.
    pub fn restore(&mut self, kept: Vec<(String, Seen)>) {
        for (k, s) in kept {
            if self.get(&k).is_none() {
                self.alerts.push((k, s));
            }
        }
    }
}

/// Splits `candidates` into `(new, suppressed_count)` and replaces the state.
pub fn dedup(state: &mut DedupState, candidates: &[Alert], now: f64) -> (Vec<Alert>, usize) {
    let mut active: Vec<(String, Seen)> = Vec::new();
    let mut new = Vec::new();
    let mut suppressed = 0;
    for a in candidates {
        let key = [a.session.as_str(), &a.pane, &a.kind, &a.fingerprint].join("|");
        if active.iter().any(|(k, _)| *k == key) {
            continue;
        }
        let prev = state.get(&key);
        let due = reemit_interval(&a.kind)
            .zip(prev)
            .is_some_and(|(every, p)| every != 0.0 && now - p.last >= every)
            || prev.is_some_and(|p| swap_moved(a, &p));
        match prev {
            Some(p) if !due => {
                suppressed += 1;
                active.push((key, p));
            }
            _ => {
                new.push(a.clone());
                let first = prev.map_or(now, |p| p.first);
                let mb = swap_mb(a);
                active.push((
                    key,
                    Seen {
                        first,
                        last: now,
                        mb,
                    },
                ));
            }
        }
    }
    state.alerts = active;
    (new, suppressed)
}
