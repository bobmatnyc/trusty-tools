//! #12301 wire-3d: the per-step parity section of the parity report.
//!
//! Why: the ledger steps move to Rust one by one, and the Architect judges
//! each step (95% over 120 cycles) on three things a shadow cycle can
//! prove: the alerts it raised, the state keys it left, and the factory
//! tap's answer.
//! What: [`tally`] walks the ok shadow records once. Each record gives one
//! [`Outcome`] per row: (A) per ledger step, the record's `alert_keys`
//! against the live `alerts.jsonl` rows in the record's window
//! `[slot, slot + interval_s)`, by kind, order ignored, a kind attributed
//! to its step by `parity_step_kinds::attribute`; (B) per state key, the
//! Rust value (`LedgerTrace::state`) against the live `poll-state.json`
//! value read in the same cycle (`LiveTrace::state`); (C) the tap's alert
//! presence (Python's non-empty `overdue` means exactly one alert) and its
//! overdue session set against Python's shadow `factory-check.json`; cue
//! text is never compared. A row with no live side for the cycle (no
//! trace or live line; for A, no alert on either side; for C, a stamp
//! older than the cycle) is not compared, never a match. A read error, an
//! unreadable ledger line, a missing Rust side, a tap error or an alert row
//! that did not parse is a difference, never a match. [`render`] prints
//! compared, differed and not compared per row, the match rate over
//! compared, the not-compared share (flagged above 5%) and the verdict
//! against the thresholds, then the A row counts and the unattributed kinds.
//! Test: `step_parity_counts_alerts_per_step_by_kind_and_window`,
//! `step_parity_cycle_without_a_live_row_is_not_compared`,
//! `step_parity_compares_state_by_value`,
//! `step_parity_state_read_error_is_a_difference`,
//! `step_parity_compares_the_tap_with_the_factory_check`,
//! `step_parity_tap_errors_are_differences`,
//! `step_parity_section_renders_rates_and_flags`.

use std::collections::{BTreeMap, BTreeSet};

use super::cutover::Thresholds;
use super::parity::LiveAlert;
use super::parity_step_kinds::{Attribution, STEP_KINDS, UNATTRIBUTED, attribute};
use super::shadow::ShadowRecord;
use crate::poller::steps::ledger_shim::SHIM_STATE_KEYS;
use crate::poller::steps::ledger_trace::{LedgerTrace, PyFactory};

/// The tap step compared in C.
pub const TAP_STEP: &str = "factory_overdue";
/// Python's stamp within this many milliseconds of the cycle's `now` is the cycle's own.
pub const FRESH_MS: i64 = 1000;
/// A not-compared share above this percent is flagged.
pub const NOT_COMPARED_FLAG_PCT: f64 = 5.0;

/// One comparison of one row in one cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Compared and equal.
    Same,
    /// Compared and different, or an error.
    Differs,
    /// No live side (or nothing on either side) for the cycle.
    NotCompared,
}

/// The three counts of one row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Row {
    /// Cycles compared.
    pub compared: u64,
    /// Compared cycles that differed.
    pub differed: u64,
    /// Cycles not compared.
    pub not_compared: u64,
}

impl Row {
    /// Counts one outcome.
    pub fn add(&mut self, o: Outcome) {
        match o {
            Outcome::Same => self.compared += 1,
            Outcome::Differs => {
                self.compared += 1;
                self.differed += 1;
            }
            Outcome::NotCompared => self.not_compared += 1,
        }
    }

    fn plus(self, o: Row) -> Row {
        Row {
            compared: self.compared + o.compared,
            differed: self.differed + o.differed,
            not_compared: self.not_compared + o.not_compared,
        }
    }

    /// Equal share of the compared cycles, percent; `None` when none was compared.
    pub fn match_pct(&self) -> Option<f64> {
        (self.compared > 0)
            .then(|| (self.compared - self.differed) as f64 * 100.0 / self.compared as f64)
    }

    /// Not-compared share of all cycles counted, percent; 0 when none.
    pub fn not_compared_pct(&self) -> f64 {
        let all = self.compared + self.not_compared;
        if all == 0 {
            0.0
        } else {
            self.not_compared as f64 * 100.0 / all as f64
        }
    }

    /// At least `th.min_cycles` compared and at least `th.min_match_pct` equal.
    pub fn meets(&self, th: &Thresholds) -> bool {
        self.compared >= th.min_cycles && self.match_pct().is_some_and(|p| p >= th.min_match_pct)
    }
}

