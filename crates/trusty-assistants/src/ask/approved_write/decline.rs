//! Declining a pending write action by its `pa-` id (#13369).
//!
//! Why: a proposed write could only be approved; the owner had no way to
//! refuse one, so a write he did not want stayed pending for good.
//! What: [`decline_action`] (reached from `ta decline` and from the owner's
//! chat reply, [`decline_reply`]) appends one `decided` line to
//! `pending_actions.jsonl` under its lock: outcome `failed` with
//! [`DECLINED_ERROR`], marked [`Declined`]. A binary that predates this reads
//! the line as a final failure and refuses to approve the action; this build
//! folds it to [`ActionState::Declined`], and approve refuses with
//! [`ActionError::Declined`] before the prompt and again under the lock.
//! Test: `crate::ask::tests::approved_write_decline_tests` — the whole module.

use super::store::{
    ACTION_ID_PREFIX, ActionError, ActionOutcome, ActionRecord, ActionState,
    PENDING_ACTION_RECORD_VERSION, fold, settled, store_path,
};
use crate::ask::AskError;
use crate::assistants::AssistantHome;
use crate::handoff::approval_gate::shown;
use crate::handoff::approvals::Approvals;
use crate::handoff::decline::{DeclineReport, DeclineVia, Declined};
use crate::handoff::ledger::{LockedJsonl, now};

/// The `error` of a declined action's `decided` line.
pub const DECLINED_ERROR: &str = "declined by the owner; nothing was run";

/// What [`decline_action`] did with an id.
#[derive(Debug)]
pub enum ActionDecline {
    /// The id is not a pending action of this home; try the handoffs.
    NotAnAction,
    /// Declined now, or already; a repeat reports the first decline.
    Declined(DeclineReport),
}

/// Decline the pending write action `id`; it never runs afterwards.
///
/// Why: #13369 criteria 1, 4, 5 and 6 — the owner's way to refuse a
/// proposed write, persisted in the store so it outlives a restart.
/// What: an id without [`ACTION_ID_PREFIX`], no store file (none is
/// created), or an id the store does not hold is [`ActionDecline::NotAnAction`].
/// Under the store lock, in order: an id the handoff approvals also hold is
/// [`ActionError::Ambiguous`]; an action of another instance is
/// [`ActionError::InstanceMismatch`]; one already declined writes nothing
/// and reports the first decline; one approved, run or with an unknown
/// outcome is [`ActionError::AlreadyApproved`]; a pending one gets one
/// declined `decided` line. Any store or approvals open, read or append
/// error is [`ActionError::DeclineNotRecorded`] and the action stays
/// pending. No presence check and no lifecycle check: a decline runs
/// nothing, so it works on a stopped instance. Lock order is the action
/// store, then the approvals; nothing takes them the other way round.
/// Test: `crate::ask::tests::approved_write_decline_tests::a_declined_action_is_recorded_and_no_longer_pending`,
/// `crate::ask::tests::approved_write_decline_tests::declining_an_action_twice_is_a_no_op_with_the_same_answer`,
/// `crate::ask::tests::approved_write_decline_tests::a_failed_decline_append_records_nothing_and_approve_still_runs`,
/// `crate::ask::tests::approved_write_decline_tests::a_failed_decline_open_reports_the_error_and_records_nothing`,
/// `crate::ask::tests::approved_write_decline_tests::an_approved_action_cannot_be_declined`,
/// `crate::ask::tests::approved_write_decline_tests::decline_routes_only_this_instances_actions`,
/// `crate::ask::tests::approved_write_decline_tests::ta_decline_routes_an_action_a_handoff_and_refuses_an_ambiguous_id`,
/// `crate::ask::tests::approved_write_decline_tests::a_stopped_instance_can_still_decline_an_action`.
pub async fn decline_action(
    home: &AssistantHome,
    id: &str,
    via: DeclineVia,
) -> Result<ActionDecline, ActionError> {
    let not_recorded = |reason: &dyn std::fmt::Display| ActionError::DeclineNotRecorded {
        id: id.to_string(),
        reason: reason.to_string(),
    };
    let path = store_path(home);
    if !id.starts_with(ACTION_ID_PREFIX) || !path.try_exists().map_err(|e| not_recorded(&e))? {
        return Ok(ActionDecline::NotAnAction);
    }
    let mut log = LockedJsonl::<ActionRecord>::open(&path)
        .await
        .map_err(|e| not_recorded(&e))?;
    let Some(action) = fold(log.records()).remove(id) else {
        return Ok(ActionDecline::NotAnAction);
    };
    // #13369: one id never means two things to the owner, as in approve.
    let handoffs = Approvals::path_for(home);
    if handoffs.try_exists().map_err(|e| not_recorded(&e))? {
        let approvals = Approvals::open(&handoffs)
            .await
            .map_err(|e| not_recorded(&e))?;
        if approvals.proposals().contains_key(id) {
            return Err(ActionError::Ambiguous { id: id.to_string() });
        }
    }
    if action.instance != home.id().as_str() {
        return Err(ActionError::InstanceMismatch { id: id.to_string() });
    }
    // #13369 criterion 5: a second decline changes nothing.
    if let ActionState::Declined { at, .. } = &action.state {
        return Ok(ActionDecline::Declined(DeclineReport {
            key: id.to_string(),
            declined_at: at.clone(),
        }));
    }
    settled(&action)?;
    let at = now();
    let record = ActionRecord::Decided {
        v: PENDING_ACTION_RECORD_VERSION,
        id: id.to_string(),
        at: at.clone(),
        outcome: ActionOutcome::Failed {
            error: DECLINED_ERROR.to_string(),
        },
        declined: Some(Declined { via }),
    };
    // #13369: fail closed; an unwritten decline is an error, never a decline.
    if injected_append_failure() {
        return Err(not_recorded(&"injected append failure"));
    }
    log.append(record).map_err(|e| not_recorded(&e))?;
    Ok(ActionDecline::Declined(DeclineReport {
        key: id.to_string(),
        declined_at: at,
    }))
}

