//! Feeding one session's envelopes to the terminal UI's turn view-model
//! (#12453 I2).
//!
//! Why: `tcode tui` reads its turns, folded tool groups and message queue
//! from `trusty_code_tui::turn_view`, fed by [`TurnViewAdapter`]. The pump
//! that tails `session.events` needs one place that owns the adapter, the
//! session's stream cursor and the rule for which envelopes are stale, and
//! one place that knows how to retry a send that raced the previous turn's
//! end.
//! What: [`TurnFeed`] (adapter + stream cursor, one per session) and
//! [`TurnFeed::forward`], which emits `ReplEvent::Turn` inputs, a
//! `ReplEvent::ContextUsage` for a context-budget event, and every other
//! event through `forward_session_event`; [`retry_on_overlap`] and
//! [`is_overlap_rejection`] for the send.
//! Test: `turn_feed_tests::*` (sibling file).

use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::mpsc::UnboundedSender;
use trusty_code_tui::ReplEvent;

use crate::events::{Event, SessionEventEnvelope};

use super::error::EngineError;
use super::session_events::forward_session_event;
use super::turn_view_adapter::TurnViewAdapter;

/// Extra `task.run` attempts after an overlap rejection (review note 5).
pub(super) const OVERLAP_RETRIES: u32 = 5;

/// Wait between overlap retries.
pub(super) const OVERLAP_BACKOFF: Duration = Duration::from_millis(200);

/// The `-32003 invalid_argument` code `begin_execution` refuses with.
const CODE_INVALID_ARGUMENT: i32 = -32003;

/// One session's turn-view feed: the adapter and the stream cursor.
///
/// Why: the adapter is seq-idempotent within one session's stream, and the
/// daemon's `seq` restarts for a new session or daemon, so the feed is
/// rebuilt on every attach to a new session (review note 4). Each chat turn
/// opens a fresh `session.events` stream; without a cursor that stream
/// replays the whole ring buffer, and the previous turn's `SessionDone`
/// would end the new turn's pump at once.
/// What: [`Self::after_seq`] is the stream cursor a pump resumes from;
/// [`Self::begin_turn`] records when this client sent the turn the pump
/// follows.
/// Test: `turn_feed_tests::a_second_turn_skips_the_first_turns_replay`,
/// `turn_feed_tests::a_new_feed_translates_a_restarted_seq`.
#[derive(Debug, Default)]
pub(super) struct TurnFeed {
    adapter: TurnViewAdapter,
    after_seq: Option<u64>,
    sent_at: Option<DateTime<Utc>>,
}

impl TurnFeed {
    /// A feed for a session nothing has been read from yet.
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// The highest `seq` forwarded; a stream resumes above it.
    pub(super) fn after_seq(&self) -> Option<u64> {
        self.after_seq
    }

    /// Record that this client is sending a new turn at `sent_at`.
    pub(super) fn begin_turn(&mut self, sent_at: DateTime<Utc>) {
        self.sent_at = Some(sent_at);
    }

    /// Forward one envelope to the terminal UI. Returns `true` when the
    /// event ends the turn this pump follows.
    ///
    /// Why: tool calls reach the TUI as turn-view inputs and render as
    /// folded groups, so they must not also arrive as per-call cards; every
    /// other event keeps its existing mapping (#12453 I2).
    /// What: an envelope at or below the cursor is dropped, and so is one
    /// stamped with a turn that started before the time [`Self::begin_turn`]
    /// recorded: the daemon starts a run only after
    /// the previous one ended, so such an event is the tail of an earlier
    /// run (one a cancel cut the last pump off from). Both clocks are this
    /// host's, the daemon being on a Unix socket. Otherwise the cursor advances,
    /// the adapter's inputs go out as `ReplEvent::Turn` (before the event's
    /// own mapping, so the view closes a turn with the daemon's outcome),
    /// a `ContextBudget` becomes `ReplEvent::ContextUsage` carrying its
    /// `overhead_pct`, tool events stop there, and any other event goes
    /// through `forward_session_event`, whose return value this returns. An
    /// unstamped envelope is never stale: an older daemon stamps nothing.
    /// Test: `turn_feed_tests::tool_events_reach_the_tui_as_turn_inputs_only`,
    /// `turn_feed_tests::context_budget_reports_context_use`,
    /// `turn_feed_tests::a_second_turn_skips_the_first_turns_replay`.
    pub(super) fn forward(
        &mut self,
        envelope: SessionEventEnvelope,
        tx: &UnboundedSender<ReplEvent>,
    ) -> bool {
        if self.after_seq.is_some_and(|last| envelope.seq <= last) {
            return false;
        }
        self.after_seq = Some(envelope.seq);
        if envelope
            .turn
            .as_ref()
            .zip(self.sent_at)
            .is_some_and(|(stamp, sent_at)| stamp.started_at < sent_at)
        {
            return false;
        }
        for input in self.adapter.translate(&envelope) {
            let _ = tx.send(ReplEvent::Turn(input));
        }
        match &envelope.event {
            Event::ToolStarted { .. } | Event::ToolFinished { .. } | Event::ToolError { .. } => {
                false
            }
            Event::ContextBudget { overhead_pct, .. } => {
                let _ = tx.send(ReplEvent::ContextUsage {
                    used_pct: *overhead_pct,
                });
                false
            }
            _ => forward_session_event(envelope, tx),
        }
    }
}

/// Whether `err` is the daemon refusing a run because the previous one has
/// not released its slot yet.
///
/// Test: `turn_feed_tests::only_the_overlap_refusal_is_retryable`.
pub(super) fn is_overlap_rejection(err: &EngineError) -> bool {
    matches!(
        err,
        EngineError::Rpc { code, message, .. }
            if *code == CODE_INVALID_ARGUMENT && message.contains("already has a task running")
    )
}

/// Run `attempt`, retrying an overlap rejection up to `retries` more times.
///
/// Why: a message released from the queue goes out the moment the
/// previous turn's `SessionDone` arrives, which can precede the daemon's
/// `finish_execution`; the daemon then refuses with "already has a task
/// running" (review note 5).
/// What: waits `backoff` between attempts. Any other error, or the last
/// overlap rejection, is returned unchanged.
/// Test: `turn_feed_tests::an_overlap_rejection_is_retried_then_succeeds`,
/// `turn_feed_tests::overlap_retries_are_bounded`.
pub(super) async fn retry_on_overlap<T, F, Fut>(
    mut attempt: F,
    retries: u32,
    backoff: Duration,
) -> Result<T, EngineError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, EngineError>>,
{
    let mut retried = 0;
    loop {
        match attempt().await {
            Err(err) if retried < retries && is_overlap_rejection(&err) => {
                retried += 1;
                tokio::time::sleep(backoff).await;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
#[path = "turn_feed_tests.rs"]
mod turn_feed_tests;
