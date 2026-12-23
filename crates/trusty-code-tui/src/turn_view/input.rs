//! The daemon-side inputs the turn view-model folds (#12453 I1).
//!
//! Why: the view-model must not know any product's wire types, so each
//! product's adapter translates its own events into this enum.
//! What: [`TurnInput`] (one observed fact about the current turn) and
//! [`TurnOutcome`] (how a turn ended). Both serialize with a `type` tag so a
//! fixture stream can be written as JSON.
//! Test: `turn_view::tests::fixture_stream_folds_to_ran_four_commands_one_failed`.

use serde::{Deserialize, Serialize};

/// One fact a product adapter reports about the turn in progress.
///
/// Why: tcode, ta and a web view all feed the same reducer; this enum is the
/// only vocabulary they share (#12453 I1).
/// What: `TurnStarted` carries the daemon's turn id and start time in Unix
/// milliseconds. `AssistantText` appends text. `ToolStarted`/`ToolFinished`
/// are paired by `call_id`. `TurnFinished` closes the turn.
/// Test: `turn_view::tests::fixture_stream_folds_to_ran_four_commands_one_failed`,
/// `turn_view::tests::turn_started_carries_the_wire_turn_id_and_start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnInput {
    /// The daemon began a turn.
    TurnStarted {
        /// Opaque id, unique within the session.
        turn_id: String,
        /// Turn start, Unix epoch milliseconds (UTC).
        started_at_ms: i64,
    },
    /// Assistant text; consecutive chunks join into one text item.
    AssistantText {
        /// The text to append.
        text: String,
    },
    /// A tool call began.
    ToolStarted {
        /// Correlates the call with its `ToolFinished`.
        call_id: String,
        /// The tool's name (`bash`, `read_file`, ...).
        tool: String,
        /// A short preview of the arguments.
        #[serde(default)]
        args_preview: String,
    },
    /// A tool call ended; `success: false` marks it failed.
    ToolFinished {
        /// Correlates the call with its `ToolStarted`.
        call_id: String,
        /// The tool's name, used when the start was never seen.
        tool: String,
        /// Whether the tool reported success.
        success: bool,
        /// A short preview of the result or error text.
        #[serde(default)]
        result_preview: String,
    },
    /// The daemon ended the turn.
    TurnFinished {
        /// How the turn ended.
        outcome: TurnOutcome,
    },
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnOutcome {
    /// The run finished normally.
    Completed,
    /// The run ended in an error; `reason` is shown to the reader.
    Failed {
        /// Why the run failed.
        reason: String,
    },
    /// The run was cancelled.
    Cancelled,
}
