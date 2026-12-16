//! #12301 wire-3e: the per-step gate of the parity verdict.
//!
//! Why: a quiet step raises no alert on either side in most cycles, so its
//! A (alert) row has few compared cycles. The Architect's final gate ruling
//! decides such a step on its B (state) row, or leaves it out of the gate,
//! and the verdict line names both cases so no exclusion passes unseen.
//! What: [`gated`] gives each row of
//! [`rows`](super::parity_step::rows) its [`Evidence`] and verdict. An A row
//! with fewer than [`ALERT_EVIDENCE_MIN`] compared cycles is no alert
//! evidence: its step is on state evidence only when it has a B row
//! ([`STEP_STATE_KEYS`]), which then gates the step, and has no gate
//! evidence otherwise, out of the gate. Every other row passes on
//! [`Row::gate_ok`]. A differed compared cycle fails any row, in the gate or
//! not. [`gate_line`] prints the verdict with both step lists, `none` when
//! a list is empty. The lists walk [`STEPS`], so a step with no A or C row
//! is named too, with its reason.
//! Test: `gate_line_names_the_state_evidence_only_steps`,
//! `gate_line_names_the_no_gate_evidence_steps`,
//! `differed_cycle_in_a_no_gate_evidence_step_fails_the_gate`,
//! `gate_line_names_every_step_with_no_row_on_a_pass`.

use super::cutover::Thresholds;
use super::parity_step::{
    EXITED_KEY, NOT_COMPARED_FLAG_PCT, Row, StepReport, TAP_STEP, alert_rows, line, state_tap_rows,
};
use super::parity_step_kinds::STEP_KINDS;
use crate::poller::steps::ledger_run::STEPS;
use crate::poller::steps::ledger_shim::SHIM_STATE_KEYS;

/// 120 (2 h at 60 s, the default `--min-cycles`): an A row with fewer
/// compared cycles is no alert evidence.
pub const ALERT_EVIDENCE_MIN: u64 = 120;
/// `(A step, B state key)` of the steps that leave a state key.
pub const STEP_STATE_KEYS: [(&str, &str); 3] = [
    ("morning_brief", "morning_brief"),
    ("dream", "dream"),
    ("exited_step", EXITED_KEY),
];

/// What one row of [`gated`] rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// In the gate on its own counts.
    Gated,
    /// An A row with no alert evidence; the B row of `key` gates the step.
    StateOnly {
        /// The A step.
        step: &'static str,
        /// Its B state key.
        key: &'static str,
    },
    /// An A row with no alert evidence and no B row: out of the gate.
    NoGate {
        /// The A step.
        step: &'static str,
    },
}

/// One row of [`rows`](super::parity_step::rows) with its gate verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gated {
    /// The row's name, as `rows` gives it.
    pub name: String,
    /// The row's counts.
    pub row: Row,
    /// The row does not fail the gate.
    pub ok: bool,
    /// What the row rests on.
    pub evidence: Evidence,
}

/// Why: the final wire-3e gate ruling (#12301): a quiet A row is no alert
/// evidence, its step rests on its B row or on nothing, and a mismatch
/// fails whatever the count.
/// What: every row of [`rows`](super::parity_step::rows) in print order. An
/// A row under [`ALERT_EVIDENCE_MIN`] compared is [`Evidence::StateOnly`]
/// when [`STEP_STATE_KEYS`] gives its step a B row, else
/// [`Evidence::NoGate`]; either passes only with no differed cycle. Any
/// other row is [`Evidence::Gated`] and passes on [`Row::gate_ok`] with no
/// differed cycle.
/// Test: `differed_cycle_in_a_no_gate_evidence_step_fails_the_gate`,
/// `insufficient_alert_row_fails_on_one_differed_cycle`,
/// `insufficient_alert_row_fails_with_a_failing_b_row`.
pub fn gated(r: &StepReport, th: &Thresholds) -> Vec<Gated> {
    let mut out: Vec<Gated> = alert_rows(r)
        .into_iter()
        .map(|(step, row)| {
            // #12301: below N compared, an A row is no alert evidence.
            let b = STEP_STATE_KEYS
                .iter()
                .find(|(s, k)| *s == step && SHIM_STATE_KEYS.contains(k));
            let evidence = match b {
                _ if row.compared >= ALERT_EVIDENCE_MIN => Evidence::Gated,
                Some((_, key)) => Evidence::StateOnly { step, key: *key },
                None => Evidence::NoGate { step },
            };
            verdict(format!("A alerts {step}"), row, evidence, th)
        })
        .collect();
    out.extend(
        state_tap_rows(r)
            .into_iter()
            .map(|(name, row)| verdict(name, row, Evidence::Gated, th)),
    );
    out
}

/// One row's verdict: no differed cycle, and [`Row::gate_ok`] when gated.
fn verdict(name: String, row: Row, evidence: Evidence, th: &Thresholds) -> Gated {
    // #12301: a differed compared cycle fails any row, in the gate or not.
    let ok = row.differed == 0 && (evidence != Evidence::Gated || row.gate_ok(th));
    Gated {
        name,
        row,
        ok,
        evidence,
    }
}

