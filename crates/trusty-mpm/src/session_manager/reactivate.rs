//! In-place session reactivation, with NO tmux mutation (#2023 component C).
//!
//! Why: `manager.rs` was at the 500-SLOC production cap; adding this method
//! there would breach it. Following the same pattern as `hook_sync.rs` /
//! `adopt.rs` (sibling `impl SessionManager` blocks), this file isolates the
//! one write-path the bare-`tm` in-pane relaunch needs.
//! What: one inherent method, `SessionManager::mark_reactivated` — flips a
//! `Stopped` OR `Decommissioned` (#2777) record back to `Active` with no
//! `create_session`/`kill_session` call, unlike [`SessionManager::resume`]
//! (which always recreates the tmux session).
//! Test: `mark_reactivated_flips_stopped_to_active`,
//! `mark_reactivated_flips_decommissioned_to_active`,
//! `mark_reactivated_rejects_non_stopped` in `super::reactivate_tests`.

use chrono::Utc;
use tracing::info;

use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, ManagedSessionState, SessionRecord};

impl SessionManager {
    /// Reactivate a Stopped session IN PLACE, with NO tmux mutation (#2023 C).
    ///
    /// Why: [`Self::resume`] is the daemon-driven restart path — it always kills
    /// any surviving tmux session and creates a fresh one, because it assumes
    /// the caller has no live pane of its own to reuse. The bare-`tm` in-pane
    /// relaunch (#2023 component C) is the opposite case: the operator is
    /// running `tm` FROM INSIDE the very pane [`Self::mark_runtime_exited_stopped`]
    /// (#2023 A) left alive when the runtime exited, and is about to `exec`
    /// `claude` directly back into that SAME pane. Routing that reactivation
    /// through `resume` would kill the pane out from under the process that
    /// is about to relaunch into it. This method gives the in-pane path its own
    /// non-destructive transition: flip the record back to `Active` and nothing
    /// else — no `create_session`, no `kill_session`, no pane snapshot.
    /// What: requires the record be `Stopped` OR `Decommissioned` (any other
    /// state is an [`ManagedError::InvalidState`] — in particular, an `Active`
    /// record must not be silently re-marked Active by a stray call); sets
    /// `state = Active` and refreshes `last_activity_at`, then persists.
    ///
    /// `Decommissioned` is accepted (issue #2777) for the bare-`tm`-inside-a-
    /// decommissioned-session case: after a session is decommissioned, its tmux
    /// pane can linger as a bare shell printing "run `tm` to relaunch this
    /// session". When the operator does exactly that from INSIDE that pane, a
    /// switch-client reconnect to the session they are already in is a no-op
    /// dead-end. Reviving the tombstone IN PLACE — with no tmux mutation, so the
    /// operator's current pane survives to `exec` `claude` into it — is the only
    /// non-destructive way to honor that on-screen instruction. The revive is an
    /// explicit, in-pane operator action, never automatic; if decommission had
    /// removed the workspace, the resolved directory fails the on-disk
    /// existence guard below and the state is never flipped — the caller falls
    /// back to an actionable hint (`bin/tm`'s `guided_inplace`).
    ///
    /// Defense-in-depth (#2790 code-critic CRITICAL/MEDIUM): `decommission()`
    /// unconditionally clears `workspace_path` to `None` on tombstone — even
    /// for the unowned/#1840 skip-deletion case where the directory was NEVER
    /// actually removed — so `workspace_path` alone cannot distinguish
    /// "physically gone" from "never tracked separately". The field that is
    /// NEVER cleared, and the one the in-place relaunch actually resumes into
    /// (`workspace_path.or(cwd)` in `bin/tm`'s
    /// `guided_inplace::run_inplace_relaunch`), is the original spawn `cwd`.
    /// This method independently refuses the state flip — the daemon-side
    /// authority, regardless of what any CLI-side pre-check does or omits —
    /// when that resolved directory no longer exists on disk, so a corrupted
    /// `Active` ghost record (workspace gone, state says running) can never be
    /// committed to the store.
    ///
    /// Also clears `claude_session_id` back to `None` (#4337): a reactivation
    /// always precedes the client `exec`-ing a fresh `claude` into this SAME
    /// pane, so the next `SessionStart` is guaranteed to be that pane's own
    /// new top-level process. Clearing the old id lets that correlation land
    /// via the plain "no existing id" path in
    /// `daemon::api::session_start_correlation` instead of relying on the
    /// narrower stale-transcript re-sync gate.
    /// Test: `mark_reactivated_flips_stopped_to_active`,
    /// `mark_reactivated_flips_decommissioned_to_active`,
    /// `mark_reactivated_rejects_non_stopped`,
    /// `mark_reactivated_refuses_when_workspace_removed_by_decommission`,
    /// `mark_reactivated_clears_stale_claude_session_id`;
    /// `mark_reactivated_refuses_a_record_its_front_gate_holds` and
    /// `mark_reactivated_still_revives_an_approved_front_gate_record` (#9850:
    /// a record [`SessionRecord::front_gate_hold`] holds is refused); the #7087 residency
    /// bump by `generation_increments_across_mark_reactivated` in
    /// `daemon::managed_routes::residency`'s route tests.
    pub async fn mark_reactivated(
        &self,
        id: &ManagedSessionId,
    ) -> Result<SessionRecord, ManagedError> {
        let mut record = self.get(id).await?;
        if !matches!(
            record.state,
            ManagedSessionState::Stopped | ManagedSessionState::Decommissioned
        ) {
            return Err(ManagedError::InvalidState(
                id.to_string(),
                format!(
                    "cannot reactivate a session in state '{}'; only Stopped or Decommissioned \
                     sessions can be reactivated in place",
                    record.state
                ),
            ));
        }
        // #9850: the client execs `claude` into the pane on success, so a
        // task its front gate holds or denied must never be revived here.
        record.refuse_front_gate_hold("reactivate")?;

        let resume_dir = record
            .workspace_path
            .as_deref()
            .unwrap_or(record.cwd.as_path());
        if !resume_dir.is_dir() {
            return Err(ManagedError::InvalidState(
                id.to_string(),
                format!(
                    "cannot reactivate session '{id}': workspace '{}' no longer exists on disk",
                    resume_dir.display()
                ),
            ));
        }

        // Routed through `set_lifecycle_state` rather than assigning `state`
        // directly: this is the one production `Decommissioned -> Active`
        // transition, so it is also the one place a record can leave a terminal
        // state still carrying the `terminal_at` stamp the retention sweep
        // reads. The setter clears it.
        record.set_lifecycle_state(ManagedSessionState::Active, Utc::now());
        record.last_activity_at = Some(Utc::now());
        // #6194: the operator is relaunching into this pane, so the reason it
        // last stopped no longer describes it — same clear `resume` does.
        record.stop_cause = None;
        record.conversation.ended = false; // #14511: about to run again
        // #6568: and the same forgiveness. This path feeds `record_death`
        // through `mark_runtime_exited_stopped`, so without this an operator
        // reactivating repeatedly would build the flap streak with their own
        // hands and get parked on the next ordinary exit.
        self.note_operator_resume(id).await;
        // #4337: a reactivation always precedes the client `exec`-ing a fresh
        // `claude` back into this SAME pane, guaranteeing a genuinely NEW
        // top-level `SessionStart` is imminent. Clearing the old id here
        // means that `SessionStart`'s correlation lands via the plain
        // "no existing id" branch instead of needing the (narrower) staleness
        // re-sync gate — and prevents a lingering pre-reactivation id from
        // ever being compared against a later, unrelated report.
        record.claude_session_id = None;
        let mut guard = self.store.write().await;
        guard.upsert(record.clone()).await?;
        // #12019: the token `revert_reactivation` compares, set under the guard.
        guard.begin_reactivate_attempt(&record);
        drop(guard);
        // #7087: Stopped/Decommissioned -> Active re-enters the active-project
        // set — a revived tombstone in particular is a project that was gone
        // from the set entirely one call ago.
        self.bump_residency_generation();
        info!(
            id = %id,
            name = %record.tmux_name,
            "managed session reactivated in place (#2023 C, no tmux mutation)"
        );
        Ok(record)
    }

