//! The open action an owner's yes answers (#13600), split out of
//! `approval.rs` to keep it under the SLOC cap.
//!
//! Why: a memory change is carried out by the engine, so the engine must find
//! what a typed yes answers; the model names no id and repeats no payload.
//! What: [`answered_by`] only finds. [`super::permission`] still decides, with
//! every check of its own, and consumes the yes.
//! Test: `crate::ask::tests::memory_change_tests`.

use std::path::Path;

use serde_json::Value;

use super::{
    ApprovalError, AskTurn, answer_words, fold, is_yes, open_store, owner_turns, position,
};

/// The id and stored payload of the open action of `kind` that `turn`, the
/// owner's current message, says yes to.
///
/// What: `None` when the store file does not exist (nothing is created), or
/// when no such action is open: it must be not voided and not consumed, of
/// `instance` and `turn`'s thread, proposed at the owner turn just before
/// this one, and the message must be [`is_yes`] for its id. So a late yes, a
/// second one, one in another thread and one to another kind are `None`.
/// Errors as [`super::propose`] reports them; a proposal of `kind` without a
/// stored payload is [`ApprovalError::Store`]. Blocks on the store lock.
/// Test: `crate::ask::tests::memory_change_tests::a_late_yes_a_second_yes_and_a_yes_in_another_thread_forget_nothing`,
/// `crate::ask::tests::memory_change_tests::a_yes_to_a_mail_reaches_the_model_and_forgets_nothing`.
pub(crate) fn answered_by(
    home: &Path,
    instance: &str,
    turn: &AskTurn,
    kind: &str,
) -> Result<Option<(String, Value)>, ApprovalError> {
    let store = |reason| ApprovalError::Store { reason };
    // See #12453: a metadata error is an error, never "no pending action".
    let exists = super::store_path(home).try_exists();
    if !exists.map_err(|e| store(e.to_string()))? {
        return Ok(None);
    }
    let log = open_store(home).map_err(store)?;
    let turns =
        owner_turns(home, instance, turn).map_err(|reason| ApprovalError::Thread { reason })?;
    let Some((yes, before)) = turns.split_last() else {
        return Ok(None);
    };
    let (count, anchor) = position(before);
    let open = fold(log.records()).into_iter().find(|(id, e)| {
        !e.voided
            && !e.consumed
            && e.kind == kind
            && e.instance == instance
            && e.thread_id == turn.thread_id()
            && e.owner_turns == count
            && e.anchor_sha256 == anchor
            && is_yes(answer_words(yes), id)
    });
    match open {
        None => Ok(None),
        Some((id, entry)) => match entry.payload {
            Some(payload) => Ok(Some((id, payload))),
            None => Err(store(format!("write action `{id}` stores no payload"))),
        },
    }
}
