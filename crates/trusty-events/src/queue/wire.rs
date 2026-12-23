//! The wire shapes of `events.queue.publish`, `events.queue.stream`,
//! `events.queue.ack` (#13151), `events.queue.list` and
//! `events.queue.redrive` (epic #13150 phase P1b).
//!
//! Why: the methods share a request shape for naming a message (recipient
//! plus message id), and one place validates both fields.
//! What: method names, request and reply types, and [`validate_key`]. Every
//! request refuses an unknown field, so a field this daemon does not know is
//! an error instead of being ignored.
//! Test: `super::tests::an_unknown_request_field_is_refused`,
//! `super::tests::an_empty_or_oversized_name_is_refused`.

use serde::{Deserialize, Serialize};
use trusty_common::uds::server::RpcError;

/// Enqueue one message for one recipient.
pub(crate) const METHOD_QUEUE_PUBLISH: &str = "events.queue.publish";
/// Stream a recipient's unacked messages, then new ones.
pub(crate) const METHOD_QUEUE_STREAM: &str = "events.queue.stream";
/// Mark one message delivered: the recipient accepted it.
pub(crate) const METHOD_QUEUE_ACK: &str = "events.queue.ack";
/// Report per-recipient queue state (#13150 P1b).
pub(crate) const METHOD_QUEUE_LIST: &str = "events.queue.list";
/// Return one dead letter to its recipient's queue under its own id (#13150 P1b).
pub(crate) const METHOD_QUEUE_REDRIVE: &str = "events.queue.redrive";

/// Longest recipient or message id, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 256;

/// Where a stored message stands.
///
/// `Delivered` means the recipient acked it, that is, accepted it. Whether the
/// recipient later completed the work is not tracked by the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageStatus {
    /// Stored and not yet acked; sent when due.
    Queued,
    /// Acked by the recipient; never sent again.
    Delivered,
    /// Sent [`super::schedule::MAX_ATTEMPTS`] times without an ack; kept until
    /// an operator redrives it (#13150 P1b).
    Dead,
}

/// `events.queue.publish` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishParams {
    /// Who the message is for, for example `assistant:<id>`.
    pub recipient: String,
    /// The publisher's stable id; a second publish with it is a no-op.
    pub message_id: String,
    /// The message body, stored and sent as given.
    pub payload: serde_json::Value,
    /// #13150 P1b: not sent before this UTC time, in epoch seconds. Absent
    /// means now; a past time is sent at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_unix: Option<i64>,
}

/// `events.queue.publish` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PublishReply {
    /// The recipient named in the request.
    pub recipient: String,
    /// The message id named in the request.
    pub message_id: String,
    /// The stored state after this call.
    pub status: MessageStatus,
    /// `true` when the message was already stored; nothing changed.
    pub duplicate: bool,
}

/// `events.queue.stream` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamParams {
    /// Whose messages to stream.
    pub recipient: String,
}

/// One `events.queue.stream` item: a message the recipient has not acked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct QueuedMessage {
    /// The recipient it was published to.
    pub recipient: String,
    /// The publisher's id; ack with this.
    pub message_id: String,
    /// The body as published.
    pub payload: serde_json::Value,
    /// Store order, increasing across restarts.
    pub seq: u64,
    /// When it was published, Unix milliseconds.
    pub published_at_ms: i64,
    /// #13150 P1b: the publisher's `not_before_unix`, if it gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_unix: Option<i64>,
    /// #13150 P1b: sends so far; on a stream frame, this send's number (1 is
    /// the first).
    #[serde(default)]
    pub attempt: u32,
}

/// `events.queue.ack` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AckParams {
    /// The recipient acking.
    pub recipient: String,
    /// The message it accepted.
    pub message_id: String,
}

/// `events.queue.ack` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AckReply {
    /// The recipient named in the request.
    pub recipient: String,
    /// The message id named in the request.
    pub message_id: String,
    /// Always [`MessageStatus::Delivered`].
    pub status: MessageStatus,
    /// `true` when an earlier ack had already delivered it.
    pub already_delivered: bool,
}

/// `events.queue.list` params.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListParams {
    /// Only this recipient; absent lists every recipient with a pending
    /// message or a dead letter.
    #[serde(default)]
    pub recipient: Option<String>,
}

/// One message in an `events.queue.list` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ListedMessage {
    /// The publisher's id.
    pub message_id: String,
    /// Sends so far.
    pub attempts: u32,
    /// Why the last send failed, if one did.
    pub last_error: Option<String>,
    /// Queued: the next send time; dead: when it was dead-lettered. Unix
    /// seconds.
    pub at_unix: Option<i64>,
}

/// One recipient in an `events.queue.list` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecipientState {
    /// The recipient.
    pub recipient: String,
    /// Messages waiting for an ack, including ones not yet due.
    pub pending: u64,
    /// Seconds since the oldest pending message became sendable; `None`
    /// when no pending message is due yet.
    pub oldest_pending_age_secs: Option<i64>,
    /// The pending messages, in store order, at most [`LIST_LIMIT`].
    pub queued: Vec<ListedMessage>,
    /// How many dead letters the recipient has.
    pub dead_count: u64,
    /// The dead letters, in store order, at most [`LIST_LIMIT`].
    pub dead: Vec<ListedMessage>,
}

/// Most messages listed per section of one recipient.
pub(crate) const LIST_LIMIT: usize = 100;

/// `events.queue.list` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ListReply {
    /// One entry per recipient, by recipient name.
    pub recipients: Vec<RecipientState>,
}

/// `events.queue.redrive` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RedriveReply {
    /// The recipient named in the request.
    pub recipient: String,
    /// The message id named in the request.
    pub message_id: String,
    /// The stored state after this call.
    pub status: MessageStatus,
    /// `true` when this call moved a dead letter back to queued; `false`
    /// when the message was already queued or delivered and nothing changed.
    pub redriven: bool,
}

/// Refuse an empty, oversized or control-character `value` for `field`.
///
/// # Errors
///
/// `invalid_params` naming the field and the rule it broke.
pub(crate) fn validate_key(field: &str, value: &str) -> Result<(), RpcError> {
    if value.is_empty() {
        return Err(RpcError::invalid_params(format!("{field} is empty")));
    }
    if value.len() > MAX_NAME_BYTES {
        return Err(RpcError::invalid_params(format!(
            "{field} is {} bytes; the limit is {MAX_NAME_BYTES}",
            value.len()
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(RpcError::invalid_params(format!(
            "{field} contains a control character"
        )));
    }
    Ok(())
}