    /// Undo a [`Self::mark_reactivated`] whose follow-up steps failed (#12012).
    ///
    /// Why: the in-place reactivate route answers an error when the bound
    /// project or its search index cannot be brought back, and the client then
    /// does not exec `claude`. A record left `Active` with no runtime would be
    /// a ghost, so the route rolls the flip back.
    /// What: sets the record's state back to `prior.state`, or to `Stopped`
    /// when `prior` was `Active` (the stale-`Active` reconcile path), and
    /// restores `prior`'s `claude_session_id`, plus its `terminal_at` and
    /// `stop_cause` when the target is `prior.state`. A record that is no
    /// longer `Active` is returned unchanged: something else already moved it.
    /// #12019: so is one `marked` is no longer the live attempt on
    /// ([`super::store::SessionStore::is_live_reactivate_attempt`]): it left
    /// `Active` since, so a later reactivate or resume owns it. A rename or a
    /// decision that restamps `last_activity_at` does not end the attempt.
    /// The answer says which happened ([`Reverted`]).
    /// Test: `a_failed_unpark_rolls_the_reactivate_back_to_stopped`,
    /// `revert_reactivation_never_undoes_a_later_reactivate_12019`,
    /// `revert_reactivation_rolls_back_after_a_pending_decision_restamp_12019`,
    /// `a_failed_project_reactivation_rolls_the_reactivate_back`,
    /// `revert_reactivation_restores_the_conversation_and_stop_cause`,
    /// `revert_reactivation_from_an_active_prior_keeps_the_conversation`,
    /// `revert_reactivation_leaves_a_record_that_left_active_alone`.
    pub(crate) async fn revert_reactivation(
        &self,
        prior: &SessionRecord,
        marked: &SessionRecord,
    ) -> Result<Reverted, ManagedError> {
        // #12012: one guard over read, check and write, so a decommission
        // landing in between is never overwritten (as #9034).
        let mut guard = self.store.write().await;
        let mut record = guard.get(&prior.id).await?;
        if record.state != ManagedSessionState::Active {
            let reason = format!("it already reads {}", record.state);
            return Ok(Reverted::Kept { record, reason });
        }
        // #12019: the per-attempt token, re-checked under the guard (as #9034).
        if !guard.is_live_reactivate_attempt(marked) {
            let reason = "it left Active since this attempt, and a later reactivate \
                          or resume owns it"
                .to_string();
            return Ok(Reverted::Kept { record, reason });
        }
        let target = match &prior.state {
            ManagedSessionState::Active => ManagedSessionState::Stopped,
            other => other.clone(),
        };
        let restores_prior = target == prior.state;
        record.set_lifecycle_state(target, Utc::now());
        // #12012: the next relaunch resumes the same conversation.
        record.claude_session_id = prior.claude_session_id.clone();
        record.conversation = prior.conversation.clone(); // #14511
        if restores_prior {
            record.terminal_at = prior.terminal_at;
            record.stop_cause = prior.stop_cause;
        }
        guard.upsert(record.clone()).await?;
        drop(guard);
        // #7087: leaving Active changes the active-project set again.
        self.bump_residency_generation();
        info!(id = %prior.id, state = %record.state, "in-place reactivate rolled back (#12012)");
        Ok(Reverted::RolledBack(record))
    }
}

/// What [`SessionManager::revert_reactivation`] did (#12019).
#[derive(Debug)]
pub(crate) enum Reverted {
    /// The record was written back to the prior state; the stored record.
    RolledBack(SessionRecord),
    /// Nothing was written: the stored record, and why it was left alone.
    Kept {
        record: SessionRecord,
        reason: String,
    },
}

#[cfg(test)]
impl Reverted {
    /// The stored record after the call, either way.
    pub(crate) fn into_record(self) -> SessionRecord {
        match self {
            Self::RolledBack(record) | Self::Kept { record, .. } => record,
        }
    }
}
