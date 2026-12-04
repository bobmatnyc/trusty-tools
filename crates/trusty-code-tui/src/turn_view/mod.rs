//! The shared turn view-model: one reducer and one JSON shape for every
//! chat surface (#12453 I1).
//!
//! Why: the tcode terminal UI, the web chat view and `ta tui` each need the
//! same three behaviours: tool calls folded to "Ran 4 commands (1 failed)",
//! the turn's start taken from the daemon, and messages typed mid-turn held
//! and sent after it. Building them once, free of any terminal library and of
//! any product's wire types, lets all three render one state.
//! What: [`TurnView`] folds [`TurnInput`]s into [`Turn`]s and owns the
//! message queue. Each product writes an adapter from its own events to
//! [`TurnInput`]. This module imports no `ratatui`, `crossterm` or
//! `trusty-code` item.
//! Test: `turn_view::tests::*` (sibling `tests.rs`).

mod input;
mod model;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub use input::{TurnInput, TurnOutcome};
pub use model::{ToolCall, ToolGroup, ToolStatus, Turn, TurnItem, TurnStatus};

/// Why a [`TurnView::submit`] call was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnViewError {
    /// The message was empty or whitespace only.
    #[error("refusing to submit an empty message")]
    EmptyMessage,
}

/// What the caller must do with a message passed to [`TurnView::submit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// No turn was active: send this text to the daemon now. The view has
    /// opened a running turn for it.
    SendNow(String),
    /// A turn is active: the message is held. `position` is its 1-based place
    /// in the queue.
    Queued {
        /// 1-based position in the queue.
        position: usize,
    },
}

/// The turn view-model: every turn seen so far plus the pending-message queue.
///
/// Why: one state every chat surface renders and serializes (#12453 I1).
/// What: `apply` folds daemon inputs; `submit` either releases a message or
/// queues it behind the active turn; `take_next_submission` releases the
/// queue one message at a time, in arrival order, once no turn is active.
///
/// JSON shape (stable; the web view and `ta tui` depend on it):
///
/// ```json
/// {
///   "turns": [{
///     "turn_id": "t-1",            // null until the daemon reports it
///     "started_at_ms": 1767225600000, // Unix ms, null until reported
///     "prompt": "fix the build",   // null for a turn another client sent
///     "status": "running",         // running|completed|failed|cancelled
///     "error": null,               // reason when status is failed
///     "items": [
///       { "kind": "text", "text": "Looking." },
///       { "kind": "tools", "summary": "Ran 4 commands (1 failed)",
///         "failed": 1,
///         "calls": [{ "call_id": "c1", "tool": "bash",
///                     "args_preview": "ls", "status": "succeeded",
///                     "result_preview": "ok" }] }
///     ]
///   }],
///   "queue": ["and then run the tests"]
/// }
/// ```
///
/// A call `status` is `running`, `succeeded` or `failed`. A turn is active
/// when its last entry in `turns` has status `running`.
/// Test: `turn_view::tests::state_json_shape_matches_golden`,
/// `turn_view::tests::messages_sent_mid_turn_are_released_in_order_after_it`,
/// `turn_view::tests::message_sent_when_idle_is_not_queued`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnView {
    turns: Vec<Turn>,
    queue: VecDeque<String>,
}

impl TurnView {
    /// An empty view: no turns, nothing queued.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every turn seen, oldest first.
    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// The running turn, if any.
    pub fn active_turn(&self) -> Option<&Turn> {
        self.turns.last().filter(|turn| turn.is_running())
    }

    /// Whether a turn is running, so a new message would queue.
    pub fn is_active(&self) -> bool {
        self.active_turn().is_some()
    }

    /// The held messages, in arrival order.
    pub fn queued(&self) -> impl Iterator<Item = &str> {
        self.queue.iter().map(String::as_str)
    }

