//! What the store knows about restarting a lost Architect (#14511).
//!
//! Why: the daemon's auto-resume
//! switch can bring the Architect back after its tmux server is lost. The launch
//! itself is `tm fleet relaunch`
//! (`daemon::auto_resume_loop::architect_restart`); ordinary resume
//! still refuses a protected kind. This half decides which record is lost, tells
//! a person's stop from a loss, and remembers the one attempt per lost server
//! across a daemon restart.
//! What: [`SessionManager::note_architect_stops`],
//! [`SessionManager::lost_architect`], the attempt file
//! ([`SessionManager::restart_attempt`], begun by
//! [`SessionManager::begin_restart_attempts`]),
//! [`SessionManager::note_restart_failure`] and
//! [`SessionManager::note_partial_restart`].
//! Test: `tests/tm_fleet_architect_restart_14511.rs`.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::manager::SessionManager;
use super::record::{ManagedSessionState, SessionRecord, StopCause};
use super::session_kind::SessionKind;
use super::tmux_route::{default_server_identity, server_death};

/// The attempt file's name in the manager's data directory.
const ATTEMPT_FILE: &str = "architect-restart.json";

/// The one automatic restart of the Architect on record (#14511).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RestartAttempt {
    /// The `<pid>:<start>` identity of the lost tmux server; empty when the
    /// first run found no stopped Architect.
    pub(crate) server: String,
    /// Whether the attempt's outcome was recorded.
    pub(crate) settled: bool,
}

/// A stopped Architect record whose tmux server is proven dead (#14511).
#[derive(Debug, Clone)]
pub(crate) struct LostArchitect {
    pub(crate) record: SessionRecord,
    /// The identity of the dead server.
    pub(crate) server: String,
}

/// The server of a stopped Architect that nobody is known to have stopped.
///
/// What: `None` for every other record, for a deliberate stop, and for a
/// record with no server identity, whose loss cannot be proven.
fn stopped_on(record: &SessionRecord) -> Option<&str> {
    let open = record.kind == SessionKind::Architect
        && record.state == ManagedSessionState::Stopped
        && matches!(record.stop_cause, None | Some(StopCause::Unexpected));
    record.tmux_server.as_deref().filter(|_| open)
}

impl SessionManager {
    /// Record a stop of the Architect as a person's while its server lives.
    ///
    /// Why: an exited `claude`, and a session killed while the daemon was
    /// down, are stored as `Unexpected`. A later loss of that server would
    /// then read as the reason the Architect is down.
    /// What: a [`stopped_on`] record whose own server is the live default
    /// server becomes [`StopCause::Deliberate`]. The live identity is read
    /// from a session that server still holds, so a server on its way out
    /// does not count. Runs whether the switch is on or off.
    /// Test: `a_killed_architect_session_stays_down_after_a_server_loss_14511`,
    /// `an_exited_architect_stays_down_after_a_server_loss_14511`.
    pub(crate) async fn note_architect_stops(&self) {
        for record in self.list().await {
            let Some(own) = stopped_on(&record).filter(|s| server_death(Some(s)).is_err()) else {
                continue;
            };
            let tmux = Arc::clone(&self.tmux);
            let live = tokio::task::spawn_blocking(move || {
                let names = tmux.list_sessions().ok()?.into_iter().collect();
                default_server_identity(tmux.as_ref(), &names)
            })
            .await;
            if !matches!(live, Ok(Some(live)) if live == own) {
                continue;
            }
            let stop = |r: &mut SessionRecord| r.stop_cause = Some(StopCause::Deliberate);
            if self.update_stopped(&record, own, stop).await {
                info!(name = %record.tmux_name, "the Architect was stopped while its tmux server lives; no automatic restart (#14511)");
            }
        }
    }

