//! Declining a pending handoff proposal (#13350).
//!
//! Why: a proposal could only be approved; the owner had no way to refuse
//! one, so a proposal he did not want stayed pending for good.
//! What: [`decline`] (`ta decline <instance> <key>`) and [`decline_reply`]
//! (the owner's chat reply `decline <key>`, `cancel <key>` or `no <key>`)
//! append one `decided` line to the approvals ledger, under its lock: result
//! `outcome_unknown` with [`DECLINED_OUTCOME`], marked [`Declined`]. A binary
//! that predates this reads the line as a final unknown outcome and refuses
//! to approve the key; this build reads the mark, and
//! [`super::approvals::approve`] refuses with [`ApprovalError::Declined`].
//! A cancel is a decline under another word and is recorded the same way.
//! Test: `super::tests::decline_tests`, `crate::ask::tests::decline_reply_tests`.

use serde::{Deserialize, Serialize};

use super::approval_gate::shown;
use super::approvals::{
    APPROVAL_RECORD_VERSION, ApprovalError, ApprovalRecord, Approvals, DECLINED_OUTCOME, Decision,
};
use super::ledger::{Ledger, Outcome, now};
use super::{HandoffError, validate_key};
use crate::ask::owner_turns::{answer_words, owner_part};
use crate::ask::{AskError, AskOrigin};
use crate::assistants::AssistantHome;

/// The first words of a chat reply that declines a proposal.
const DECLINE_WORDS: &[&str] = &["decline", "cancel", "no"];

/// Where the owner declined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclineVia {
    /// `ta decline` at the owner's terminal.
    Cli,
    /// The owner's chat reply on an owner channel.
    Chat,
}

/// The mark on the `decided` line that records a decline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declined {
    pub via: DeclineVia,
}

/// What [`decline`] reports; a repeated decline reports the first one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclineReport {
    pub key: String,
    /// When the decline was recorded.
    pub declined_at: String,
}

/// Decline the pending proposal `key`; it never dispatches afterwards.
///
/// Why: #13350 criteria 1, 6 and 7 — the owner's one way to refuse a
/// proposal, persisted in the store so it outlives a restart.
/// What: under the approvals lock, refuses an unknown key
/// ([`ApprovalError::UnknownProposal`]) and a key already dispatched or with
/// an unknown outcome ([`ApprovalError::AlreadyDecided`]), in the approvals
/// store or, when approve lost its `decided` line, in the handoff ledger
/// (read without its lock, [`Ledger::snapshot`]). A key already declined
/// writes nothing and reports the first decline. A pending key, or one whose
/// dispatch failed, gets one declined `decided` line. A store or ledger that
/// cannot be read, or a decline that cannot be written, is
/// [`ApprovalError::DeclineNotRecorded`]: the proposal stays as it was. The
/// lock is the one [`super::approvals::approve`] holds through its dispatch,
/// so a racing approve and decline end in one outcome. `ta decline` works on
/// a stopped instance, since a decline sends nothing; the chat reply does
/// not, because a stopped instance refuses every ask first.
/// Test: `super::tests::decline_tests::a_declined_proposal_is_recorded_and_never_dispatches`,
/// `super::tests::decline_tests::a_dispatch_with_a_lost_decided_line_cannot_be_declined`,
/// `super::tests::decline_tests::a_failed_decline_append_records_nothing_and_approve_still_works`,
/// `super::tests::decline_tests::a_failed_dispatch_can_be_declined_and_then_never_approved`,
/// `super::tests::decline_tests::declining_twice_is_a_no_op_with_the_same_answer`,
/// `super::tests::decline_tests::a_failed_decline_open_reports_the_error_and_records_nothing`,
/// `super::tests::decline_tests::a_dispatched_proposal_cannot_be_declined`,
/// `super::tests::decline_tests::an_unknown_key_is_refused_by_decline`,
/// `super::tests::decline_tests::a_decline_racing_an_approve_resolves_to_one_outcome`.
pub async fn decline(
    home: &AssistantHome,
    key: &str,
    via: DeclineVia,
) -> Result<DeclineReport, ApprovalError> {
    let key = validate_key(key)?;
    let mut approvals = match Approvals::open(&Approvals::path_for(home)).await {
        Ok(approvals) => approvals,
        Err(source) => return Err(ApprovalError::DeclineNotRecorded { key, source }),
    };
    decline_locked(home, &mut approvals, key, via)
}

