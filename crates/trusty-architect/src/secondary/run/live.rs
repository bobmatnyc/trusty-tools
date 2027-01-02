//! Whether a record allows anything now (#13886).
//!
//! Why: both hooks ask the same questions of the record, and must agree.
//! What: [`Record::live`] and [`Record::real_run_dir`].
//! Test: `an_expired_record_denies`, `another_session_is_denied`,
//! `a_run_folder_replaced_by_a_symlink_is_denied` (tests/secondary_run_tool.rs).

use std::path::PathBuf;

use super::hook::Why;
use super::record::{Record, RunError, State, is_private_dir, os};
use crate::secondary::time::{Stamp, parse_ts};

impl Record {
    /// Whether a call of `session` is this record's, now. State `checking` is
    /// let through here; the caller refuses it after every other rule.
    pub(super) fn live(&self, session: &str, now: Stamp) -> Result<(), Why> {
        if !matches!(self.state, State::Running | State::Checking) {
            return Err(("SU-20", "state"));
        }
        if self.session_id != session {
            return Err(("SU-20", "session"));
        }
        let end = parse_ts(&self.expires).map_err(|_| ("SU-20", "record"))?;
        if now.instant() >= end.instant() {
            return Err(("SU-20", "expired"));
        }
        Ok(())
    }

    /// The run folder, when it is a private folder and no part of its path is a
    /// symlink.
    pub(super) fn real_run_dir(&self) -> Result<PathBuf, RunError> {
        let dir = PathBuf::from(&self.run_dir);
        let real = dir.canonicalize().map_err(|e| os(&dir, &e))?;
        // Text, not `Path`: `Path` reads `a//b` and `a/./b` as `a/b`.
        if real.as_os_str() != dir.as_os_str() || !is_private_dir(&dir) {
            return Err(RunError::Field("run_dir"));
        }
        Ok(real)
    }
}