/// Alert rows of one step (A), summed over the compared cycles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AlertRows {
    /// Rows on both sides.
    pub matched: u64,
    /// Rows only the Rust shadow raised.
    pub rust_only: u64,
    /// Rows only the live poller raised.
    pub python_only: u64,
}

/// The per-step section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepReport {
    /// Ok shadow records walked.
    pub cycles: u64,
    /// Those with a ledger trace.
    pub traced: u64,
    /// Ledger lines that did not parse, over all records.
    pub unreadable: u64,
    /// A: one row per attributed step.
    pub alerts: BTreeMap<String, Row>,
    /// A: the alert rows per attributed step.
    pub alert_rows: BTreeMap<String, AlertRows>,
    /// A: unattributed kind to (Rust rows, live rows).
    pub unattributed: BTreeMap<String, (u64, u64)>,
    /// B: one row per state key.
    pub state: BTreeMap<String, Row>,
    /// C: alert presence.
    pub tap_alert: Row,
    /// C: overdue session set.
    pub tap_sessions: Row,
}

/// The steps whose kind is attributed to them, in table order.
fn attributed() -> impl Iterator<Item = (&'static str, &'static str)> {
    STEP_KINDS
        .iter()
        .filter(|(s, k, _)| attribute(k) == Attribution::Step(*s))
        .map(|(s, k, _)| (*s, *k))
}

/// One more Rust (`rust`) or live row.
fn bump(c: &mut (u64, u64), rust: bool) {
    if rust {
        c.0 += 1;
    } else {
        c.1 += 1;
    }
}

/// A: one record's alerts against the live rows in its window.
fn alerts(rep: &mut StepReport, r: &ShadowRecord, live: &[LiveAlert]) {
    let Some(keys) = &r.alert_keys else {
        // No Rust keys: nothing to compare.
        for (step, _) in attributed() {
            rep.alerts
                .entry(step.to_owned())
                .or_default()
                .add(Outcome::NotCompared);
        }
        return;
    };
    let (lo, hi) = (r.slot, r.slot + r.interval_s as i64);
    let mut counts: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let shadow = keys.iter().map(|k| (k.kind.as_str(), true));
    let in_window = live.iter().filter(|a| (lo..hi).contains(&a.ts));
    for (kind, rust) in shadow.chain(in_window.map(|a| (a.key.kind.as_str(), false))) {
        let slot = match attribute(kind) {
            Attribution::Step(s) => counts.entry(s).or_default(),
            Attribution::Unattributed => {
                bump(rep.unattributed.entry(kind.to_owned()).or_default(), rust);
                continue;
            }
            Attribution::Other => continue,
        };
        bump(slot, rust);
    }
    for (step, _) in attributed() {
        let (rc, lc) = counts.get(step).copied().unwrap_or_default();
        let o = match (rc, lc) {
            (0, 0) => Outcome::NotCompared,
            _ if rc == lc => Outcome::Same,
            _ => Outcome::Differs,
        };
        rep.alerts.entry(step.to_owned()).or_default().add(o);
        if o != Outcome::NotCompared {
            let m = rc.min(lc);
            let rows = rep.alert_rows.entry(step.to_owned()).or_default();
            rows.matched += m;
            rows.rust_only += rc - m;
            rows.python_only += lc - m;
        }
    }
}

/// B: one state key of one record.
pub fn state_outcome(t: Option<&LedgerTrace>, key: &str) -> Outcome {
    let Some(t) = t else {
        return Outcome::NotCompared;
    };
    if t.unreadable > 0 {
        return Outcome::Differs;
    }
    let Some(live) = &t.live else {
        return Outcome::NotCompared;
    };
    match (&live.state_error, &live.state, &t.state) {
        (None, Some(l), Some(r)) if l.get(key) == r.get(key) => Outcome::Same,
        // A read error, or a side missing: never a match.
        _ => Outcome::Differs,
    }
}

