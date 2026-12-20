//! Settling one record whose tmux session is proven gone, on demand (#13708).
//!
//! Why: after a tmux session is killed from outside, its record reads `Active`
//! until the next reap tick (up to 60 s). In that window its name refused every
//! launch, and a stop of the Architect's record answered 409.
//! What: [`SessionManager::settle_tmux_gone`] judges one record by the reaper's
//! own rules ([`LiveSessions`](super::tmux_route::LiveSessions)) plus one
//! listing of the record's own server, and writes the state and cause the
//! reaper writes. Any doubt is an `Err` that changes nothing.
//! Test: `tmux_gone_tests.rs`.

use std::sync::Arc;
use std::time::Duration;

use tracing::info;

use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord, StopCause};
use super::runtime_exit_guard::{active_for_runtime_exit, unchanged};
use super::tmux_route;
use crate::core::process::is_process_alive;

/// How long the tmux probes of one settle may take before the answer is
/// unknown.
const SETTLE_BUDGET: Duration = Duration::from_secs(10);

impl SessionManager {
    /// Mark `id` `Stopped` now when its tmux session is proven gone (#13708).
    ///
    /// Why: see the module doc. A wrong "gone" would free the name of a live
    /// session, so every doubt refuses.
    /// What: only an `Active` or `Stopped` record with no resume in flight is
    /// judged; `Provisioning` (still starting) and every other state refuse.
    /// Gone needs all of: the record's own server lists other sessions and not
    /// this one, or lists none and its recorded process is dead
    /// ([`server_process_is_dead`]); the reaper's live set does not hold it;
    /// and its pane does not run under another name. The probes never start a
    /// server, because a started server hides a live one whose socket file is
    /// missing. No tmux session is signalled or killed. An `Active` record is
    /// written under the store guard only if nothing changed it since it was
    /// read; a `Stopped` one is returned as it is.
    ///
    /// # Errors
    ///
    /// [`ManagedError::InvalidState`] when the session is not proven gone or
    /// the record changed, [`ManagedError::ResumeInFlight`] during a resume,
    /// [`ManagedError::TmuxUnavailable`] when tmux did not answer. The record
    /// is unchanged on every error.
    ///
    /// Test: `a_launch_claims_the_name_of_a_session_killed_outside_tm_13708`,
    /// `a_failed_tmux_probe_never_frees_the_name_13708`,
    /// `an_empty_listing_settles_only_with_a_dead_server_process_13708`,
    /// `a_starting_session_is_never_settled_as_dead_13708`,
    /// `a_session_renamed_in_tmux_is_never_settled_as_dead_13708`,
    /// `a_record_changed_during_the_probe_is_not_written_13708`.
    pub(crate) async fn settle_tmux_gone(
        &self,
        id: &ManagedSessionId,
    ) -> Result<SessionRecord, ManagedError> {
        let observed = self.get(id).await?;
        if !matches!(
            observed.state,
            ManagedSessionState::Active | ManagedSessionState::Stopped
        ) {
            return Err(not_gone(id, format!("the record is '{}'", observed.state)));
        }
        // #8233: a resume writes `Active` around rebuilding its pane. Read
        // before the probe and again before the write.
        if self.is_resume_in_flight(id) {
            return Err(ManagedError::ResumeInFlight(id.to_string()));
        }
        let Some(cause) = self.tmux_gone_cause(&observed).await? else {
            return Err(not_gone(id, "its tmux session is running"));
        };
        // #9238: a renamed session runs on under another name.
        let (drifts, unread) = self.name_drifts_skipping().await?;
        if drifts.iter().any(|d| d.id == *id) {
            return Err(not_gone(id, "its pane runs under another tmux name"));
        }
        if observed
            .tmux_socket
            .as_ref()
            .is_some_and(|s| unread.contains(s))
        {
            return Err(not_gone(id, "its tmux server could not be read"));
        }
        if observed.state == ManagedSessionState::Stopped {
            return Ok(observed);
        }

        let mut store = self.store.write().await;
        let mut record = active_for_runtime_exit(&mut store, id).await?;
        if self.is_resume_in_flight(id) {
            return Err(ManagedError::ResumeInFlight(id.to_string()));
        }
        if !unchanged(&observed, &record) {
            return Err(not_gone(id, "the record changed during the probe"));
        }
        record.state = ManagedSessionState::Stopped;
        record.stop_cause = Some(cause);
        store.upsert(record.clone()).await?;
        drop(store);
        self.bump_residency_generation();
        // The reaper's two arms: `stop_with_cause` retires the channel taint on
        // a deliberate stop, the protected record-only mark does not.
        if cause == StopCause::Deliberate && !record.kind.is_protected() {
            self.retire_channel_taint(id);
        }
        info!(id = %id, name = %record.tmux_name, cause = ?cause, "managed session marked Stopped on demand (tmux gone, #13708)");
        Ok(record)
    }

