//! #12301 wire-3d: the per-step parity section of the parity report.
//!
//! Why: the ledger steps move to Rust one by one, and the Architect judges
//! each step (95% over 120 cycles) on three things a shadow cycle can
//! prove: the alerts it raised, the state keys it left, and the factory
//! tap's answer.
//! What: [`tally`] walks the ok shadow records once. Each record gives one
//! [`Outcome`] per row: (A) per ledger step, the record's `alert_keys`
//! against the live `alerts.jsonl` rows in the record's window
//! `[slot, slot + interval_s)`, as `(session, kind)` multisets, order and
//! fingerprint ignored, a kind attributed to its step by
//! `parity_step_kinds::attribute`; any row left on either side differs;
//! (B) per state key, the Rust value (`LedgerTrace::state`) against the
//! live `poll-state.json` value read in the same cycle
//! (`LiveTrace::state`), `exited` by session set and each entry without
//! its detection time `at`, a malformed `exited` never equal; (C) the
//! tap's alert presence (Python's non-empty `overdue` means exactly one
//! alert) and its overdue session set against the live Python poller's
//! `factory-check.json`; cue text is never compared. A row with no
//! evidence for the cycle (no ledger trace; no live line; for A, no Rust
//! keys or no alert on either side; for B, a live state whose mtime is
//! more than [`STALE_INTERVALS`] intervals old; for C, a live stamp as old) is not compared, never a match. A read error, an
//! unreadable ledger line, a missing Rust side, a tap error or an alert row
//! that did not parse is a difference, never a match. [`render`] prints
//! compared, differed and not compared per row, the match rate over
//! compared, the not-compared share (flagged above 5%) and the verdict
//! against the thresholds, then the A row counts and the unattributed kinds.
//! #12301 wire-3e: [`StepReport::passes`] is part of the parity verdict by
//! default: a row below the thresholds, or with more than
//! [`NOT_COMPARED_FLAG_PCT`] of its cycles not compared, fails it. An A row
//! with fewer than [`ALERT_EVIDENCE_MIN`] compared cycles is no alert
//! evidence; [`gated`] (in `parity_step_gate`) decides its step on its B row
//! or leaves it out of the gate, and any differed cycle fails.
//! Test: `step_parity_counts_alerts_per_step_by_kind_and_window`,
//! `step_parity_cycle_without_a_live_row_is_not_compared`,
//! `step_parity_compares_state_by_value`,
//! `step_parity_state_read_error_is_a_difference`,
//! `step_parity_stale_live_state_is_not_compared`,
//! `step_parity_alerts_match_by_session_and_kind`,
//! `step_parity_cycle_without_a_ledger_trace_compares_no_step`,
//! `step_parity_exited_ignores_the_detection_time`,
//! `step_parity_exited_session_on_one_side_differs`,
//! `step_parity_compares_the_tap_with_the_factory_check`,
//! `step_parity_tap_accepts_the_live_stamp_within_two_intervals`,
//! `step_parity_tap_errors_are_differences`,
//! `step_parity_section_renders_rates_and_flags`,
//! `parity_verdict_fails_on_a_differed_step_cycle`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::cutover::Thresholds;
use super::parity::LiveAlert;
use super::parity_step_gate::gated_line;
use super::parity_step_kinds::{Attribution, STEP_KINDS, UNATTRIBUTED, attribute};
// #12301: the gate lives in `parity_step_gate`; re-exported for callers.
pub use super::parity_step_gate::{
    ALERT_EVIDENCE_MIN, Evidence, Gated, STEP_STATE_KEYS, evidence_lists, gate_line, gated,
};
use super::shadow::ShadowRecord;
use crate::poller::steps::ledger_shim::SHIM_STATE_KEYS;
use crate::poller::steps::ledger_trace::{LedgerTrace, LiveTrace, PyFactory};

