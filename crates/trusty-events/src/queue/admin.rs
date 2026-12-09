//! Operator methods on the queue: `events.queue.list` and
//! `events.queue.redrive` (epic #13150 phase P1b, plan v3.1 sections C and E).
//!
//! Why: a failing delivery must be visible, and a dead letter must be
//! replayable without minting a new id, so the recipient's own dedup by
//! message id still holds. A replay whose prior acceptance cannot be checked
//! is refused, never guessed.
//! What: `list` answers per recipient the pending count, the oldest pending
//! age, each message's attempts, next send time and last error, and the dead
//! letters. `redrive` moves a dead letter back to queued under its original
//! recipient and id with a fresh send budget; a message already queued or
//! delivered is left alone and its state answered; an id with no record (never
//! published, or its receipt aged out after seven days) is refused with the
//! reason.
//! Test: `super::retry_tests::queue_list_reports_oldest_pending_age_attempts_last_error_and_dead`,
//! `super::retry_tests::redrive_requeues_a_dead_letter_under_its_own_id`,
//! `super::retry_tests::a_duplicate_redrive_is_harmless`,
//! `super::retry_tests::redrive_after_the_receipt_aged_out_is_refused`.

use std::sync::Arc;

use trusty_common::uds::server::{RpcError, RpcRouter};

use super::store::RedriveOutcome;
use super::wire::{
    AckParams, ListParams, ListReply, METHOD_QUEUE_LIST, METHOD_QUEUE_REDRIVE, MessageStatus,
    RedriveReply, validate_key,
};
use super::{Queue, blocking};

/// The start of the refusal a redrive of an unknown id gets.
pub(crate) const REDRIVE_UNVERIFIABLE: &str = "replay_refused";

/// Register `events.queue.list` and `events.queue.redrive`.
pub(super) fn register(router: RpcRouter, queue: Arc<Queue>) -> RpcRouter {
    let listing = Arc::clone(&queue);
    router
        .typed(METHOD_QUEUE_LIST, move |params: ListParams| {
            let queue = Arc::clone(&listing);
            async move { list(&queue, params).await }
        })
        .typed(METHOD_QUEUE_REDRIVE, move |params: AckParams| {
            let queue = Arc::clone(&queue);
            async move { redrive(&queue, params).await }
        })
}

/// Per-recipient queue state.
///
/// # Errors
///
/// `invalid_params` for a bad recipient; `internal` when the store fails.
async fn list(queue: &Queue, params: ListParams) -> Result<ListReply, RpcError> {
    if let Some(recipient) = &params.recipient {
        validate_key("recipient", recipient)?;
    }
    let now = queue.clock.now_ms();
    let recipients = blocking(queue, METHOD_QUEUE_LIST, move |store| {
        store.list(params.recipient.as_deref(), now)
    })
    .await?;
    Ok(ListReply { recipients })
}

/// Queue a dead letter again under its own recipient and id.
///
/// # Errors
///
/// `invalid_params` starting [`REDRIVE_UNVERIFIABLE`] when no record exists,
/// so prior acceptance cannot be checked; the retryable `queue_full` when the
/// recipient is at capacity; `internal` when the store fails. Nothing is
/// written on any error.
async fn redrive(queue: &Queue, params: AckParams) -> Result<RedriveReply, RpcError> {
    validate_key("recipient", &params.recipient)?;
    validate_key("message_id", &params.message_id)?;
    let AckParams {
        recipient,
        message_id,
    } = params;
    let (r, m) = (recipient.clone(), message_id.clone());
    let now = queue.clock.now_ms();
    let outcome = blocking(queue, METHOD_QUEUE_REDRIVE, move |store| {
        store.redrive(&r, &m, now)
    })
    .await?;
    let (status, redriven) = match outcome {
        RedriveOutcome::Redriven => (MessageStatus::Queued, true),
        RedriveOutcome::AlreadyQueued => (MessageStatus::Queued, false),
        RedriveOutcome::AlreadyDelivered => (MessageStatus::Delivered, false),
        // #13150 P1b (plan v3.1 B "Retention"): no evidence, no replay.
        RedriveOutcome::Unknown => {
            return Err(RpcError::invalid_params(format!(
                "{REDRIVE_UNVERIFIABLE}: no record of {message_id:?} for {recipient:?}; it was \
                 never published or its receipt aged out after 7 days, so prior acceptance \
                 cannot be checked"
            )));
        }
    };
    if redriven {
        queue.wake();
    }
    Ok(RedriveReply {
        recipient,
        message_id,
        status,
        redriven,
    })
}