    /// The cause to record when `record`'s tmux session is gone; `None` when
    /// a session of its name runs. Every tmux failure, and no answer within
    /// [`SETTLE_BUDGET`], is `Err`.
    async fn tmux_gone_cause(
        &self,
        record: &SessionRecord,
    ) -> Result<Option<StopCause>, ManagedError> {
        let (tmux, record) = (Arc::clone(&self.tmux), record.clone());
        let probe =
            tokio::task::spawn_blocking(move || -> Result<Option<StopCause>, ManagedError> {
                // #10101: the record's own server, never the default for it.
                let own = tmux_route::route(tmux.as_ref(), &record)?.list_sessions()?;
                if own.contains(&record.tmux_name) {
                    return Ok(None);
                }
                // #13708: a live server that refuses a connection (a full
                // listen queue on macOS) also reads as an empty list.
                if own.is_empty() && !server_process_is_dead(record.tmux_server.as_deref()) {
                    return Err(ManagedError::TmuxUnavailable(
                        "tmux listed no session, and the record's tmux server process is \
                         not proven dead"
                            .into(),
                    ));
                }
                let default = tmux.list_sessions()?.into_iter().collect();
                let live = tmux_route::observe_for_reap(tmux.as_ref(), default);
                Ok(tmux_route::gone_cause(&live, &record))
            });
        match tokio::time::timeout(SETTLE_BUDGET, probe).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(e)) => Err(ManagedError::TmuxUnavailable(format!(
                "the tmux probe failed: {e}"
            ))),
            Err(_) => Err(ManagedError::TmuxUnavailable(format!(
                "tmux did not answer within {}s",
                SETTLE_BUDGET.as_secs()
            ))),
        }
    }
}

/// Whether the server process a record's `<pid>:<start>` identity names is
/// proven dead (#13708). No identity, an unreadable one, and a live process
/// (the server, or a later process with its pid) are not proof.
/// Test: `an_empty_listing_settles_only_with_a_dead_server_process_13708`,
/// `only_a_well_formed_identity_of_a_dead_process_is_proof_13708`.
fn server_process_is_dead(identity: Option<&str>) -> bool {
    identity
        .and_then(|id| id.split_once(':'))
        // `is_process_alive` reads a pid outside positive `pid_t` as dead.
        .and_then(|(pid, _)| pid.parse::<i32>().ok().filter(|pid| *pid > 0))
        .is_some_and(|pid| !is_process_alive(pid.unsigned_abs()))
}

/// The refusal for a session not proven gone.
fn not_gone(id: &ManagedSessionId, why: impl std::fmt::Display) -> ManagedError {
    ManagedError::InvalidState(
        id.to_string(),
        format!("session {id} is not proven gone: {why}; nothing was changed"),
    )
}

#[cfg(test)]
mod tests {
    use super::server_process_is_dead;

    /// Every doubt about the identity reads as "not proven dead".
    #[test]
    fn only_a_well_formed_identity_of_a_dead_process_is_proof_13708() {
        let dead = crate::session_manager::tmux_gone_tests::dead_server();
        assert!(server_process_is_dead(Some(&dead)));
        let live = format!("{}:1", std::process::id());
        for unproven in [
            None,
            Some(live.as_str()),
            Some(""),
            Some("x:1"),
            Some("0:1"),
        ] {
            assert!(!server_process_is_dead(unproven), "{unproven:?}");
        }
        // Outside `pid_t`, where `is_process_alive` answers "dead".
        assert!(!server_process_is_dead(Some("4294967295:1")));
    }
}