/// The ask engine's answer to an owner's decline reply naming a write
/// action, or `None` when `key` is not one.
///
/// Why: #13369 criterion 1 — the chat reply `decline|cancel|no <key>` of
/// #13350 read only the handoff approvals.
/// What: called by [`crate::handoff::decline_reply`] on an owner channel,
/// with the key of the two-word reply, before the approvals lookup.
/// [`ActionDecline::NotAnAction`] is `None`, so the handoff path runs; a
/// decline, new or repeated, is the same answer; every error is
/// `Some(Err)` ([`AskError::Decline`]), so no model runs.
/// Test: `crate::ask::tests::approved_write_decline_tests::an_owner_decline_reply_declines_a_write_action_and_runs_no_model`,
/// `crate::ask::tests::approved_write_decline_tests::a_failed_write_action_decline_reply_is_an_error_and_records_nothing`.
pub async fn decline_reply(home: &AssistantHome, key: &str) -> Option<Result<String, AskError>> {
    match decline_action(home, key, DeclineVia::Chat).await {
        Ok(ActionDecline::NotAnAction) => None,
        Ok(ActionDecline::Declined(report)) => Some(Ok(format!(
            "Write action `{}` is declined. Nothing was run, and approving it is refused.",
            shown(&report.key)
        ))),
        Err(e) => Some(Err(AskError::Decline(e.to_string()))),
    }
}

/// Whether a test asked the next decline append to fail; #13369 reuses the
/// #13350 seam, `crate::handoff::decline::test_seam`.
#[cfg(test)]
fn injected_append_failure() -> bool {
    crate::handoff::decline::test_seam::FAIL_APPEND.with(|fail| fail.replace(false))
}

/// No test seam outside tests: the append always runs.
#[cfg(not(test))]
fn injected_append_failure() -> bool {
    false
}
