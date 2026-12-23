//! Translating tcode's `session.events` envelopes into
//! [`trusty_code_tui::turn_view`] inputs (#12453 I1).
//!
//! Why: the turn view-model knows no tcode type, so tcode supplies the
//! mapping from its wire events, the same way `session_events.rs` maps them
//! to `ReplEvent`s for the current REPL.
//! What: [`TurnViewAdapter`], which remembers the last turn id it reported
//! so the envelope `turn` stamp yields one `TurnStarted` per turn.
//! Test: `turn_view_adapter_tests::*` (sibling file).

use trusty_code_tui::turn_view::{TurnInput, TurnOutcome};

use crate::events::{Event, SessionEventEnvelope};

/// Maps one session's envelopes to turn view-model inputs, in order.
///
/// Why: the turn start travels as a stamp on every in-run envelope
/// (`SessionEventEnvelope::turn`); the view wants it once, before the
/// turn's first event.
/// What: `translate` emits `TurnStarted` when the stamp names a turn not yet
/// reported, then the event's own input: text events become
/// `AssistantText`, tool events `ToolStarted`/`ToolFinished` (a
/// `ToolError` is a failed finish), and `SessionDone` becomes `TurnFinished`
/// (`finished` and `turn_cap_exceeded` completed, `cancelled` cancelled,
/// any other status failed). Every other event yields nothing. An unstamped
/// envelope (an older daemon) still maps its event; the view then opens an
/// implicit turn. The `SessionDone` that `land_dead_run` writes for a
/// crashed run is unstamped too (the slot is released first), and still
/// closes the running turn.
///
/// Replay: an envelope whose `seq` is at or below the last one translated
/// yields nothing, so a re-attach that replays the ring buffer cannot
/// reopen or duplicate a turn. One adapter serves one session's stream; a
/// stream whose `seq` restarts (a new daemon) needs a new adapter.
/// Test: `turn_view_adapter_tests::wire_stream_folds_to_ran_four_commands_one_failed`,
/// `turn_view_adapter_tests::unstamped_envelopes_from_an_older_daemon_still_fold`,
/// `turn_view_adapter_tests::session_done_status_maps_to_turn_outcome`,
/// `turn_view_adapter_tests::replayed_envelopes_yield_nothing`.
#[derive(Debug, Default)]
pub struct TurnViewAdapter {
    reported_turn: Option<String>,
    // #12453 (I1): the replay guard — the highest `seq` translated so far.
    last_seq: Option<u64>,
}

impl TurnViewAdapter {
    /// An adapter that has reported no turn yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The turn view-model inputs for one envelope, in apply order.
    pub fn translate(&mut self, envelope: &SessionEventEnvelope) -> Vec<TurnInput> {
        // #12453 (I1): a replayed envelope was already translated.
        if self.last_seq.is_some_and(|last| envelope.seq <= last) {
            return Vec::new();
        }
        self.last_seq = Some(envelope.seq);
        let mut inputs = Vec::new();
        if let Some(stamp) = &envelope.turn
            && self.reported_turn.as_deref() != Some(stamp.turn_id.as_str())
        {
            self.reported_turn = Some(stamp.turn_id.clone());
            inputs.push(TurnInput::TurnStarted {
                turn_id: stamp.turn_id.clone(),
                started_at_ms: stamp.started_at.timestamp_millis(),
            });
        }
        inputs.extend(event_input(&envelope.event));
        inputs
    }
}

fn event_input(event: &Event) -> Option<TurnInput> {
    let input = match event {
        Event::Message { text, .. }
        | Event::AgentMessage { text, .. }
        | Event::PmThinking { text, .. } => TurnInput::AssistantText { text: text.clone() },
        Event::AgentMessageDelta { delta, .. } => TurnInput::AssistantText {
            text: delta.clone(),
        },
        Event::ToolStarted {
            tool,
            call_id,
            args_preview,
            ..
        } => TurnInput::ToolStarted {
            call_id: call_id.clone(),
            tool: tool.clone(),
            args_preview: args_preview.clone(),
        },
        Event::ToolFinished {
            tool,
            call_id,
            success,
            result_preview,
            ..
        } => TurnInput::ToolFinished {
            call_id: call_id.clone(),
            tool: tool.clone(),
            success: *success,
            result_preview: result_preview.clone(),
        },
        Event::ToolError {
            tool,
            call_id,
            error,
            ..
        } => TurnInput::ToolFinished {
            call_id: call_id.clone(),
            tool: tool.clone(),
            success: false,
            result_preview: error.clone(),
        },
        Event::SessionDone { status, .. } => TurnInput::TurnFinished {
            outcome: match status.as_str() {
                // #12453 (I1): a turn cap is resumable, not a failure (#3888).
                "finished" | "turn_cap_exceeded" => TurnOutcome::Completed,
                "cancelled" => TurnOutcome::Cancelled,
                other => TurnOutcome::Failed {
                    reason: format!("the run ended with status `{other}`"),
                },
            },
        },
        _ => return None,
    };
    Some(input)
}

#[cfg(test)]
#[path = "turn_view_adapter_tests.rs"]
mod turn_view_adapter_tests;
