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
//! #12301 wire-3d: a shadow cycle also logs [`state_line`] (the three
//! state keys after the Rust steps) and [`live_line`] (a [`LiveTrace`]:
//! the live poll state's three keys and Python's shadow
//! `factory-check.json`, read after the Python remainder); the tap line
//! carries the overdue sessions and the count of alert rows that did not
//! parse. A ledger line that does not parse is counted in
//! [`LedgerTrace::unreadable`], never dropped.
//! Test: `ledger_trace_lines_round_trip`,
//! `factory_tap_in_shadow_writes_no_store_and_types_nothing`,
//! `ledger_trace_counts_unreadable_lines`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sched::shadow::EventKey;

/// What starts a [`step_line`].
pub const STEP_PREFIX: &str = "ledger-step ";
/// What starts a [`tap_line`].
pub const TAP_PREFIX: &str = "ledger-tap: ";
/// What starts a [`state_line`] (#12301 wire-3d).
pub const STATE_PREFIX: &str = "ledger-state: ";
/// What starts a [`live_line`] (#12301 wire-3d).
pub const LIVE_PREFIX: &str = "ledger-live: ";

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
    /// The overdue sessions, one per overdue row (#12301 wire-3d).
    #[serde(default)]
    pub overdue: Vec<String>,
    /// Alert rows that lacked a field and so are not in `alerts`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unparsed: u64,
}

/// Python's shadow `factory-check.json` of one cycle (#12301 wire-3d).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PyFactory {
    /// Its `ts`, in milliseconds.
    pub ts_ms: i64,
    /// Its `overdue` sessions.
    pub overdue: Vec<String>,
}

/// The live reads of one shadow cycle, after the Python remainder (#12301 wire-3d).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTrace {
    /// The cycle's `now`, in milliseconds.
    pub now_ms: i64,
    /// The three state keys of the live `poll-state.json` it has.
    pub state: Option<Map<String, Value>>,
    /// Why the live poll state could not be read.
    pub state_error: Option<String>,
    /// The live `poll-state.json` mtime, in milliseconds; `None` when it
    /// could not be read or the line predates it. The parity does not
    /// compare a state with no fresh mtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_mtime_ms: Option<i64>,
    /// Python's shadow `factory-check.json`.
    pub factory: Option<PyFactory>,
    /// Why `factory-check.json` could not be read.
    pub factory_error: Option<String>,
}

/// The ledger lines of one shadow cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTrace {
    /// One per Rust step, in run order.
    pub steps: Vec<StepTrace>,
    /// One per tap step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taps: Vec<TapTrace>,
    /// The three state keys the Rust steps left (#12301 wire-3d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Map<String, Value>>,
    /// The live reads (#12301 wire-3d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveTrace>,
    /// Ledger lines that did not parse (#12301 wire-3d).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unreadable: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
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

/// `ledger-state: <json object>` (#12301 wire-3d).
pub fn state_line(state: &Map<String, Value>) -> String {
    format!(
        "{STATE_PREFIX}{}",
        serde_json::to_string(state).unwrap_or_default()
    )
}

/// `ledger-live: <json>` (#12301 wire-3d).
pub fn live_line(live: &LiveTrace) -> String {
    format!(
        "{LIVE_PREFIX}{}",
        serde_json::to_string(live).unwrap_or_default()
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

/// The text after `prefix` on `line`, wherever the line puts it.
fn after<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    line.find(prefix).map(|at| &line[at + prefix.len()..])
}

/// Why: the shadow record reads the ledger lines out of the dry run's stdout.
/// What: every [`step_line`], [`tap_line`], [`state_line`] and
/// [`live_line`] in `stdout`, wherever the line puts them; one that does
/// not parse adds 1 to [`LedgerTrace::unreadable`] (#12301 wire-3d). `None`
/// when there is no ledger line at all.
/// Test: `ledger_trace_lines_round_trip`, `ledger_trace_counts_unreadable_lines`.
pub fn parse(stdout: &str) -> Option<LedgerTrace> {
    let mut t = LedgerTrace::default();
    let mut any = false;
    for line in stdout.lines() {
        let read = if let Some(rest) = after(line, STEP_PREFIX) {
            parse_step(rest).is_some_and(|s| {
                t.steps.push(s);
                true
            })
        } else if let Some(rest) = after(line, TAP_PREFIX) {
            serde_json::from_str::<TapTrace>(rest).is_ok_and(|tap| {
                t.taps.push(tap);
                true
            })
        } else if let Some(rest) = after(line, STATE_PREFIX) {
            serde_json::from_str::<Map<String, Value>>(rest).is_ok_and(|s| {
                t.state = Some(s);
                true
            })
        } else if let Some(rest) = after(line, LIVE_PREFIX) {
            serde_json::from_str::<LiveTrace>(rest).is_ok_and(|l| {
                t.live = Some(l);
                true
            })
        } else {
            continue;
        };
        any = true;
        // #12301 wire-3d: an unreadable ledger line is counted, never dropped.
        if !read {
            t.unreadable += 1;
        }
    }
    any.then_some(t)
}
