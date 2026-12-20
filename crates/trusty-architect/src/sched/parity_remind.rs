//! #13716: reminder rows the parity read cannot compare.
//!
//! Why: an ack moves a repeating reminder's `at` forward
//! (`il::remind::mark_done`) and keeps the fired `at` neither in state nor
//! in the logged event (`il::ops_remind::apply_remind_fire` sets
//! `fired_for` only on the returned copy), so once the owner acks it before
//! the shadow's next look, the shadow cannot see that it fired. A one-time
//! reminder acked while still pending was raised by the shadow's dry step
//! (`poller::steps::ledger_fleet` `fire_reminders`) and never fired live.
//! It covers the issue's items 1 and 3 only; item 2 (misses counted two
//! ways, 31 vs 46) stays open on the issue.
//! What: [`apply`] reads the ledger state and `log.jsonl` once. Every `at`
//! on a repeating reminder's `every` grid, back to [`LOOKBACK_S`] before
//! `since`, gives a fingerprint whose alert rows leave both sides, counted
//! per side; a per-side difference fails the verdict ([`Stripped::passes`]).
//! Its wake rows stay in the wake join, a live one without its fingerprint
//! so the fallback pairs it by session and kind; their per-side counts are
//! printed only. A one-time reminder `done` with no `fired_at` gives a
//! fingerprint whose shadow rows leave only when the ledger event that
//! marked it done comes after the shadow raise and before the first live
//! cycle start after `max(at, slot)` (the [`Timeline`]); each such row gets
//! a proof line, every other one stays counted and listed. Live rows of it
//! stay counted. An unreadable ledger excludes nothing and prints why.
//! [`summary`] prints all of it.
//! Test: `parity_excludes_repeating_reminder_rows_with_a_printed_count`,
//! `parity_drops_a_shadow_only_reminder_acked_before_the_next_live_cycle`,
//! `parity_keeps_an_acked_unfired_reminder_when_a_live_cycle_ran_before_the_ack`,
//! `parity_keeps_an_acked_unfired_reminder_acked_before_the_shadow_raise`,
//! `parity_verdict_fails_on_a_one_sided_repeating_reminder`,
//! `parity_verdict_passes_with_a_keyless_live_repeating_reminder_wake`.

use std::collections::{HashMap, HashSet};

use super::Layout;
use super::parity::{LiveAlert, LiveWake, Report};
use super::parity_race::{Timeline, iso_ms};
use super::shadow::{EventKey, ShadowRecord};
use crate::classify::alerts::{fingerprint, iso};
use crate::il::json::Json;
use crate::il::log::{log_files_newest_first, log_rec, read_tail};
use crate::il::remind::parse_every;
use crate::il::store::{Paths, Where, load_state, resolve};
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
    /// Repeating-reminder shadow alert rows left out.
    pub repeating_scheduler: u64,
    /// Repeating-reminder live alert rows left out.
    pub repeating_poller: u64,
    /// Repeating-reminder rule wakes kept in the wake join, (shadow, live);
    /// printed only: a live wake row can carry no fingerprint (#13716).
    pub repeating_wakes: (u64, u64),
    /// One proof line per shadow row of a one-time reminder acked unfired.
    pub races: Vec<String>,
    /// Acked-unfired shadow rows the times do not prove; still counted.
    pub unproved: Vec<String>,
    /// Why the ledger state could not be read; nothing was left out.
    pub ledger_error: Option<String>,
}

impl Stripped {
    /// #13716 Architect condition 1: per-side repeating alert counts must
    /// agree. #13716: alert rows only; every one carries a fingerprint.
    /// Test: `parity_verdict_fails_on_a_one_sided_repeating_reminder`,
    /// `parity_verdict_passes_with_a_keyless_live_repeating_reminder_wake`.
    pub fn passes(&self) -> bool {
        self.repeating_scheduler == self.repeating_poller
    }
}

/// A one-time reminder acked unfired, as the ledger state names it.
#[derive(Debug)]
struct Unfired {
    /// `<task>#<n>@<at>`.
    label: String,
    /// (task id, reminder number): the ack event's key.
    id: (String, i64),
    /// `at`, Unix seconds.
    at: i64,
}

