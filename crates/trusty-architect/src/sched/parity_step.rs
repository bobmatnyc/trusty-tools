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
//! alert) and its overdue session set against Python's shadow
//! `factory-check.json`; cue text is never compared. A row with no
//! evidence for the cycle (no ledger trace; no live line; for A, no Rust
//! keys or no alert on either side; for B, a live state whose mtime is
//! more than [`STALE_INTERVALS`] intervals old; for C, a stamp older than
//! the cycle) is not compared, never a match. A read error, an
//! unreadable ledger line, a missing Rust side, a tap error or an alert row
//! that did not parse is a difference, never a match. [`render`] prints
//! compared, differed and not compared per row, the match rate over
//! compared, the not-compared share (flagged above 5%) and the verdict
//! against the thresholds, then the A row counts and the unattributed kinds.
//! #12301 wire-3e: [`StepReport::passes`] is part of the parity verdict by
//! default: a row below the thresholds, or with more than
//! [`NOT_COMPARED_FLAG_PCT`] of its cycles not compared, fails it. An A row
//! with fewer than [`ALERT_EVIDENCE_MIN`] compared cycles and more than that
//! share not compared has insufficient alert evidence: [`gated`] lifts the
//! share rule for it, fails it on any differed cycle, and passes it only
//! when its step's B row ([`STEP_STATE_KEYS`]) passes; a step with no B row
//! fails.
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
//! `step_parity_tap_errors_are_differences`,
//! `step_parity_section_renders_rates_and_flags`,
//! `parity_verdict_fails_on_a_step_row_below_threshold`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::cutover::Thresholds;
use super::parity::LiveAlert;
use super::parity_step_kinds::{Attribution, STEP_KINDS, UNATTRIBUTED, attribute};
use super::shadow::ShadowRecord;
use crate::poller::steps::ledger_shim::SHIM_STATE_KEYS;
use crate::poller::steps::ledger_trace::{LedgerTrace, LiveTrace, PyFactory};

/// The tap step compared in C.
pub const TAP_STEP: &str = "factory_overdue";
/// Python's stamp within this many milliseconds of the cycle's `now` is the cycle's own.
pub const FRESH_MS: i64 = 1000;
/// A not-compared share above this percent is flagged.
pub const NOT_COMPARED_FLAG_PCT: f64 = 5.0;
/// 120: an A row with fewer compared cycles has insufficient alert evidence;
/// it is the default `--min-cycles` (2 h at 60 s), below which a row can
/// never pass the normal gate.
pub const ALERT_EVIDENCE_MIN: u64 = 120;
/// `(A step, B state key)` of the steps that leave a state key.
pub const STEP_STATE_KEYS: [(&str, &str); 3] = [
    ("morning_brief", "morning_brief"),
    ("dream", "dream"),
    ("exited_step", EXITED_KEY),
];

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
    /// Test: `step_gate_fails_a_fully_compared_row_below_the_match_rate`,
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
    /// What: every row of [`gated`] passes; a report with no ledger trace
    /// has no compared row, so it fails.
    /// Test: `parity_verdict_fails_on_a_step_row_below_threshold`,
    /// `parity_verdict_fails_when_no_cycle_carries_a_ledger_trace`.
    pub fn passes(&self, th: &Thresholds) -> bool {
        self.failing(th).is_empty()
    }
}

/// The A rows, one per attributed step, in table order.
fn alert_rows(r: &StepReport) -> Vec<(&'static str, Row)> {
    attributed()
        .map(|(step, _)| (step, r.alerts.get(step).copied().unwrap_or_default()))
        .collect()
}

/// The B rows, one per state key, then the two C rows.
fn state_tap_rows(r: &StepReport) -> Vec<(String, Row)> {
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

/// One row of [`rows`] with its gate verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gated {
    /// The row's name, as [`rows`] gives it.
    pub name: String,
    /// The row's counts.
    pub row: Row,
    /// The row passes the gate.
    pub ok: bool,
    /// For an A row on insufficient alert evidence, why it passes or fails.
    pub insufficient: Option<String>,
}

/// Why: a quiet step raises no alert on either side in most cycles, so its
/// A row is mostly not compared and failed every real run (#12301 wire-3e
/// ruling, option 2).
/// What: every row of [`rows`] with [`Row::gate_ok`], except an A row with
/// fewer than [`ALERT_EVIDENCE_MIN`] compared and over
/// [`NOT_COMPARED_FLAG_PCT`] not compared: it fails on any differed cycle,
/// and otherwise passes only when its step's B row ([`STEP_STATE_KEYS`])
/// passes [`Row::gate_ok`]; a step with no B row fails.
/// Test: `insufficient_alert_row_fails_on_one_differed_cycle`,
/// `insufficient_alert_row_fails_without_a_passing_b_row`,
/// `insufficient_alert_row_passes_with_a_passing_b_row`.
pub fn gated(r: &StepReport, th: &Thresholds) -> Vec<Gated> {
    let mut out: Vec<Gated> = alert_rows(r)
        .into_iter()
        .map(|(step, row)| {
            let name = format!("A alerts {step}");
            // #12301: the not-compared rule is lifted only below ALERT_EVIDENCE_MIN.
            let lifted =
                row.compared < ALERT_EVIDENCE_MIN && row.not_compared_pct() > NOT_COMPARED_FLAG_PCT;
            if !lifted {
                let ok = row.gate_ok(th);
                return Gated {
                    name,
                    row,
                    ok,
                    insufficient: None,
                };
            }
            let b = STEP_STATE_KEYS
                .iter()
                .find(|(s, _)| *s == step)
                .map(|(_, k)| (*k, state_row(r, k)));
            let (ok, why) = match b {
                // #12301: any mismatch fails, whatever the count.
                _ if row.differed > 0 => (false, "a compared cycle differed".to_owned()),
                // #12301: a step with no B row has no other evidence: it fails.
                None => (false, "no B state row for this step".to_owned()),
                Some((k, b)) if b.gate_ok(th) => (true, format!("B state {k} meets")),
                Some((k, _)) => (false, format!("B state {k} below")),
            };
            Gated {
                name,
                row,
                ok,
                insufficient: Some(why),
            }
        })
        .collect();
    out.extend(state_tap_rows(r).into_iter().map(|(name, row)| Gated {
        ok: row.gate_ok(th),
        name,
        row,
        insufficient: None,
    }));
    out
}

