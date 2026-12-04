//! The serializable state of one turn and its folded tool calls (#12453 I1).
//!
//! Why: the terminal UI, the web chat view and `ta tui` render the same
//! turn; one set of types with one JSON shape keeps them in step.
//! What: [`Turn`], [`TurnStatus`], [`TurnItem`], [`ToolGroup`], [`ToolCall`]
//! and [`ToolStatus`]. Fields are private and read through getters, because
//! a [`ToolGroup`]'s summary is derived from its calls and must not drift.
//! The JSON shape is documented on [`TurnView`](super::TurnView).
//! Test: `turn_view::tests::state_json_shape_matches_golden`.

use serde::{Deserialize, Serialize};

/// Where a turn is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    /// The turn is in progress; new messages queue behind it.
    Running,
    /// The run finished normally.
    Completed,
    /// The run ended in an error.
    Failed,
    /// The run was cancelled.
    Cancelled,
}

/// One user turn: the prompt and what the assistant did in reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    turn_id: Option<String>,
    started_at_ms: Option<i64>,
    prompt: Option<String>,
    status: TurnStatus,
    error: Option<String>,
    items: Vec<TurnItem>,
}

impl Turn {
    /// A running turn; `prompt` is `None` for a turn this client did not send.
    pub(super) fn running(prompt: Option<String>) -> Self {
        Self {
            turn_id: None,
            started_at_ms: None,
            prompt,
            status: TurnStatus::Running,
            error: None,
            items: Vec::new(),
        }
    }

    /// The daemon's turn id, once a `TurnStarted` input carried it.
    pub fn turn_id(&self) -> Option<&str> {
        self.turn_id.as_deref()
    }

    /// The daemon's turn start in Unix milliseconds, once known.
    pub fn started_at_ms(&self) -> Option<i64> {
        self.started_at_ms
    }

    /// The user message that opened the turn, when this client sent it.
    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    /// The turn's lifecycle status.
    pub fn status(&self) -> TurnStatus {
        self.status
    }

    /// The failure reason for a [`TurnStatus::Failed`] turn.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The turn's text and tool-group items, in arrival order.
    pub fn items(&self) -> &[TurnItem] {
        &self.items
    }

    /// Every tool group in the turn, in arrival order.
    pub fn tool_groups(&self) -> impl Iterator<Item = &ToolGroup> {
        self.items.iter().filter_map(|item| match item {
            TurnItem::Tools(group) => Some(group),
            TurnItem::Text { .. } => None,
        })
    }

    pub(super) fn is_running(&self) -> bool {
        self.status == TurnStatus::Running
    }

    pub(super) fn set_started(&mut self, turn_id: String, started_at_ms: i64) {
        self.turn_id = Some(turn_id);
        self.started_at_ms = Some(started_at_ms);
    }

    pub(super) fn finish(&mut self, status: TurnStatus, error: Option<String>) {
        self.status = status;
        self.error = error;
        for item in &mut self.items {
            if let TurnItem::Tools(group) = item {
                group.interrupt_running();
            }
        }
    }

    pub(super) fn push_text(&mut self, text: &str) {
        if let Some(TurnItem::Text { text: last }) = self.items.last_mut() {
            last.push_str(text);
            return;
        }
        self.items.push(TurnItem::Text {
            text: text.to_string(),
        });
    }

    /// Add `call` to the trailing tool group; text or nothing before it opens
    /// a new group.
    fn push_to_trailing_group(&mut self, call: ToolCall) {
        if let Some(TurnItem::Tools(group)) = self.items.last_mut() {
            group.push(call);
            return;
        }
        let mut group = ToolGroup::default();
        group.push(call);
        self.items.push(TurnItem::Tools(group));
    }

    fn call_mut(&mut self, call_id: &str) -> Option<&mut ToolGroup> {
        self.items.iter_mut().rev().find_map(|item| match item {
            TurnItem::Tools(group) if group.contains(call_id) => Some(group),
            _ => None,
        })
    }