/// The fingerprints the rules match, from one ledger state.
#[derive(Debug, Default)]
struct Index {
    repeating: HashSet<String>,
    unfired: HashMap<String, Unfired>,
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
                // #13716: acked while pending; the ack time decides below.
                Ok(None) if r.s("state") == "done" && r.s("fired_at").is_empty() => {
                    let label = label(r.s("at"));
                    let id = (task.to_owned(), n);
                    out.unfired
                        .insert(fingerprint(&label), Unfired { label, id, at });
                }
                _ => {}
            }
        }
    }
    out
}

/// (logged `t`, earliest and latest the ack can have been in Unix ms) per
/// (task, n).
type Acks = HashMap<(String, i64), (String, i64, i64)>;

/// The earliest `reminder #<n> done` event per (task, n) in `log.jsonl` and
/// its rotations. A minute `t` can be up to 59.999 s before the ack.
fn acks(paths: &Paths) -> Acks {
    let mut out = Acks::new();
    for (path, _) in log_files_newest_first(paths) {
        let text = read_tail(&path, None);
        for rec in text.lines().filter(|l| l.contains("reminder #")) {
            let Some(r) = log_rec(rec).filter(|r| r.kind == "update") else {
                continue;
            };
            let note = r.rec.s("note");
            let n = note
                .strip_prefix("reminder #")
                .and_then(|s| s.strip_suffix(" done"));
            let (Some(n), Some(t)) = (n.and_then(|n| n.parse::<i64>().ok()), r.t) else {
                continue;
            };
            let raw = r.rec.s("t").to_owned();
            let width = if strptime(&raw, Shape::Minute).is_some() {
                60_000
            } else {
                1000
            };
            let (lo, hi) = (t * 1000, t * 1000 + width - 1);
            let e = out
                .entry((r.rec.s("id").to_owned(), n))
                .or_insert((raw.clone(), lo, hi));
            if hi < e.2 {
                *e = (raw, lo, hi);
            }
        }
    }
    out
}

/// What [`keep`] reads besides the row.
struct Rules<'a> {
    idx: Index,
    acks: Acks,
    t: &'a Timeline,
}

/// The proof that `u`'s shadow row at `slot` is an ack race: the ack comes
/// after the shadow raise and before the first live cycle start after
/// `max(at, slot)`; else why not.
fn prove(u: &Unfired, slot: i64, rules: &Rules) -> Result<String, String> {
    let t = rules.t;
    if t.dropped_phases > 0 {
        return Err(format!(
            "{} poll-phases.jsonl lines unreadable",
            t.dropped_phases
        ));
    }
    let Some((ack, ack_lo, ack_hi)) = rules.acks.get(&u.id) else {
        return Err("no ledger log event marked it done".into());
    };
    let from = u.at.max(slot);
    let next = t.live_reads.iter().filter(|r| r.start_hi_ms >= from * 1000);
    let Some(next) = next.map(|r| r.start_lo_ms).min() else {
        return Err(format!(
            "no live cycle start logged after {}",
            iso(from as f64)
        ));
    };
    let times = format!(
        "shadow raise {}, ack {ack}, next live cycle start {}",
        iso(slot as f64),
        iso_ms(next)
    );
    // #13716: the ack's earliest time must not precede the raise, as the
    // start test below takes its latest; a done reminder is never raised.
    if *ack_lo < slot * 1000 {
        Err(format!("{times}: the ack can be before the shadow raise"))
    } else if *ack_hi < next {
        Ok(format!(
            "{times}: acked before the next live cycle start (state done, no fired_at)"
        ))
    } else {
        Err(format!("{times}: the ack is not before that start"))
    }
}

/// Keeps a shadow row `k` unless a rule matches it; a matched row is counted
/// or proved, an unproved one listed. `row` is the line's prefix; `wake`
/// says it is a rule wake, which a repeating match counts and keeps.
fn keep(rules: &Rules, k: &EventKey, slot: i64, row: &str, wake: bool, out: &mut Stripped) -> bool {
    if k.kind != REMINDER {
        return true;
    }
    if rules.idx.repeating.contains(&k.fingerprint) {
        // #13716: a repeating wake stays in the wake join, counted only.
        if wake {
            out.repeating_wakes.0 += 1;
        } else {
            out.repeating_scheduler += 1;
        }
        return wake;
    }
    let Some(u) = rules.idx.unfired.get(&k.fingerprint) else {
        return true;
    };
    match prove(u, slot, rules) {
        Ok(p) => {
            out.races.push(format!("{row} {}: {p}", u.label));
            false
        }
        // #13716 critic HIGH: no proof, the row stays in the join.
        Err(why) => {
            out.unproved
                .push(format!("{row} {}: {why}; counted", u.label));
            true
        }
    }
}

