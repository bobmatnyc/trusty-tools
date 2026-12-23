//! Project lifecycle: archive, decommission and restore a tm-registered project (#12287 W2g).
//!
//! Why: the Rust port of `project_lifecycle.py`, `project_lifecycle_ports.py`
//! and `dashboard_lifecycle.py`, frozen at `0fbbc81eed`. The CLI and the
//! dashboard's Projects buttons share one implementation.
//! What: [`execute`] builds the deterministic plan (read-only apart from
//! `git fetch`) and, live, stops at any refusal before any change, then runs
//! sync -> verify-remote (decommission) -> memory copy -> search removal ->
//! move or delete -> registry mark -> ledger. Every call that leaves the
//! process goes through one [`Ports`] object ([`SystemPorts`] in production,
//! a fake in tests). [`cli::run`] is the script's command line;
//! [`dashboard::Lifecycle`] and [`dashboard::handle`] are the
//! `/api/projects/<verb>` routes. Departures from the Python, each removing a
//! silent failure: see `README.md` ("Project lifecycle").
//! Test: `tests/lifecycle_parity.rs` (goldens), `tests/lifecycle_fail_closed.rs`.

pub mod cli;
pub mod dashboard;
mod execute;
mod facts;
mod ghurl;
mod memory;
mod model;
mod plan;
mod ports;
pub(crate) mod pyos; // #12299: the dashboard views share these os.path helpers
pub mod registry;
mod state;
mod steps;
mod system;

use std::io;

pub use execute::execute;
pub use ghurl::remote_ok;
pub use model::{Facts, Plan, Refusal, Step, fingerprint};
pub use plan::build_plan;
pub use ports::{Index, Ports, Ran, Row, run};
pub use state::{hidden_aliases, load_state};
pub use system::SystemPorts;

/// `VERBS`.
pub const VERBS: [&str; 3] = ["archive", "decommission", "restore"];
/// `HIDDEN`: the states that take a project off the Projects view.
pub const HIDDEN: [&str; 2] = ["archived", "decommissioned"];
/// `NOT_LIVE`: tm session states that are not a live session.
pub const NOT_LIVE: [&str; 5] = ["stopped", "dead", "deleted", "decommissioned", "exited"];

/// An exception the script would have raised: its class name and `str(e)`.
///
/// A live step catches it and reports `FAIL <kind>: <msg>`; anywhere else
/// it ends the run (the CLI exits 1, the dashboard answers 500).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {msg}")]
pub struct LifecycleError {
    /// The Python exception class (`FileNotFoundError`, `KeyError`, ...).
    pub kind: String,
    /// `str(e)`.
    pub msg: String,
}

impl LifecycleError {
    /// An error of class `kind` with text `msg`.
    pub fn new(kind: &str, msg: impl Into<String>) -> Self {
        Self {
            kind: kind.to_owned(),
            msg: msg.into(),
        }
    }

    /// The `OSError` subclass and text Python raises for `e` on `path`.
    pub(crate) fn os(e: &io::Error, path: &str) -> Self {
        let full = crate::writers::os_error(e, path);
        match full.split_once(": ") {
            Some((kind, msg)) => Self::new(kind, msg),
            None => Self::new("OSError", full),
        }
    }
}

/// The run context: the ports, the four locations and the step callback.
pub struct Ctx {
    /// Every call that leaves the process.
    pub ports: Box<dyn Ports>,
    /// `<archive_root>/<owner>/<project>` is an archived checkout.
    pub archive_root: String,
    /// `<memory_root>/<owner>/<project>/<palace>` is an archived palace copy.
    pub memory_root: String,
    /// `local/project-lifecycle.json`.
    pub state: String,
    /// `local/project-lifecycle.jsonl`.
    pub ledger: String,
    /// Called with each step as a live run changes its status.
    pub on_step: Box<dyn FnMut(&Step) + Send>,
}

impl Ctx {
    /// A context whose `on_step` does nothing.
    pub fn new(
        ports: Box<dyn Ports>,
        archive_root: &str,
        memory_root: &str,
        state: &str,
        ledger: &str,
    ) -> Self {
        Self {
            ports,
            archive_root: archive_root.to_owned(),
            memory_root: memory_root.to_owned(),
            state: state.to_owned(),
            ledger: ledger.to_owned(),
            on_step: Box::new(|_| {}),
        }
    }
}