    pub(super) fn start_call(&mut self, call: ToolCall) {
        if self.call_mut(&call.call_id).is_some() {
            return; // a replayed start for a known call
        }
        self.push_to_trailing_group(call);
    }

    pub(super) fn finish_call(&mut self, call: ToolCall) {
        match self.call_mut(&call.call_id) {
            Some(group) => group.complete(call),
            None => self.push_to_trailing_group(call),
        }
    }
}

/// One rendered item of a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnItem {
    /// Assistant text.
    Text {
        /// The joined text chunks.
        text: String,
    },
    /// A run of consecutive tool calls, folded to one summary line.
    Tools(ToolGroup),
}

/// Whether a tool call is still running, succeeded or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Started, no result yet.
    Running,
    /// Finished and reported success.
    Succeeded,
    /// Reported failure, or never finished before its turn ended.
    Failed,
}

/// One tool call inside a [`ToolGroup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    call_id: String,
    tool: String,
    args_preview: String,
    status: ToolStatus,
    result_preview: Option<String>,
}

impl ToolCall {
    pub(super) fn new(
        call_id: String,
        tool: String,
        args_preview: String,
        status: ToolStatus,
        result_preview: Option<String>,
    ) -> Self {
        Self {
            call_id,
            tool,
            args_preview,
            status,
            result_preview,
        }
    }

    /// The call id that pairs the start with the finish.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// The tool's name.
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// A short preview of the arguments; empty when the start was not seen.
    pub fn args_preview(&self) -> &str {
        &self.args_preview
    }

    /// The call's status.
    pub fn status(&self) -> ToolStatus {
        self.status
    }

    /// A short preview of the result, once the call finished.
    pub fn result_preview(&self) -> Option<&str> {
        self.result_preview.as_deref()
    }
}

/// Consecutive tool calls folded to one line: "Ran 4 commands (1 failed)".
///
/// Why: a turn that runs many commands buries its text under one card per
/// call; one summary line per run of calls keeps the reply readable, and the
/// failed calls stay named so the reader can open them (#12453 I1).
/// What: `summary` and `failed` are recomputed on every change to `calls`.
/// Test: `turn_view::tests::fixture_stream_folds_to_ran_four_commands_one_failed`,
/// `turn_view::tests::summary_text_covers_singular_running_and_clean_runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGroup {
    summary: String,
    failed: usize,
    calls: Vec<ToolCall>,
}

impl ToolGroup {
    /// The one-line summary, e.g. `Ran 4 commands (1 failed)`.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Every call in the group, in start order.
    pub fn calls(&self) -> &[ToolCall] {
        &self.calls
    }

    /// The calls whose status is [`ToolStatus::Failed`], by name and id.
    pub fn failed_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.calls
            .iter()
            .filter(|call| call.status == ToolStatus::Failed)
    }

    fn contains(&self, call_id: &str) -> bool {
        self.calls.iter().any(|call| call.call_id == call_id)
    }

    fn push(&mut self, call: ToolCall) {
        self.calls.push(call);
        self.refresh();
    }

    fn complete(&mut self, finished: ToolCall) {
        if let Some(call) = self
            .calls
            .iter_mut()
            .find(|call| call.call_id == finished.call_id)
        {
            call.status = finished.status;
            call.result_preview = finished.result_preview;
        }
        self.refresh();
    }

    fn interrupt_running(&mut self) {
        for call in &mut self.calls {
            if call.status == ToolStatus::Running {
                call.status = ToolStatus::Failed;
            }
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        self.failed = self.failed_calls().count();
        let running = self
            .calls
            .iter()
            .any(|call| call.status == ToolStatus::Running);
        self.summary = summary_text(self.calls.len(), self.failed, running);
    }
}

/// `Ran N commands (M failed)`, `Running N commands` while any call runs.
pub(super) fn summary_text(total: usize, failed: usize, running: bool) -> String {
    let verb = if running { "Running" } else { "Ran" };
    let noun = if total == 1 { "command" } else { "commands" };
    if failed == 0 {
        format!("{verb} {total} {noun}")
    } else {
        format!("{verb} {total} {noun} ({failed} failed)")
    }
}
