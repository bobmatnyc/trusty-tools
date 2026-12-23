//! The ledger step's cadence, state keys and result.
//!
//! Why: ten prototype steps read and write the Intent Ledger and the
//! dashboard store. `scripts/fleet-poll-ledger.py` ran them every
//! [`SHIM_EVERY`] until they were ported (#11540, #12301); the cycle still
//! names its ledger step, its clock and its alerts after that shim, so the
//! state files and the dedup keys keep their names.
//! What: [`ShimRun`] is what [`super::ledger_cycle::ledger_step`] returns. A
//! step failure is one [`SHIM_ALERT`] alert in [`ShimRun::failing`], so dedup
//! and `push_due` see it, never only a log line.
//! #12301 wire-3f: the code that started the script is gone: run live, the
//! script would type factory cues next to the Rust step.
//! Test: `tests/ledger_shim.rs`, `no_source_starts_the_ledger_script`.

use serde_json::{Map, Value};

use crate::classify::Alert;
use crate::poller::Config;

/// The alert kind of a ledger step failure.
pub const SHIM_ALERT: &str = "ledger_shim";
/// The ledger step's cadence, in seconds: the prototype's per-cycle run at 60 s.
pub const SHIM_EVERY: f64 = 60.0;
/// The ledger step's name on the [`super::scripts::ScriptSteps::due`] clock.
// #12301 wire-3: `ledger_cycle` keeps the same cadence clock.
pub(crate) const SHIM_STEP: &str = "ledger shim";
/// The `poll-state.json` keys the ledger steps own.
pub const SHIM_STATE_KEYS: [&str; 3] = ["morning_brief", "dream", "exited"];

/// One ledger step's result.
#[derive(Debug, Default)]
pub struct ShimRun {
    /// The steps' own alerts.
    pub alerts: Vec<Alert>,
    /// One `ledger_shim` alert per failure.
    pub failing: Vec<Alert>,
    /// Changed state keys, limited to [`SHIM_STATE_KEYS`].
    pub state: Map<String, Value>,
    /// `poll.log` lines.
    pub log: Vec<String>,
}

/// The poll state the ledger steps read: the run's own `poll-state.json`,
/// or a shadow dry run's own state when set.
pub(crate) fn shim_state_path(cfg: &Config) -> std::path::PathBuf {
    // MB1595 fix round: a shadow dry run's own state, not the seed copy.
    cfg.dry_run_state
        .clone()
        .filter(|_| cfg.shadow)
        .unwrap_or_else(|| cfg.state())
}
