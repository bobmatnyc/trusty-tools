//! `dashboard_harness.py`: the Live view's snapshot (`GET /api/harness`),
//! the Docs tab's change diff and the session status rules (#12302 W5b).
//!
//! Why: the dashboard server port serves the Live page from Rust; the
//! harness build is the read-only merge behind it.
//! What: [`HarnessState`] holds what Python kept in module globals
//! (`_doc_state`, `_agent_cache`, `_title_cache`, `_loc_cache`); the server
//! owns one and passes it to [`build::build_timed`] and [`HarnessState::doc_diff`].
//! `HarnessCache` and `with_age` live with the server (`serve::harness_cache`).
//! `dashboard_archctx.architect_ctx` stays behind the view seam (W4b).
//! Test: src/dashboard/harness/tests.rs (goldens from the frozen Python,
//! `tests/fixtures/serve/harness.json`), and the `api-harness*` cases of
//! `tests/dashboard_serve_parity.rs`.

pub(crate) mod agents;
pub(crate) mod build;
mod difflib;
pub(crate) mod docs;
pub(crate) mod files;
mod meta;
pub(crate) mod status;
#[cfg(test)]
mod tests;
pub(crate) mod text;
pub(crate) mod timing; // #12718: one stage-timing line per rebuild

use std::sync::Mutex;

pub use status::{tmux_live, tmux_sessions};

/// `WINDOW_S`: the message window.
pub(crate) const WINDOW_S: f64 = 30.0 * 60.0;
/// `ACTIVITY_S`: a message or write this recent means active.
pub(crate) const ACTIVITY_S: f64 = 10.0 * 60.0;
/// `AGENT_OK_S`.
pub(crate) const AGENT_OK_S: f64 = 90.0;
/// `AGENT_SLOW_S`.
pub(crate) const AGENT_SLOW_S: f64 = 300.0;
/// `AGENT_MAX_S`.
pub(crate) const AGENT_MAX_S: f64 = 15.0 * 60.0;
/// `READ_CAP`: bytes read from one transcript in one call.
pub(crate) const READ_CAP: u64 = 2 * 1024 * 1024;
/// `SESSION_DIRS`: newest session dirs scanned per transcript project.
pub(crate) const SESSION_DIRS: usize = 4;
/// `DOC_WINDOW_S`: a change older than this leaves the Docs tab, and a
/// session dir idle this long is not scanned.
pub(crate) const DOC_WINDOW_S: f64 = 24.0 * 3600.0;

/// The harness's incremental read state, owned by the server.
#[derive(Default)]
pub struct HarnessState {
    pub(crate) docs: Mutex<docs::DocState>,
    pub(crate) agents: Mutex<agents::AgentCache>,
}

impl HarnessState {
    /// `doc_diff(id)` as JSON text; `None` for an unknown id.
    pub fn doc_diff(&self, id: &str) -> Option<String> {
        let d = self.docs.lock().unwrap_or_else(|p| p.into_inner());
        d.diff(id).map(|v| crate::pyval::dumps(&v, None, true))
    }
}
