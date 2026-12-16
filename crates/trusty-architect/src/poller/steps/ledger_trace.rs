//! #12301 wire-3c: the per-step and tap lines of the Rust ledger half.
//!
//! Why: a shadow cycle is compared with the Python poller per step, and a
//! step with no alert (or only a state change) is invisible to the alert
//! join; the factory tap's alerts never join the cycle's alerts at all.
//! What: [`step_line`] is `ledger-step <name> alerts=<n>
//! state_changed=<k1,k2>` (nothing after `=` when no key moved), one per
//! Rust step of a shadow cycle; [`tap_line`] is `ledger-tap: <json>` of a [`TapTrace`] (the
//! step, its error or `null`, its alert keys and the `(session, cue)`
//! pairs it would type), one per tap step of a shadow cycle. [`parse`]
//! reads both back from a dry run's stdout into the [`LedgerTrace`] the
//! shadow record carries; the join of its alert keys is by identity, so
//! the order the halves raise them in does not matter.
//! Test: `ledger_trace_lines_round_trip`,
//! `factory_tap_in_shadow_writes_no_store_and_types_nothing`.

use serde::{Deserialize, Serialize};

use crate::sched::shadow::EventKey;

/// What starts a [`step_line`].
pub const STEP_PREFIX: &str = "ledger-step ";
/// What starts a [`tap_line`].
pub const TAP_PREFIX: &str = "ledger-tap: ";

/// One Rust step of one cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTrace {
    /// The step's name in `ledger_run::STEPS`.
    pub step: String,
    /// The alerts it returned.
    pub alerts: u64,
    /// The poll-state keys it moved.
    pub state_changed: Vec<String>,
}

/// One tap step of a shadow cycle: computed, never sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapTrace {
    /// The step's name in `ledger_cycle::SHADOW_TAP`.
    pub step: String,
    /// Its first `ERROR` line, cleaned, when it failed.
    pub error: Option<String>,
    /// The alerts it would raise.
    pub alerts: Vec<EventKey>,
    /// `(session, cue)` per cue it would type.
    pub text: Vec<(String, String)>,
}

/// The ledger lines of one shadow cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTrace {
    /// One per Rust step, in run order.
    pub steps: Vec<StepTrace>,
    /// One per tap step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taps: Vec<TapTrace>,
}

/// `ledger-step <name> alerts=<n> state_changed=<keys>`.
pub fn step_line(step: &str, alerts: usize, changed: &[&str]) -> String {
    format!(
        "{STEP_PREFIX}{step} alerts={alerts} state_changed={}",
        changed.join(",")
    )
}

/// `ledger-tap: <json>`.
pub fn tap_line(tap: &TapTrace) -> String {
    // A struct of strings always serializes; an empty line is never parsed.
    format!(
        "{TAP_PREFIX}{}",
        serde_json::to_string(tap).unwrap_or_default()
    )
}

fn parse_step(rest: &str) -> Option<StepTrace> {
    let mut parts = rest.split(' ');
    let step = parts.next()?.to_owned();
    let alerts = parts.next()?.strip_prefix("alerts=")?.parse().ok()?;
    let keys = parts.next()?.strip_prefix("state_changed=")?;
    Some(StepTrace {
        step,
        alerts,
        state_changed: keys
            .split(',')
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

/// Why: the shadow record reads the ledger lines out of the dry run's stdout.
/// What: every [`step_line`] and [`tap_line`] in `stdout`, wherever the
/// line puts them; an unreadable one is skipped. `None` when there is none.
/// Test: `ledger_trace_lines_round_trip`.
pub fn parse(stdout: &str) -> Option<LedgerTrace> {
    let mut t = LedgerTrace::default();
    for line in stdout.lines() {
        if let Some(at) = line.find(STEP_PREFIX) {
            t.steps.extend(parse_step(&line[at + STEP_PREFIX.len()..]));
        } else if let Some(at) = line.find(TAP_PREFIX) {
            t.taps
                .extend(serde_json::from_str::<TapTrace>(&line[at + TAP_PREFIX.len()..]).ok());
        }
    }
    (!t.steps.is_empty() || !t.taps.is_empty()).then_some(t)
}