/// [`decline`] on an approvals ledger the caller already holds locked.
fn decline_locked(
    home: &AssistantHome,
    approvals: &mut Approvals,
    key: String,
    via: DeclineVia,
) -> Result<DeclineReport, ApprovalError> {
    let Some(proposal) = approvals.proposals().remove(&key) else {
        return Err(ApprovalError::UnknownProposal { key });
    };
    // #13350 criterion 7: a second decline (or cancel) changes nothing.
    if let Some(declined_at) = proposal.declined_at {
        return Ok(DeclineReport { key, declined_at });
    }
    match &proposal.decision {
        // The approvals store records no send: pending, or a failed
        // dispatch. A send whose `decided` line was lost is checked below.
        None | Some(Decision::Failed { .. }) => {}
        Some(decision) => {
            return Err(ApprovalError::AlreadyDecided {
                outcome: decision.describe(),
                key,
            });
        }
    }
    // #13350: approve may have dispatched and then failed to write its
    // `decided` line; the handoff ledger records what was sent.
    let ledger = match Ledger::snapshot(&Ledger::path_for(home)) {
        Ok(ledger) => ledger,
        Err(source) => return Err(ApprovalError::DeclineNotRecorded { key, source }),
    };
    if let Some(outcome) = ledger.entries().get(&key).and_then(|e| sent(&e.outcome)) {
        return Err(ApprovalError::AlreadyDecided { outcome, key });
    }
    let at = now();
    let record = ApprovalRecord::Decided {
        v: APPROVAL_RECORD_VERSION,
        key: key.clone(),
        at: at.clone(),
        result: Decision::OutcomeUnknown {
            error: DECLINED_OUTCOME.to_string(),
        },
        proof: None,
        declined: Some(Declined { via }),
    };
    // #13350: fail closed; an unwritten decline is an error, never a decline.
    let written = if injected_append_failure() {
        Err(HandoffError::LedgerIo {
            path: Approvals::path_for(home),
            source: std::io::Error::other("injected append failure"),
        })
    } else {
        approvals.append(record)
    };
    match written {
        Ok(()) => Ok(DeclineReport {
            key,
            declined_at: at,
        }),
        Err(source) => Err(ApprovalError::DeclineNotRecorded { key, source }),
    }
}

/// What the handoff ledger says was sent for a key; `None` for a failed
/// dispatch, which sent nothing.
fn sent(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Dispatched { handle, .. } => Some(format!(
            "the handoff ledger records it dispatched as `{handle}`"
        )),
        Outcome::OutcomeUnknown { error } => Some(format!(
            "the handoff ledger records an unknown outcome: {error}"
        )),
        Outcome::Failed { .. } => None,
    }
}

/// Whether a test asked the next decline append to fail (#13350).
#[cfg(test)]
fn injected_append_failure() -> bool {
    test_seam::FAIL_APPEND.with(|fail| fail.replace(false))
}

/// No test seam outside tests: the append always runs.
#[cfg(not(test))]
fn injected_append_failure() -> bool {
    false
}

/// The key of a chat reply `decline <key>`, `cancel <key>` or `no <key>`.
///
/// What: trimmed, one trailing `.` or `!` dropped; exactly two words, the
/// first one of `DECLINE_WORDS` in any case. Anything else is `None`.
/// [`decline_reply`] passes the owner's words without the window's notes.
/// Test: `crate::ask::tests::decline_reply_tests::an_owner_decline_reply_declines_and_runs_no_model`,
/// `crate::ask::tests::decline_reply_tests::a_no_naming_no_proposal_reaches_the_model`.
pub fn reply_key(text: &str) -> Option<&str> {
    let text = text.trim();
    let text = text.strip_suffix(['.', '!']).unwrap_or(text);
    let mut words = text.split_whitespace();
    let (Some(word), Some(key), None) = (words.next(), words.next(), words.next()) else {
        return None;
    };
    DECLINE_WORDS
        .iter()
        .any(|w| w.eq_ignore_ascii_case(word))
        .then_some(key)
}