/// The tap step compared in C.
pub const TAP_STEP: &str = "factory_overdue";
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

    /// Why: a row passes the parity gate only on enough compared evidence
    /// (#12301 wire-3e ruling: a step below the threshold, or with more than
    /// 5% of its cycles not compared, fails the gate).
    /// What: [`Row::meets`] and a not-compared share at most [`NOT_COMPARED_FLAG_PCT`].
    /// Test: `step_gate_fails_a_row_below_the_match_rate_or_min_compared`,
    /// `parity_verdict_fails_when_a_row_is_over_five_percent_not_compared`.
    pub fn gate_ok(&self, th: &Thresholds) -> bool {
        self.meets(th) && self.not_compared_pct() <= NOT_COMPARED_FLAG_PCT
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

impl StepReport {
    /// The names of the rows that fail [`gated`], in print order.
    pub fn failing(&self, th: &Thresholds) -> Vec<String> {
        gated(self, th)
            .into_iter()
            .filter(|g| !g.ok)
            .map(|g| g.name)
            .collect()
    }

    /// Why: the parity verdict takes the per-step rows into account by
    /// default (#12301 wire-3e).
    /// What: no row of [`gated`] fails; a report with no ledger trace has
    /// no compared B or C row, so it fails.
    /// Test: `parity_verdict_fails_on_a_differed_step_cycle`,
    /// `parity_verdict_fails_when_no_cycle_carries_a_ledger_trace`.
    pub fn passes(&self, th: &Thresholds) -> bool {
        self.failing(th).is_empty()
    }
}

/// The A rows, one per attributed step, in table order.
pub(super) fn alert_rows(r: &StepReport) -> Vec<(&'static str, Row)> {
    attributed()
        .map(|(step, _)| (step, r.alerts.get(step).copied().unwrap_or_default()))
        .collect()
}

/// The B rows, one per state key, then the two C rows.
pub(super) fn state_tap_rows(r: &StepReport) -> Vec<(String, Row)> {
    let mut out: Vec<(String, Row)> = SHIM_STATE_KEYS
        .iter()
        .map(|k| (format!("B state {k}"), state_row(r, k)))
        .collect();
    out.push((format!("C tap {TAP_STEP} alert presence"), r.tap_alert));
    out.push((format!("C tap {TAP_STEP} overdue sessions"), r.tap_sessions));
    out
}

fn state_row(r: &StepReport, key: &str) -> Row {
    r.state.get(key).copied().unwrap_or_default()
}

/// Every row of the section, named as [`render`] prints it, in print order:
/// A per attributed step, B per state key, then the two C rows.
pub fn rows(r: &StepReport) -> Vec<(String, Row)> {
    let mut out: Vec<(String, Row)> = alert_rows(r)
        .into_iter()
        .map(|(step, row)| (format!("A alerts {step}"), row))
        .collect();
    out.extend(state_tap_rows(r));
    out
}

/// The steps whose kind is attributed to them, in table order.
fn attributed() -> impl Iterator<Item = (&'static str, &'static str)> {
    STEP_KINDS
        .iter()
        .filter(|(s, k, _)| attribute(k) == Attribution::Step(s))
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

/// Rust and live row counts per `(session, kind)` of one step.
type Rows<'a> = BTreeMap<(&'a str, &'a str), (u64, u64)>;

/// A: one record's alerts against the live rows in its window.
fn alerts(rep: &mut StepReport, r: &ShadowRecord, live: &[LiveAlert]) {
    // #12301: no ledger trace or no Rust keys is no Rust evidence: not compared.
    let keys = match (&r.ledger, &r.alert_keys) {
        (Some(_), Some(keys)) => keys,
        _ => {
            for (step, _) in attributed() {
                rep.alerts
                    .entry(step.to_owned())
                    .or_default()
                    .add(Outcome::NotCompared);
            }
            return;
        }
    };
    let (lo, hi) = (r.slot, r.slot + r.interval_s as i64);
    let mut by_step: BTreeMap<&str, Rows<'_>> = BTreeMap::new();
    let shadow = keys
        .iter()
        .map(|k| (k.session.as_str(), k.kind.as_str(), true));
    let in_window = live
        .iter()
        .filter(|a| (lo..hi).contains(&a.ts))
        .map(|a| (a.key.session.as_str(), a.key.kind.as_str(), false));
    for (session, kind, rust) in shadow.chain(in_window) {
        match attribute(kind) {
            Attribution::Step(s) => {
                let rows = by_step.entry(s).or_default();
                bump(rows.entry((session, kind)).or_default(), rust);
            }
            Attribution::Unattributed => {
                bump(rep.unattributed.entry(kind.to_owned()).or_default(), rust);
            }
            Attribution::Other => {}
        }
    }
    for (step, _) in attributed() {
        // #12301: rows match by (session, kind) multiset, never by count.
        let mut a = AlertRows::default();
        for (rc, lc) in by_step.get(step).into_iter().flat_map(|m| m.values()) {
            let m = (*rc).min(*lc);
            a.matched += m;
            a.rust_only += rc - m;
            a.python_only += lc - m;
        }
        let o = if a == AlertRows::default() {
            Outcome::NotCompared
        } else if a.rust_only == 0 && a.python_only == 0 {
            Outcome::Same
        } else {
            Outcome::Differs
        };
        rep.alerts.entry(step.to_owned()).or_default().add(o);
        if o != Outcome::NotCompared {
            let rows = rep.alert_rows.entry(step.to_owned()).or_default();
            rows.matched += a.matched;
            rows.rust_only += a.rust_only;
            rows.python_only += a.python_only;
        }
    }
}

/// The state key whose entries carry a detection time B ignores.
pub const EXITED_KEY: &str = "exited";
/// How many poll intervals old the live poller's files may be.
pub const STALE_INTERVALS: i64 = 2;
/// The staleness bound when a record has no interval (`interval_s` 0).
pub const STALE_FALLBACK_MS: i64 = 120_000;

/// `STALE_INTERVALS` poll intervals, `STALE_FALLBACK_MS` with no interval.
fn stale_ms(interval_s: u64) -> i64 {
    match i64::try_from(interval_s) {
        Ok(0) | Err(_) => STALE_FALLBACK_MS,
        Ok(s) => s.saturating_mul(1000).saturating_mul(STALE_INTERVALS),
    }
}

/// The live state's mtime is within [`stale_ms`] of the cycle's `now`; no
/// mtime is stale.
fn fresh(live: &LiveTrace, interval_s: u64) -> bool {
    live.state_mtime_ms
        .is_some_and(|m| live.now_ms.saturating_sub(m) <= stale_ms(interval_s))
}

/// Session name to its `exited` entry without `at`.
type Exited<'a> = BTreeMap<&'a str, Map<String, Value>>;

/// `exited` as an [`Exited`]; `None` when absent, `Err` when it or an
/// entry is not a JSON object.
fn exited_view(v: Option<&Value>) -> Result<Option<Exited<'_>>, ()> {
    let Some(v) = v else {
        return Ok(None);
    };
    let entries = v.as_object().ok_or(())?;
    let mut out = Exited::new();
    for (name, e) in entries {
        let mut e = e.as_object().ok_or(())?.clone();
        e.remove("at");
        out.insert(name.as_str(), e);
    }
    Ok(Some(out))
}

/// One key of both states equal: `exited` by session set and each entry
/// without `at`, a malformed side never equal; any other key by value.
fn same_key(l: &Map<String, Value>, r: &Map<String, Value>, key: &str) -> bool {
    if key != EXITED_KEY {
        return l.get(key) == r.get(key);
    }
    match (exited_view(l.get(key)), exited_view(r.get(key))) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// B: one state key of one record; `interval_s` is the record's.
/// Test: `step_parity_stale_live_state_is_not_compared`,
/// `step_parity_exited_ignores_the_detection_time`.
pub fn state_outcome(t: Option<&LedgerTrace>, key: &str, interval_s: u64) -> Outcome {
    let Some(t) = t else {
        return Outcome::NotCompared;
    };
    if t.unreadable > 0 {
        return Outcome::Differs;
    }
    let Some(live) = &t.live else {
        return Outcome::NotCompared;
    };
    let (None, Some(l), Some(r)) = (&live.state_error, &live.state, &t.state) else {
        // A read error, or a side missing: never a match.
        return Outcome::Differs;
    };
    // #12301: a live state the poller did not rewrite lately is another cycle's.
    if !fresh(live, interval_s) {
        return Outcome::NotCompared;
    }
    if same_key(l, r, key) {
        Outcome::Same
    } else {
        Outcome::Differs
    }
}

/// C: (alert presence, overdue sessions) of one record; `interval_s` is the
/// record's.
pub fn tap_outcomes(t: Option<&LedgerTrace>, interval_s: u64) -> (Outcome, Outcome) {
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
    // #12301 ruling E: the live poller writes the stamp in its own cycle, so
    // it is as old as the live state may be; an older one is no live side.
    if (py.ts_ms - live.now_ms).abs() > stale_ms(interval_s) {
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
                .add(state_outcome(t, k, r.interval_s));
        }
        let (a, s) = tap_outcomes(t, r.interval_s);
        rep.tap_alert.add(a);
        rep.tap_sessions.add(s);
    }
    rep
}

pub(super) fn line(name: &str, r: &Row, ok: bool) -> String {
    // #12301 wire-3e: the row's word is its gate verdict, so the section agrees with the exit code.
    let verdict = if ok { "meets" } else { "below" };
    format!("{}; {verdict}\n", counts(name, r))
}

/// A row's counts, rates and over-5% flag, with no verdict word.
fn counts(name: &str, r: &Row) -> String {
    let pct = r
        .match_pct()
        .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.1}%"));
    let share = r.not_compared_pct();
    let flag = if share > NOT_COMPARED_FLAG_PCT {
        " (over 5%)"
    } else {
        ""
    };
    format!(
        "{name}: compared {} / differed {} / not compared {}; match {pct}; not compared {share:.1}%{flag}",
        r.compared, r.differed, r.not_compared
    )
}

/// Why: the per-step section of `parity` output (#12301 wire-3d).
/// What: one line per row (A per attributed step, B per state key, C
/// presence and sessions) and an overall line, then the A alert rows and
/// the unattributed kinds; "meets" is the row's [`gated`] verdict, and an
/// A row with no alert evidence prints as such, naming what decides its
/// step (#12301). The overall line sums every row and carries no
/// meets/below word: the step gate line is the verdict.
/// Test: `step_parity_section_renders_rates_and_flags`.
pub fn render(r: &StepReport, th: &Thresholds) -> String {
    let mut s = format!(
        "per-step parity (#12301): {} ok shadow cycles, {} with a ledger trace, {} ledger lines unreadable; target {:.1}% over {} compared\n",
        r.cycles, r.traced, r.unreadable, th.min_match_pct, th.min_cycles
    );
    let mut total = Row::default();
    for g in gated(r, th) {
        total = total.plus(g.row);
        s += &gated_line(&g);
    }
    // #12301: a summed total is no gate verdict; no meets/below word.
    s += &format!(
        "{}; see the step gate line for the verdict\n",
        counts("  overall (all rows)", &total)
    );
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