    /// Accept a user message.
    ///
    /// Why: a message typed while the assistant works must not interrupt the
    /// turn or be lost; it waits its turn (#12453 I1, decision 3).
    /// What: an idle view opens a running turn for `text` and returns
    /// [`Submission::SendNow`]; an active view appends `text` to the queue
    /// and returns [`Submission::Queued`]. The daemon's own queueing is not
    /// involved.
    /// Errors: [`TurnViewError::EmptyMessage`] for an empty or
    /// whitespace-only message, which is neither sent nor queued.
    /// Test: `turn_view::tests::messages_sent_mid_turn_are_released_in_order_after_it`,
    /// `turn_view::tests::message_sent_when_idle_is_not_queued`,
    /// `turn_view::tests::empty_message_is_refused`.
    pub fn submit(&mut self, text: impl Into<String>) -> Result<Submission, TurnViewError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(TurnViewError::EmptyMessage);
        }
        if self.is_active() {
            self.queue.push_back(text);
            return Ok(Submission::Queued {
                position: self.queue.len(),
            });
        }
        self.turns.push(Turn::running(Some(text.clone())));
        Ok(Submission::SendNow(text))
    }

    /// Release the oldest queued message once no turn is active.
    ///
    /// Why: queued messages go out one per turn, in the order typed.
    /// What: returns `None` while a turn runs or the queue is empty;
    /// otherwise pops the front message, opens a running turn for it and
    /// returns it for the caller to send. The queue releases after a failed
    /// or cancelled turn as well as a completed one. If the caller's send
    /// fails, it must `apply` a `TurnFinished` itself, or the opened turn
    /// stays running and holds the rest of the queue.
    /// Test: `turn_view::tests::messages_sent_mid_turn_are_released_in_order_after_it`.
    pub fn take_next_submission(&mut self) -> Option<String> {
        if self.is_active() {
            return None;
        }
        let text = self.queue.pop_front()?;
        self.turns.push(Turn::running(Some(text.clone())));
        Some(text)
    }

    /// Fold one daemon input into the view.
    ///
    /// Why: the single reducer every surface shares (#12453 I1).
    /// What: `TurnStarted` stamps the running turn with the daemon's id and
    /// start; a new id while another turn runs closes that turn as completed
    /// and opens one. Text and tool inputs arriving with no running turn open
    /// one with no prompt (a client that attached mid-turn, or an older
    /// daemon that sends no turn start). `TurnFinished` closes the running
    /// turn and marks its unfinished calls failed; with no running turn it
    /// does nothing.
    /// Test: `turn_view::tests::fixture_stream_folds_to_ran_four_commands_one_failed`,
    /// `turn_view::tests::turn_started_carries_the_wire_turn_id_and_start`,
    /// `turn_view::tests::input_without_turn_start_opens_an_implicit_turn`,
    /// `turn_view::tests::failed_turn_marks_unfinished_calls_failed`.
    pub fn apply(&mut self, input: TurnInput) {
        match input {
            TurnInput::TurnStarted {
                turn_id,
                started_at_ms,
            } => self.start_turn(turn_id, started_at_ms),
            TurnInput::AssistantText { text } => self.running_turn().push_text(&text),
            TurnInput::ToolStarted {
                call_id,
                tool,
                args_preview,
            } => self.running_turn().start_call(ToolCall::new(
                call_id,
                tool,
                args_preview,
                ToolStatus::Running,
                None,
            )),
            TurnInput::ToolFinished {
                call_id,
                tool,
                success,
                result_preview,
            } => {
                let status = if success {
                    ToolStatus::Succeeded
                } else {
                    ToolStatus::Failed
                };
                self.running_turn().finish_call(ToolCall::new(
                    call_id,
                    tool,
                    String::new(),
                    status,
                    Some(result_preview),
                ));
            }
            TurnInput::TurnFinished { outcome } => self.finish_turn(outcome),
        }
    }

    fn start_turn(&mut self, turn_id: String, started_at_ms: i64) {
        if let Some(turn) = self.turns.last_mut().filter(|turn| turn.is_running()) {
            match turn.turn_id() {
                None => {
                    turn.set_started(turn_id, started_at_ms);
                    return;
                }
                Some(known) if known == turn_id => return,
                // The daemon runs one turn per session at a time, so a new id
                // means the previous turn ended without us seeing it.
                Some(_) => turn.finish(TurnStatus::Completed, None),
            }
        }
        let mut turn = Turn::running(None);
        turn.set_started(turn_id, started_at_ms);
        self.turns.push(turn);
    }

    fn finish_turn(&mut self, outcome: TurnOutcome) {
        let Some(turn) = self.turns.last_mut().filter(|turn| turn.is_running()) else {
            return;
        };
        match outcome {
            TurnOutcome::Completed => turn.finish(TurnStatus::Completed, None),
            TurnOutcome::Failed { reason } => turn.finish(TurnStatus::Failed, Some(reason)),
            TurnOutcome::Cancelled => turn.finish(TurnStatus::Cancelled, None),
        }
    }

    /// The running turn, opening a prompt-less one when none runs.
    fn running_turn(&mut self) -> &mut Turn {
        if !self.is_active() {
            self.turns.push(Turn::running(None));
        }
        let index = self.turns.len() - 1;
        &mut self.turns[index]
    }
}
