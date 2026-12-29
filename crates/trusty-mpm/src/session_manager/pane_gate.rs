//! Whether a pane operation may act on a record's pane (#9101).
//!
//! Why: send, inject, answer, observe, capture and resume address a record's
//! tmux pane by its `%N` id. A restarted tmux server hands the same ids out
//! again, so a stale record's `%N` can name a pane in an unrelated live
//! session, and those operations then typed into it or read it. #9004 proved
//! ownership for the teardown paths only.
//! What: [`SessionManager::owned_pane`], the one gate every pane operation
//! runs before it touches tmux. It reuses the #9004 `same_server` verdict.
//! Test: `pane_ops_identity_tests.rs`; the pane-gone refusal in
//! `pane_scoped_tests.rs`.

use tracing::{error, info, warn};

use super::manager::{ManagedError, SessionManager};
use super::pane_rebind::RebindOutcome;
use super::record::{ManagedSessionId, SessionRecord};
use super::runtime_identity::{RuntimeOwnership, same_server};

impl SessionManager {
    /// The record's own pane id, proven to be on the live tmux server, or the
    /// refusal to return before any pane operation (#9101).
    ///
    /// Why: see the module doc. A pane id alone is not proof of ownership.
    /// What: `PaneGone` when the session's pane list lacks `record.pane_id`.
    /// `InvalidState` when the record has no pane id, the pane list cannot be
    /// read, or `same_server` is not `Owned`: no server identity, an
    /// unreadable identity, another server, or another session. `Ok` carries
    /// the pane id only when the verdict is `Owned`.
    /// Test: `a_stale_record_after_a_server_restart_never_sends_keys`,
    /// `an_unreadable_pane_identity_refuses_every_pane_operation`,
    /// `a_record_without_a_pane_id_refuses_every_pane_operation`.
    pub(crate) fn owned_pane(
        &self,
        id: &ManagedSessionId,
        record: &SessionRecord,
    ) -> Result<String, ManagedError> {
        let name = record.tmux_name.as_str();
        let Some(pane_id) = record.pane_id.as_deref() else {
            return Err(refusal(
                id,
                record,
                format!(
                    "this record carries no pane id to prove tmux session '{name}' is its own; {}",
                    recovery(id, name)
                ),
            ));
        };
        // See #10101: the record's own server, or a refusal.
        let tmux = super::tmux_route::route(self.tmux.as_ref(), record)
            .map_err(|e| refusal(id, record, e.to_string()))?;
        match tmux.pane_exists_checked(name, pane_id) {
            Some(true) => {}
            Some(false) => {
                warn!(
                    id = %id, name = %name, pane_id = %pane_id,
                    "recorded pane is gone but the tmux session is still alive (sibling window) \
                     — refusing to operate on an unrelated active pane"
                );
                return Err(ManagedError::PaneGone(id.to_string(), pane_id.to_owned()));
            }
            None => {
                return Err(refusal(
                    id,
                    record,
                    format!(
                        "the panes of tmux session '{name}' could not be listed to find {pane_id}"
                    ),
                ));
            }
        }
        match same_server(record.tmux_server.as_deref(), name, pane_id, &*tmux) {
            RuntimeOwnership::Owned { pane_id, .. } => Ok(pane_id),
            RuntimeOwnership::Foreign(why) => Err(refusal(
                id,
                record,
                format!("{why}; the record is stale, so delete it"),
            )),
            RuntimeOwnership::Unverifiable(why) => Err(refusal(
                id,
                record,
                format!("{why}; {}", recovery(id, name)),
            )),
            // `same_server` never answers `Absent`; refuse rather than act.
            RuntimeOwnership::Absent => Err(refusal(
                id,
                record,
                format!("no tmux session '{name}' holds pane {pane_id}"),
            )),
        }
    }