/// Why: the parity output must say why the per-step rows fail the verdict,
/// also when no record carries a ledger trace and the section is not printed
/// (#12301 wire-3e).
/// What: one `step gate (#12301): PASS ...` or `FAIL ...` line naming the
/// failing rows, and on PASS how many A rows passed on insufficient alert
/// evidence.
/// Test: `parity_verdict_fails_when_no_cycle_carries_a_ledger_trace`,
/// `insufficient_alert_row_passes_with_a_passing_b_row`.
pub fn gate_line(r: &StepReport, th: &Thresholds) -> String {
    let all = gated(r, th);
    let failing: Vec<&str> = all
        .iter()
        .filter(|g| !g.ok)
        .map(|g| g.name.as_str())
        .collect();
    if failing.is_empty() {
        // #12301: say when a pass rests on the insufficient-evidence rule.
        let lifted = all.iter().filter(|g| g.insufficient.is_some()).count();
        return format!(
            "step gate (#12301): PASS, every per-step row has at least {} compared, {:.1}% equal and at most {NOT_COMPARED_FLAG_PCT:.1}% not compared, except {lifted} A rows on insufficient alert evidence (no differed cycle, B row meets)\n",
            th.min_cycles, th.min_match_pct
        );
    }
    format!(
        "step gate (#12301): FAIL, {} of {} per-step rows below {:.1}% over {} compared or over {NOT_COMPARED_FLAG_PCT:.1}% not compared: {}\n",
        failing.len(),
        all.len(),
        th.min_match_pct,
        th.min_cycles,
        failing.join(", ")
    )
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
/// How many poll intervals old the live `poll-state.json` may be.
pub const STALE_INTERVALS: i64 = 2;
/// The staleness bound when a record has no interval (`interval_s` 0).
pub const STALE_FALLBACK_MS: i64 = 120_000;

/// The live state's mtime is within `STALE_INTERVALS` poll intervals of the
/// cycle's `now` (`STALE_FALLBACK_MS` with no interval); no mtime is stale.
fn fresh(live: &LiveTrace, interval_s: u64) -> bool {
    let bound = match i64::try_from(interval_s) {
        Ok(0) | Err(_) => STALE_FALLBACK_MS,
        Ok(s) => s.saturating_mul(1000).saturating_mul(STALE_INTERVALS),
    };
    live.state_mtime_ms
        .is_some_and(|m| live.now_ms.saturating_sub(m) <= bound)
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
                .add(state_outcome(t, k, r.interval_s));
        }
        let (a, s) = tap_outcomes(t);
        rep.tap_alert.add(a);
        rep.tap_sessions.add(s);
    }
    rep
}

fn line(name: &str, r: &Row, ok: bool) -> String {
    let pct = r
        .match_pct()
        .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.1}%"));
    let share = r.not_compared_pct();
    let flag = if share > NOT_COMPARED_FLAG_PCT {
        " (over 5%)"
    } else {
        ""
    };
    // #12301 wire-3e: the row's word is its gate verdict, so the section agrees with the exit code.
    let verdict = if ok { "meets" } else { "below" };
    format!(
        "{name}: compared {} / differed {} / not compared {}; match {pct}; not compared {share:.1}%{flag}; {verdict}\n",
        r.compared, r.differed, r.not_compared
    )
}

/// One printed row: an insufficient A row says so, with its compared count.
fn gated_line(g: &Gated) -> String {
    match &g.insufficient {
        // #12301: a lifted row is not a 95% verdict; print it as what it is.
        Some(why) => format!(
            "  {}: insufficient alert evidence, compared {} / differed {} / not compared {}; {}; {}\n",
            g.name,
            g.row.compared,
            g.row.differed,
            g.row.not_compared,
            why,
            if g.ok { "meets" } else { "below" }
        ),
        None => line(&format!("  {}", g.name), &g.row, g.ok),
    }
}

/// Why: the per-step section of `parity` output (#12301 wire-3d).
/// What: one line per row (A per attributed step, B per state key, C
/// presence and sessions) and an overall line, then the A alert rows and
/// the unattributed kinds; "meets" is the row's [`gated`] verdict, and an
/// A row on insufficient alert evidence prints as such with its counts.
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
    s += &line("  overall", &total, total.gate_ok(th));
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
