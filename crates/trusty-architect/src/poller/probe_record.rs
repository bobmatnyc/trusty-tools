//! #12301: the `/usage` probe's record on disk before the probe starts.
//!
//! Why: the scheduler starts each `poll --once` as a new process. A cycle that
//! fails, or is killed, after the probe typed into a pane saves no state, so
//! the next process would type again every minute.
//! What: [`RecordedProbe`] wraps the live launcher for one cycle. Its
//! [`ProbeLauncher::record`] saves `poll-state.json` as the cycle found it with
//! only `usage` replaced, so the failed cycle's alerts are still raised again.
//! Only a live single run uses it, so it always saves under `poll.lock`.
//! Test: `tests/usage_probe_record_12301.rs`.

use std::io;
use std::path::PathBuf;

use serde_json::{Map, Value};

use super::state::{PollState, save_state};
use super::steps::usage::ProbeLauncher;

/// A launcher whose record is saved to the state file.
pub(super) struct RecordedProbe<'a> {
    /// Starts the probe.
    pub(super) inner: &'a dyn ProbeLauncher,
    /// The state the cycle started from.
    pub(super) base: &'a PollState,
    /// The state file; `None` while it must not be saved over.
    pub(super) file: Option<PathBuf>,
}

impl ProbeLauncher for RecordedProbe<'_> {
    fn launch(&self, session: &str, pane: &str, account: &str) -> io::Result<()> {
        self.inner.launch(session, pane, account)
    }

    fn record(&self, usage: &Map<String, Value>) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Err(io::Error::other(
                "the state file could not be read, so it is not saved over",
            ));
        };
        let mut state = self.base.clone();
        state
            .other
            .insert("usage".to_owned(), Value::Object(usage.clone()));
        save_state(file, &state).map_err(io::Error::other)
    }
}
