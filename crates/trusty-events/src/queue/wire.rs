//! The wire shapes of `events.queue.publish`, `events.queue.stream` and
//! `events.queue.ack` (#13151).
//!
//! Why: the three methods share a request shape for naming a message
//! (recipient plus message id), and one place validates both fields.
//! What: method names, request and reply types, and [`validate_key`]. Every
//! request refuses an unknown field, so a later field such as `not_before`
//! (P2) sent to this daemon is an error instead of being ignored.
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

/// Longest recipient or message id, in bytes.
pub(crate) const MAX_NAME_BYTES: usize = 256;

/// Where a stored message stands.
///
/// `Delivered` means the recipient acked it, that is, accepted it. Whether the
/// recipient later completed the work is not tracked by the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageStatus {
    /// Stored and not yet acked; sent on every stream the recipient opens.
    Queued,
    /// Acked by the recipient; never sent again.
    Delivered,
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