    /// [`Self::owned_pane`] for a send: a gone recorded pane is first
    /// re-resolved to the live pane of the record's own tmux session (#10442).
    ///
    /// Why: a relaunch or respawn in the same tmux session moves the agent to
    /// a new `%N`. The record kept the dead id, so `session_send` refused a
    /// live session (tm-architect: recorded `%17`, live `%44`).
    /// What: on `PaneGone` only, runs [`Self::reresolve_live_pane`]. On
    /// `Rebound` it re-reads the record, whose binding that call wrote under
    /// the store lock, and gates it again. Any other outcome or error keeps
    /// today's `PaneGone` refusal and logs the reason at ERROR, so
    /// `list_recent_errors` returns it. Every other refusal passes through.
    /// Answers the record the pane was proven on, for the caller's write.
    /// Test: `a_send_to_a_stale_pane_reresolves_the_live_pane_and_delivers`,
    /// `a_send_to_a_dead_session_still_refuses_and_logs_an_error`,
    /// `a_send_to_a_session_with_a_sibling_pane_still_refuses`,
    /// `a_send_whose_session_pane_is_another_projects_still_refuses`.
    pub(crate) async fn live_owned_pane(
        &self,
        id: &ManagedSessionId,
        record: SessionRecord,
    ) -> Result<(SessionRecord, String), ManagedError> {
        let (sid, stale) = match self.owned_pane(id, &record) {
            Ok(pane) => return Ok((record, pane)),
            Err(ManagedError::PaneGone(sid, stale)) => (sid, stale),
            Err(e) => return Err(e),
        };
        let why = match self.reresolve_live_pane(id).await {
            Ok(RebindOutcome::Rebound { .. }) => {
                let fresh = self.get(id).await?;
                let pane = self.owned_pane(id, &fresh)?;
                info!(id = %id, from_pane = %stale, to_pane = %pane, "send re-resolved the live pane (#10442)");
                return Ok((fresh, pane));
            }
            Ok(RebindOutcome::Current { .. }) => "the record already names that pane".to_owned(),
            Ok(
                RebindOutcome::NoMatch(why)
                | RebindOutcome::Ambiguous(why)
                | RebindOutcome::Skipped(why),
            ) => why,
            Err(e) => e.to_string(),
        };
        error!(
            id = %id, name = %record.tmux_name, pane_id = %stale,
            "send refused: recorded pane {stale} is gone and no live pane of tmux session '{}' \
             could be re-resolved: {why} (#10442)",
            record.tmux_name
        );
        Err(ManagedError::PaneGone(sid, stale))
    }

    /// The process in the foreground of `record`'s pane `pane_id`, read on
    /// the record's own tmux server (#9566, #10101).
    /// Test: `a_stopped_record_whose_pane_runs_a_live_agent_is_never_reactivated_in_place`.
    pub(crate) fn pane_foreground_command(
        &self,
        record: &SessionRecord,
        pane_id: &str,
    ) -> Result<String, ManagedError> {
        super::tmux_route::route(self.tmux.as_ref(), record)?.pane_foreground_command(pane_id)
    }
}

/// The recovery an operator runs for a record whose session the gate cannot
/// prove (#9101): end the session, then let resume recreate it, which
/// captures the new pane with its server.
fn recovery(id: &ManagedSessionId, name: &str) -> String {
    format!(
        "if that session is this record's, end it with `tmux kill-session -t {}`, \
         then run `tm session resume {id}` to recreate it",
        trusty_common::tmux::shell_exact_session_target(name)
    )
}

/// The typed refusal for an unproven pane, logged at `warn` (#9101).
fn refusal(id: &ManagedSessionId, record: &SessionRecord, why: String) -> ManagedError {
    warn!(id = %id, name = %record.tmux_name, "{why}; no pane operation ran (#9101)");
    ManagedError::InvalidState(
        id.to_string(),
        format!("refusing to act on the recorded pane: {why}"),
    )
}

#[cfg(test)]
#[path = "send_reresolve_tests.rs"]
mod send_reresolve_tests;