/// The B state key of `step`, when it has a B row.
fn state_key(step: &str) -> Option<&'static str> {
    STEP_STATE_KEYS
        .iter()
        .find(|(s, k)| *s == step && SHIM_STATE_KEYS.contains(k))
        .map(|(_, k)| *k)
}

/// `step (reason)` and whether its B row gates it (`true`) or nothing does
/// (`false`); `None` for a step its A or C row gates.
fn step_evidence(step: &str, all: &[Gated]) -> Option<(bool, String)> {
    if step == TAP_STEP {
        return None;
    }
    let a = format!("A alerts {step}");
    let (state, why) = match all.iter().find(|g| g.name == a).map(|g| g.evidence) {
        Some(Evidence::Gated) => return None,
        Some(Evidence::StateOnly { .. }) => {
            (true, format!("A row under {ALERT_EVIDENCE_MIN} compared"))
        }
        Some(Evidence::NoGate { .. }) => (
            false,
            format!("A row under {ALERT_EVIDENCE_MIN} compared, no B row"),
        ),
        // #12301: no A row: its kind is unattributed, or it raises no alert.
        None => {
            let kind = STEP_KINDS.iter().find(|(s, _, _)| *s == step);
            let alert = kind.map_or_else(
                || "no alert kind".to_owned(),
                |(_, k, _)| format!("alert kind {k} unattributed"),
            );
            if state_key(step).is_some() {
                (true, format!("{alert}, no A row"))
            } else {
                (false, format!("{alert}, no B row"))
            }
        }
    };
    Some((state, format!("{step} ({why})")))
}

/// The steps of [`STEPS`] on state evidence only (`state`) or with no gate
/// evidence, each with its reason, comma-joined in step order; `none` when
/// there is none.
fn steps(all: &[Gated], state: bool) -> String {
    let v: Vec<String> = STEPS
        .iter()
        .filter_map(|s| step_evidence(s, all))
        .filter(|(st, _)| *st == state)
        .map(|(_, s)| s)
        .collect();
    if v.is_empty() {
        "none".to_owned()
    } else {
        v.join(", ")
    }
}

/// Why: every step the gate cannot see on alert evidence is named, so a
/// pass never hides an exclusion (#12301 Fail-Open rule).
/// What: `state evidence only (...): <steps>; no gate evidence (...): <steps>`,
/// each step `name (reason)`, each list `none` when empty. Every step of
/// [`STEPS`] with no A or C row is in one list (#12301).
/// Test: `gate_line_names_the_state_evidence_only_steps`,
/// `gate_line_names_the_no_gate_evidence_steps`,
/// `gate_line_names_every_step_with_no_row_on_a_pass`.
pub fn evidence_lists(r: &StepReport, th: &Thresholds) -> String {
    let all = gated(r, th);
    format!(
        "state evidence only (its B row gates the step): {}; no gate evidence (not in the gate): {}",
        steps(&all, true),
        steps(&all, false)
    )
}

/// Why: the parity output must say why the per-step rows fail the verdict,
/// also when no record carries a ledger trace and the section is not printed
/// (#12301 wire-3e).
/// What: one `step gate (#12301): PASS ...` or `FAIL ...` line naming the
/// failing rows, then both [`evidence_lists`], every time.
/// Test: `parity_verdict_fails_when_no_cycle_carries_a_ledger_trace`,
/// `gate_line_names_the_state_evidence_only_steps`,
/// `gate_line_names_the_no_gate_evidence_steps`.
pub fn gate_line(r: &StepReport, th: &Thresholds) -> String {
    let all = gated(r, th);
    let failing: Vec<&str> = all
        .iter()
        .filter(|g| !g.ok)
        .map(|g| g.name.as_str())
        .collect();
    let lists = evidence_lists(r, th);
    if failing.is_empty() {
        return format!(
            "step gate (#12301): PASS, no compared cycle differed in any per-step row and every gated row has at least {} compared, {:.1}% equal and at most {NOT_COMPARED_FLAG_PCT:.1}% not compared; {lists}\n",
            th.min_cycles, th.min_match_pct
        );
    }
    format!(
        "step gate (#12301): FAIL, {} of {} per-step rows fail (a compared cycle differed, or a gated row is below {:.1}% over {} compared or over {NOT_COMPARED_FLAG_PCT:.1}% not compared): {}; {lists}\n",
        failing.len(),
        all.len(),
        th.min_match_pct,
        th.min_cycles,
        failing.join(", ")
    )
}

/// One printed row of the per-step section; an A row with no alert
/// evidence says what decides its step.
pub(super) fn gated_line(g: &Gated) -> String {
    let (what, by) = match g.evidence {
        Evidence::Gated => return line(&format!("  {}", g.name), &g.row, g.ok),
        Evidence::StateOnly { key, .. } => (
            "state evidence only",
            format!("B state {key} gates the step"),
        ),
        Evidence::NoGate { .. } => ("no gate evidence", "not in the gate".to_owned()),
    };
    // #12301: a no-alert-evidence row is not a 95% verdict; print it as what it is.
    let word = if g.ok {
        "no differed cycle"
    } else {
        "a compared cycle differed; below"
    };
    format!(
        "  {}: no alert evidence (under {ALERT_EVIDENCE_MIN} compared), compared {} / differed {} / not compared {}; {what}, {by}; {word}\n",
        g.name, g.row.compared, g.row.differed, g.row.not_compared
    )
}