/// Removes the matched reminder rows from the shadow records and the live
/// alert and wake rows before the join; see the module doc.
pub fn apply(
    layout: &Layout,
    since: i64,
    t: &Timeline,
    records: &mut [ShadowRecord],
    live: &mut Vec<LiveAlert>,
    wakes: &mut [LiveWake],
) -> Stripped {
    let mut out = Stripped::default();
    let w = Where {
        project: layout.root.join("local").join("il"),
        ..Where::default()
    };
    let rules = match resolve(&w).and_then(|p| load_state(&p).map(|st| (st, p))) {
        Ok((st, p)) => Rules {
            idx: index(&st, since),
            acks: acks(&p),
            t,
        },
        Err(e) => {
            out.ledger_error = Some(e.to_string());
            return out;
        }
    };
    for r in records.iter_mut() {
        let (slot, at) = (r.slot, iso(r.slot as f64));
        if let Some(keys) = r.alert_keys.as_mut() {
            let row = format!("alerts scheduler {at}");
            keys.retain(|k| keep(&rules, k, slot, &row, false, &mut out));
        }
        if let Some(keys) = r.woken_keys.as_mut() {
            let row = format!("wakes scheduler {at}");
            // #13716 critic LOW: a Haiku-decided key stays with the Haiku exclusion.
            keys.retain(|k| k.haiku || keep(&rules, &k.key, slot, &row, true, &mut out));
        }
    }
    // Live side: only the repeating rule; a live row proves the reminder fired.
    let repeating = |k: Option<&EventKey>| {
        k.is_some_and(|k| k.kind == REMINDER && rules.idx.repeating.contains(&k.fingerprint))
    };
    let before = live.len();
    live.retain(|a| {
        !repeating(
            a.fingerprint
                .clone()
                .map(|fingerprint| EventKey {
                    session: a.key.session.clone(),
                    kind: a.key.kind.clone(),
                    fingerprint,
                })
                .as_ref(),
        )
    });
    out.repeating_poller = (before - live.len()) as u64;
    // #13716: a live repeating wake loses its fingerprint, which an ack moved,
    // so the fallback pairs it by session and kind like a keyless one.
    for w in wakes.iter_mut().filter(|w| repeating(w.key.as_ref())) {
        out.repeating_wakes.1 += 1;
        if let Some(k) = w.key.take() {
            w.sk.get_or_insert((k.session, k.kind));
        }
    }
    out
}

/// The always-printed count lines, then one line per proved race, per
/// unproved row, and the per-side difference that fails the verdict.
pub fn summary(r: &Report) -> String {
    let m = &r.reminders;
    let mut out = format!(
        "repeating reminders excluded: scheduler {}, poller {} alert rows (an ack moves `at` forward and keeps the fired `at` nowhere, so the shadow cannot see the fire; #13716)\n\
         repeating reminder wakes kept in the wake join: scheduler {}, poller {} (not in the per-side verdict: a live wake can carry no fingerprint; #13716)\n\
         reminders acked unfired excluded: {} (shadow-only: raised while pending, acked after the raise and before the next live cycle start; #13716)\n",
        m.repeating_scheduler,
        m.repeating_poller,
        m.repeating_wakes.0,
        m.repeating_wakes.1,
        m.races.len()
    );
    if !m.passes() {
        out += "  repeating reminder alert counts differ between the sides: verdict FAIL\n";
    }
    if let Some(e) = &m.ledger_error {
        out += &format!("  reminder ledger unreadable, no reminder row excluded: {e}\n");
    }
    for l in &m.races {
        out += &format!("  acked unfired: {l}\n");
    }
    for l in &m.unproved {
        out += &format!("  acked unfired, not proved: {l}\n");
    }
    out
}
