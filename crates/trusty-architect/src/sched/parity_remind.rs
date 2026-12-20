//! #13716: reminder rows the parity read cannot compare.
//!
//! Why: an ack moves a repeating reminder's `at` forward
//! (`il::remind::mark_done`) and keeps the fired `at` neither in state nor
//! in the logged event (`il::ops_remind::apply_remind_fire` sets
//! `fired_for` only on the returned copy), so once the owner acks it before
//! the shadow's next look, the shadow cannot see that it fired. A one-time
//! reminder acked while still pending was raised by the shadow's dry step
//! (`poller::steps::ledger_fleet` `fire_reminders`) and never fired live.
//! What: [`apply`] reads the ledger state once. Every `at` on a repeating
//! reminder's `every` grid, back to [`LOOKBACK_S`] before `since`, gives a
//! fingerprint whose rows leave both sides, counted. A one-time reminder
//! `done` with no `fired_at` gives one whose shadow rows leave as an ack
//! race, each with a proof line; its live rows stay counted. An unreadable
//! ledger excludes nothing and prints why. [`summary`] prints both.
//! Test: `parity_excludes_repeating_reminder_rows_with_a_printed_count`,
//! `parity_drops_a_shadow_only_reminder_acked_unfired_with_a_proof_line`,
//! `parity_keeps_a_shadow_only_reminder_that_fired`.

use std::collections::{HashMap, HashSet};

use super::Layout;
use super::parity::{LiveAlert, LiveWake, Report};
use super::shadow::{EventKey, ShadowRecord};
use crate::classify::alerts::{fingerprint, iso};
use crate::il::json::Json;
use crate::il::remind::parse_every;
use crate::il::store::{Where, load_state, resolve};
use crate::il::time::{Shape, fmt_min, strptime};

/// The alert kind the rules apply to.
pub const REMINDER: &str = "reminder";
/// How far before `since` a repeating reminder's past `at`s are listed: a
/// row in the window can name an `at` the poller fired late.
pub const LOOKBACK_S: i64 = 7 * 86_400;
/// Most past `at`s listed per repeating reminder.
const MAX_STEPS: usize = 10_000;

/// The reminder rows left out of the comparison (#13716).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stripped {
    /// Repeating-reminder alert and wake rows, both sides.
    pub repeating: u64,
    /// One proof line per shadow row of a one-time reminder acked unfired.
    pub races: Vec<String>,
    /// Why the ledger state could not be read; nothing was left out.
    pub ledger_error: Option<String>,
}

/// The fingerprints the rules match, from one ledger state.
#[derive(Debug, Default)]
struct Index {
    repeating: HashSet<String>,
    /// Fingerprint to `<task>#<n>@<at>`.
    unfired: HashMap<String, String>,
}

fn index(st: &Json, since: i64) -> Index {
    let mut out = Index::default();
    let floor = since - LOOKBACK_S;
    for t in st.arr("tasks") {
        for r in t.arr("reminders") {
            let (task, n) = (t.s("id"), r.i("n").unwrap_or(0));
            let label = |at: &str| format!("{task}#{n}@{at}");
            let every = r.get("every").and_then(Json::as_str).unwrap_or("");
            let Some(at) = strptime(r.s("at"), Shape::Minute) else {
                continue;
            };
            match parse_every(every) {
                // #13716: `mark_done` keeps `at` on the grid, so a past fire's `at` is on it.
                Ok(Some((_, step))) => {
                    let past = (0..MAX_STEPS).map(|k| at - step * k as i64);
                    for a in past.take_while(|a| *a >= floor) {
                        out.repeating.insert(fingerprint(&label(&fmt_min(a))));
                    }
                }
                // #13716: acked while pending; the live poller never fired it.
                Ok(None) if r.s("state") == "done" && r.s("fired_at").is_empty() => {
                    let l = label(r.s("at"));
                    out.unfired.insert(fingerprint(&l), l);
                }
                _ => {}
            }
        }
    }
    out
}

/// Keeps `k` unless a rule matches it; a matched row is counted or proved.
/// `row` is the proof line's prefix: section, side and slot.
fn keep(idx: &Index, k: &EventKey, row: &str, out: &mut Stripped) -> bool {
    if k.kind != REMINDER {
        return true;
    }
    if idx.repeating.contains(&k.fingerprint) {
        out.repeating += 1;
        return false;
    }
    let Some(l) = idx.unfired.get(&k.fingerprint) else {
        return true;
    };
    out.races.push(format!(
        "{row} {l}: acked while pending, never fired live (state done, no fired_at)"
    ));
    false
}

/// Removes the matched reminder rows from the shadow records and the live
/// alert and wake rows before the join; see the module doc.
pub fn apply(
    layout: &Layout,
    since: i64,
    records: &mut [ShadowRecord],
    live: &mut Vec<LiveAlert>,
    wakes: &mut Vec<LiveWake>,
) -> Stripped {
    let mut out = Stripped::default();
    let w = Where {
        project: layout.root.join("local").join("il"),
        ..Where::default()
    };
    let idx = match resolve(&w).and_then(|p| load_state(&p)) {
        Ok(st) => index(&st, since),
        Err(e) => {
            out.ledger_error = Some(e.to_string());
            return out;
        }
    };
    for r in records.iter_mut() {
        let at = iso(r.slot as f64);
        if let Some(keys) = r.alert_keys.as_mut() {
            keys.retain(|k| keep(&idx, k, &format!("alerts scheduler {at}"), &mut out));
        }
        if let Some(keys) = r.woken_keys.as_mut() {
            keys.retain(|k| keep(&idx, &k.key, &format!("wakes scheduler {at}"), &mut out));
        }
    }
    // Live side: only the repeating rule; a live row proves the reminder fired.
    let mut repeating = |k: Option<EventKey>| {
        let hit = k.is_some_and(|k| k.kind == REMINDER && idx.repeating.contains(&k.fingerprint));
        out.repeating += u64::from(hit);
        !hit
    };
    live.retain(|a| {
        repeating(a.fingerprint.clone().map(|fingerprint| EventKey {
            session: a.key.session.clone(),
            kind: a.key.kind.clone(),
            fingerprint,
        }))
    });
    wakes.retain(|w| repeating(w.key.clone()));
    out
}

impl Stripped {
    /// Moves the counts and proof lines into the report.
    pub fn fill(self, rep: &mut Report) {
        rep.reminder_repeating_excluded = self.repeating;
        rep.reminder_races = self.races;
        rep.reminder_ledger_error = self.ledger_error;
    }
}

/// The always-printed count lines, then one line per proved race.
pub fn summary(r: &Report) -> String {
    let mut out = format!(
        "repeating reminders excluded: {} (an ack moves `at` forward and keeps the fired `at` nowhere, so the shadow cannot see the fire; #13716)\n\
         reminders acked unfired excluded: {} (shadow-only: raised while pending, acked before the live poller fired it; #13716)\n",
        r.reminder_repeating_excluded,
        r.reminder_races.len()
    );
    if let Some(e) = &r.reminder_ledger_error {
        out += &format!("  reminder ledger unreadable, no reminder row excluded: {e}\n");
    }
    for l in &r.reminder_races {
        out += &format!("  acked unfired: {l}\n");
    }
    out
}