    /// The Architect record to restart, when its server is proven dead.
    ///
    /// Test: `a_killed_tmux_server_brings_the_architect_and_poller_back_14511`.
    pub(crate) async fn lost_architect(&self) -> Option<LostArchitect> {
        self.list().await.into_iter().find_map(|record| {
            let server = stopped_on(&record).filter(|s| server_death(Some(s)).is_ok())?;
            let server = server.to_owned();
            Some(LostArchitect { record, server })
        })
    }

    fn attempt_path(&self) -> PathBuf {
        self.data_dir().join(ATTEMPT_FILE)
    }

    /// The attempt on record; an unreadable file is `Err`, never "none".
    ///
    /// Test: `a_failed_architect_restart_is_not_repeated_after_a_daemon_restart_14511`,
    /// `an_unreadable_attempt_file_is_an_error_14511`.
    pub(crate) fn restart_attempt(&self) -> Result<Option<RestartAttempt>, String> {
        let path = self.attempt_path();
        let raw = match std::fs::read(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Create the attempt file on this version's first run, with an Architect
    /// that is already stopped as settled.
    ///
    /// Why: an older version recorded a person's exit of `claude` as
    /// `Unexpected`, so its stop of any age reads as a loss here.
    /// What: nothing when the file exists or does not read. Otherwise the
    /// server of the [`stopped_on`] record, or no server, goes on record as
    /// settled; a later loss has another server. Runs whether the switch is
    /// on or off, so turning it on later revives nothing.
    /// Test: `a_stop_from_before_the_first_run_is_not_undone_14511`,
    /// `an_architect_running_at_the_first_run_is_restarted_after_a_loss_14511`,
    /// `the_first_run_settles_no_later_loss_14511`.
    pub(crate) async fn begin_restart_attempts(&self) -> Result<(), String> {
        if !matches!(self.restart_attempt(), Ok(None)) {
            return Ok(());
        }
        let records = self.list().await;
        let server = records.iter().find_map(stopped_on).unwrap_or_default();
        self.record_restart_attempt(server, true)
    }

    /// Put the attempt for lost server `server` on record.
    ///
    /// Test: `an_unreadable_attempt_file_is_an_error_14511`.
    pub(crate) fn record_restart_attempt(&self, server: &str, settled: bool) -> Result<(), String> {
        let path = self.attempt_path();
        let attempt = RestartAttempt {
            server: server.to_owned(),
            settled,
        };
        let bytes = serde_json::to_vec(&attempt).map_err(|e| e.to_string())?;
        trusty_common::atomic_file::write_atomic(&path, &bytes)
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Whether `record` is the Architect a restart attempt is still open for.
    ///
    /// Why: any `tm session ls` during the launch would rebind the record to
    /// the launch's own tmux server. When that launch then fails and kills its
    /// session, the failure finds no stopped record to be shown on, and the
    /// launch's server reads as the next lost one, so the restart repeats.
    /// What: true for the Architect's record on the server of an attempt that
    /// is not settled. An unreadable attempt file is no open attempt.
    /// Test: `the_automatic_rebind_waits_for_an_open_architect_restart_14511`,
    /// `a_failed_architect_restart_is_not_repeated_after_a_daemon_restart_14511`.
    pub(crate) fn architect_restart_open(&self, record: &SessionRecord) -> bool {
        record.kind == SessionKind::Architect
            && matches!(
                self.restart_attempt(),
                Ok(Some(a)) if !a.settled && record.tmux_server.as_deref() == Some(a.server.as_str())
            )
    }

    /// Show on the record that its automatic restart failed, and why.
    ///
    /// What: `Errored` with the note in `task`, as `mark_errored` writes it,
    /// which `tm session ls` lists and `tm fleet relaunch` still accepts.
    /// Nothing is written when the record moved on, so an Architect a person
    /// started meanwhile keeps its own state; the answer is then `false`.
    /// Test: `a_failed_architect_restart_keeps_the_conversation_14511`.
    pub(crate) async fn note_restart_failure(&self, lost: &LostArchitect, why: &str) -> bool {
        self.update_stopped(&lost.record, &lost.server, |r| {
            r.state = ManagedSessionState::Errored;
            r.task = format!("{} [error: {why}]", r.task);
        })
        .await
    }

    /// Show on the running Architect's record what failed in its restart.
    ///
    /// What: the note in `task`, and the state stays `Active`. The next
    /// registration, `tm fleet init`'s, writes a new `task` without it.
    /// `false` when the record is not `Active`.
    /// Test: `a_poller_that_stays_down_is_shown_beside_a_running_architect_14511`,
    /// `a_failed_restart_is_shown_on_an_active_architect_14511`.
    pub(crate) async fn note_partial_restart(&self, lost: &LostArchitect, why: &str) -> bool {
        let runs = |r: &SessionRecord| {
            r.kind == SessionKind::Architect && r.state == ManagedSessionState::Active
        };
        let note = |r: &mut SessionRecord| r.task = format!("{} [error: {why}]", r.task);
        self.update_if(&lost.record, runs, note).await
    }

    /// Apply `change` to `record` if it is still stopped on `server`.
    async fn update_stopped(
        &self,
        record: &SessionRecord,
        server: &str,
        change: impl FnOnce(&mut SessionRecord),
    ) -> bool {
        let still = |r: &SessionRecord| stopped_on(r) == Some(server);
        self.update_if(record, still, change).await
    }

    /// Apply `change` to the stored `record` if `still` holds for it.
    async fn update_if(
        &self,
        record: &SessionRecord,
        still: impl Fn(&SessionRecord) -> bool,
        change: impl FnOnce(&mut SessionRecord),
    ) -> bool {
        let mut store = self.store.write().await;
        let written = match store.get(&record.id).await {
            Ok(mut current) if still(&current) => {
                change(&mut current);
                store.upsert(current).await
            }
            Ok(_) => return false,
            Err(e) => Err(e),
        };
        drop(store);
        if let Err(e) = written {
            warn!(name = %record.tmux_name, "the Architect's record was not updated: {e} (#14511)");
            return false;
        }
        self.bump_residency_generation();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_manager::FakeNoopTmuxDriver;

    /// Fail-Open Check (#14511): an attempt file that does not read is an
    /// error, so the caller starts nothing; a written one reads back.
    #[tokio::test]
    async fn an_unreadable_attempt_file_is_an_error_14511() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
            .await
            .expect("manager");
        assert_eq!(mgr.restart_attempt(), Ok(None));
        mgr.record_restart_attempt("7:9", false).expect("write");
        let read = mgr.restart_attempt().expect("read").expect("an attempt");
        assert_eq!((read.server.as_str(), read.settled), ("7:9", false));
        std::fs::write(mgr.attempt_path(), "not json").expect("corrupt");
        assert!(mgr.restart_attempt().is_err());
    }

    /// #14511: the first run with no stopped Architect records no server, and
    /// a later run leaves an attempt, or an unreadable file, as it is.
    #[tokio::test]
    async fn the_first_run_settles_no_later_loss_14511() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mgr = SessionManager::new(dir.path(), Arc::new(FakeNoopTmuxDriver))
            .await
            .expect("manager");
        mgr.begin_restart_attempts().await.expect("first run");
        let read = mgr.restart_attempt().expect("read").expect("an attempt");
        assert_eq!((read.server.as_str(), read.settled), ("", true));
        mgr.record_restart_attempt("7:9", false).expect("write");
        mgr.begin_restart_attempts().await.expect("a later run");
        let read = mgr.restart_attempt().expect("read").expect("an attempt");
        assert_eq!((read.server.as_str(), read.settled), ("7:9", false));
        std::fs::write(mgr.attempt_path(), "not json").expect("corrupt");
        mgr.begin_restart_attempts().await.expect("unreadable");
        assert!(mgr.restart_attempt().is_err());
    }
}