/// The ask engine's answer to an owner's decline reply, or `None` when
/// `question` is not one.
///
/// Why: #13350 criterion 1 — a chat "no" or "cancel" recorded nothing.
/// What: only on an owner channel ([`AskOrigin::is_owner_channel`]), only
/// for a [`reply_key`] naming a proposal the store holds; otherwise `None`
/// and the ask runs as before. #14561: the key is read from `question`
/// without the one exact run of notes the chat window appends
/// (`answer_words`); a changed or repeated note declines nothing. #13369: a
/// key the pending-action store holds is declined there first
/// ([`crate::ask::tools::approved_write::decline::decline_reply`]). A home
/// with no approvals store is `None` and no store is created. The lookup
/// and the decline share one lock. A store that cannot be opened, and every decline error, is `Some(Err)`
/// ([`AskError::Decline`]), so the owner sees it and no model runs.
/// Test: `crate::ask::tests::decline_reply_tests::an_owner_decline_reply_declines_and_runs_no_model`,
/// `crate::ask::tests::decline_reply_tests::a_decline_reply_off_the_owner_channel_declines_nothing`,
/// `crate::ask::tests::decline_reply_tests::a_failed_decline_reply_is_an_error_and_records_nothing`,
/// `crate::ask::tests::window_decline_tests::a_typed_decline_as_the_window_sends_it_declines_that_item`,
/// `crate::ask::tests::window_decline_tests::a_note_lookalike_after_a_decline_declines_nothing`,
/// `crate::ask::tests::approved_write_decline_tests::an_owner_decline_reply_declines_a_write_action_and_runs_no_model`,
/// `crate::ask::tests::approved_write_decline_tests::a_write_action_decline_reply_off_the_owner_channel_declines_nothing`.
pub async fn decline_reply(
    home: &AssistantHome,
    origin: Option<AskOrigin>,
    question: &str,
) -> Option<Result<String, AskError>> {
    if !AskOrigin::is_owner_channel(origin) {
        return None;
    }
    // #14561: the window appends its notes to every typed text.
    let key = reply_key(answer_words(owner_part(question)))?;
    // #13369: a pending write action (`pa-` id) is declined in its own store.
    if let Some(answer) = crate::ask::tools::approved_write::decline::decline_reply(home, key).await
    {
        return Some(answer);
    }
    let path = Approvals::path_for(home);
    if matches!(path.try_exists(), Ok(false)) {
        return None;
    }
    let failed = |e: ApprovalError| AskError::Decline(e.to_string());
    let mut approvals = match Approvals::open(&path).await {
        Ok(approvals) => approvals,
        Err(source) => {
            let key = key.to_string();
            return Some(Err(failed(not_recorded(key, source))));
        }
    };
    if !approvals.proposals().contains_key(key) {
        return None;
    }
    let report = decline_locked(home, &mut approvals, key.to_string(), DeclineVia::Chat);
    Some(report.map(|r| reply_text(&r.key)).map_err(failed))
}

/// The decline-not-recorded error for `key`.
fn not_recorded(key: String, source: HandoffError) -> ApprovalError {
    ApprovalError::DeclineNotRecorded { key, source }
}

/// The chat answer to a decline; the same for a repeated one.
fn reply_text(key: &str) -> String {
    format!(
        "Proposal `{}` is declined. Nothing was handed off, and approving it is refused.",
        shown(key)
    )
}

/// #13350: the test-only seam that fails one decline append on this thread,
/// after the store opened, so the append error arm is reachable.
#[cfg(test)]
pub(crate) mod test_seam {
    thread_local! {
        /// Set to fail the next decline append on this thread.
        pub(crate) static FAIL_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
}