/// C: (alert presence, overdue sessions) of one record.
pub fn tap_outcomes(t: Option<&LedgerTrace>) -> (Outcome, Outcome) {
    let both = |o| (o, o);
    let Some(t) = t else {
        return both(Outcome::NotCompared);
    };
    if t.unreadable > 0 {
        return both(Outcome::Differs);
    }
    let Some(live) = &t.live else {
        return both(Outcome::NotCompared);
    };
    let py: &PyFactory = match (&live.factory, &live.factory_error) {
        (Some(p), None) => p,
        _ => return both(Outcome::Differs),
    };
    // An older stamp is another cycle's: no live side for this one.
    if (py.ts_ms - live.now_ms).abs() > FRESH_MS {
        return both(Outcome::NotCompared);
    }
    let tap = t.taps.iter().find(|x| x.step == TAP_STEP);
    let Some(tap) = tap.filter(|x| x.error.is_none() && x.unparsed == 0) else {
        return both(Outcome::Differs);
    };
    let same = |b: bool| if b { Outcome::Same } else { Outcome::Differs };
    let want = usize::from(!py.overdue.is_empty());
    let set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<_>>();
    (
        same(tap.alerts.len() == want),
        same(set(&tap.overdue) == set(&py.overdue)),
    )
}

/// Why: the per-step parity over a window's ok shadow records (#12301 wire-3d).
/// What: see the module docs; `live` are the live `alerts.jsonl` rows.
/// Test: `step_parity_counts_alerts_per_step_by_kind_and_window`,
/// `step_parity_cycle_without_a_live_row_is_not_compared`.
pub fn tally(records: &[&ShadowRecord], live: &[LiveAlert]) -> StepReport {
    let mut rep = StepReport::default();
    for r in records {
        rep.cycles += 1;
        let t = r.ledger.as_ref();
        if let Some(t) = t {
            rep.traced += 1;
            rep.unreadable += t.unreadable;
        }
        alerts(&mut rep, r, live);
        for k in SHIM_STATE_KEYS {
            rep.state
                .entry(k.to_owned())
                .or_default()
                .add(state_outcome(t, k));
        }
        let (a, s) = tap_outcomes(t);
        rep.tap_alert.add(a);
        rep.tap_sessions.add(s);
    }
    rep
}

fn line(name: &str, r: &Row, th: &Thresholds) -> String {
    let pct = r
        .match_pct()
        .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.1}%"));
    let share = r.not_compared_pct();
    let flag = if share > NOT_COMPARED_FLAG_PCT {
        " (over 5%)"
    } else {
        ""
    };
    let verdict = if r.meets(th) { "meets" } else { "below" };
    format!(
        "{name}: compared {} / differed {} / not compared {}; match {pct}; not compared {share:.1}%{flag}; {verdict}\n",
        r.compared, r.differed, r.not_compared
    )
}

/// Why: the per-step section of `parity` output (#12301 wire-3d).
/// What: one line per row (A per attributed step, B per state key, C
/// presence and sessions) and an overall line, then the A alert rows and
/// the unattributed kinds; "meets" is at least `th.min_cycles` compared
/// and `th.min_match_pct` equal.
/// Test: `step_parity_section_renders_rates_and_flags`.
pub fn render(r: &StepReport, th: &Thresholds) -> String {
    let mut s = format!(
        "per-step parity (#12301): {} ok shadow cycles, {} with a ledger trace, {} ledger lines unreadable; target {:.1}% over {} compared\n",
        r.cycles, r.traced, r.unreadable, th.min_match_pct, th.min_cycles
    );
    let mut total = Row::default();
    let mut add = |s: &mut String, name: String, row: Row| {
        total = total.plus(row);
        *s += &line(&name, &row, th);
    };
    for (step, _) in attributed() {
        let row = r.alerts.get(step).copied().unwrap_or_default();
        add(&mut s, format!("  A alerts {step}"), row);
    }
    for k in SHIM_STATE_KEYS {
        let row = r.state.get(k).copied().unwrap_or_default();
        add(&mut s, format!("  B state {k}"), row);
    }
    add(
        &mut s,
        format!("  C tap {TAP_STEP} alert presence"),
        r.tap_alert,
    );
    add(
        &mut s,
        format!("  C tap {TAP_STEP} overdue sessions"),
        r.tap_sessions,
    );
    s += &line("  overall", &total, th);
    for (step, _) in attributed() {
        let a = r.alert_rows.get(step).copied().unwrap_or_default();
        s += &format!(
            "  A alert rows {step}: matched {} / Rust-only {} / Python-only {}\n",
            a.matched, a.rust_only, a.python_only
        );
    }
    for (kind, why) in UNATTRIBUTED {
        let (rust, live) = r.unattributed.get(kind).copied().unwrap_or_default();
        s += &format!(
            "  A unattributed {kind}: Rust rows {rust} / live rows {live} (also: {why})\n"
        );
    }
    s
}
