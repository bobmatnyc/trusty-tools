//! Live step events of one daemon turn: model calls and tool calls (#14098).
//!
//! Why: a chat client showed nothing between "sent" and the answer, because
//! the daemon's wire carried one reply line and no sign that a model call or
//! a tool call had started. The owner wants "Thinking…" when a model call
//! really starts and the tool's name while a tool runs.
//! What: [`reporting`] runs a turn with a [`Sink`] in a task-local. The model
//! wrapper ([`crate::ask::ask_timing`]) and the logged tool
//! ([`crate::ask::live_state`]) call [`open`]; the returned [`OpenStep`]
//! sends one `running` [`StepEvent`] now and one `done` or `failed` event when
//! it is finished or dropped, so a step cut off by an error still settles.
//! [`drive`] runs the turn and writes each event as one
//! `{"activity": {...}}` line before the reply line, only when the request
//! asked for it ([`super::AskRequest::progress`]). An event carries the step
//! kind, its state, a safe tool name ([`safe_tool_name`]) and milliseconds:
//! never an argument, a result, a question or model text. Outside
//! [`reporting`] nothing is sent and nothing is recorded.
//! Test: `tests::activity_tests`.

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Longest tool name an event carries; a longer one is sent as [`UNNAMED_TOOL`].
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// The name sent for a tool whose name is not a plain token.
pub const UNNAMED_TOOL: &str = "tool";

/// What a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// One model request.
    Model,
    /// One tool call.
    Tool,
}

/// Where a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// The step started.
    Running,
    /// The step ended with a result.
    Done,
    /// The step ended without one, or was cut off.
    Failed,
}

/// One step event on the wire.
///
/// What: `at_ms` is milliseconds since the turn started; `ms` is the step's
/// own duration and is set only on `done` and `failed`. `name` is set only
/// for a tool. Absent fields are omitted.
/// Test: `tests::activity_tests::an_event_line_carries_kind_state_name_and_ms_only`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEvent {
    /// What the step is.
    pub kind: StepKind,
    /// Where it is.
    pub state: StepState,
    /// The tool's safe name; `None` for a model call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Milliseconds since the turn started.
    pub at_ms: u64,
    /// The step's duration, on `done` and `failed` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

/// One activity line: `{"activity": <StepEvent>}`. A reply line has no
/// `activity` key, so a reader tells the two apart by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityLine {
    /// The event.
    pub activity: StepEvent,
}

/// `raw` without an `mcp__<server>__` prefix, when it is a plain token of
/// at most [`MAX_TOOL_NAME_LEN`] ASCII letters, digits, `_`, `-` or `.`;
/// else [`UNNAMED_TOOL`].
///
/// Why: the composed name names the MCP server, which is setup detail, and a
/// name is the only text an event carries, so it must not carry anything else.
/// Test: `tests::activity_tests::a_tool_name_loses_its_mcp_prefix_and_odd_names_are_unnamed`.
pub fn safe_tool_name(raw: &str) -> String {
    let bare = raw
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__").map(|(_, tool)| tool))
        .unwrap_or(raw);
    let plain = !bare.is_empty()
        && bare.len() <= MAX_TOOL_NAME_LEN
        && bare
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if plain {
        bare.to_string()
    } else {
        UNNAMED_TOOL.to_string()
    }
}

/// Where one turn's events go, and when the turn started.
#[derive(Debug)]
pub struct Sink {
    tx: UnboundedSender<StepEvent>,
    started: Instant,
}

impl Sink {
    /// A sink started now, and the receiver of its events.
    pub fn channel() -> (Arc<Self>, UnboundedReceiver<StepEvent>) {
        let (tx, rx) = unbounded_channel();
        let sink = Arc::new(Self {
            tx,
            started: Instant::now(),
        });
        (sink, rx)
    }

    /// Send one event; a receiver already gone is not an error.
    fn send(&self, kind: StepKind, state: StepState, name: Option<&str>, ms: Option<u64>) {
        let at_ms = millis(self.started.elapsed());
        let _ = self.tx.send(StepEvent {
            kind,
            state,
            name: name.map(str::to_string),
            at_ms,
            ms,
        });
    }
}

/// Whole milliseconds of `d`, saturating.
fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

tokio::task_local! {
    // #14098: the sink of the daemon turn this task runs.
    static SINK: Arc<Sink>;
}

/// Run `work` with `sink` as the turn's sink; `None` runs it unchanged.
/// Test: `tests::activity_tests::a_progress_turn_writes_model_and_tool_events_in_order`.
pub async fn reporting<F: Future>(sink: Option<Arc<Sink>>, work: F) -> F::Output {
    match sink {
        Some(sink) => SINK.scope(sink, work).await,
        None => work.await,
    }
}

/// The current turn's sink, if it reports.
pub fn current() -> Option<Arc<Sink>> {
    SINK.try_with(Arc::clone).ok()
}

/// A started step; [`OpenStep::finish`] or a drop settles it.
#[derive(Debug)]
pub struct OpenStep {
    sink: Arc<Sink>,
    kind: StepKind,
    name: Option<String>,
    started: Instant,
    settled: bool,
}

impl OpenStep {
    /// Settle the step as `done` when `ok`, else `failed`.
    pub fn finish(mut self, ok: bool) {
        self.settle(if ok {
            StepState::Done
        } else {
            StepState::Failed
        });
    }

    fn settle(&mut self, state: StepState) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        let ms = millis(self.started.elapsed());
        self.sink
            .send(self.kind, state, self.name.as_deref(), Some(ms));
    }
}

impl Drop for OpenStep {
    fn drop(&mut self) {
        // #14098: a step cut off (an error, a dropped future) still settles.
        self.settle(StepState::Failed);
    }
}

/// Start a `kind` step on `sink`; a tool's `raw_name` goes through
/// [`safe_tool_name`]. `None` when there is no sink.
/// Test: `tests::activity_tests::a_dropped_step_settles_as_failed`.
pub fn open_on(
    sink: Option<Arc<Sink>>,
    kind: StepKind,
    raw_name: Option<&str>,
) -> Option<OpenStep> {
    let sink = sink?;
    let name = raw_name.map(safe_tool_name);
    sink.send(kind, StepState::Running, name.as_deref(), None);
    Some(OpenStep {
        sink,
        kind,
        name,
        started: Instant::now(),
        settled: false,
    })
}

/// [`open_on`] the current turn's sink.
pub fn open(kind: StepKind, raw_name: Option<&str>) -> Option<OpenStep> {
    open_on(current(), kind, raw_name)
}

/// Run `work` until it ends or `gone` resolves, writing each event from
/// `events` to `write` as one [`ActivityLine`] while it runs.
///
/// What: with `events` `None` this is the plain race of the two, so a turn
/// that did not ask for progress writes exactly what it wrote before. Events
/// sent before `work` ends are all written before this returns, so they
/// precede the reply line. A failed write is ignored: the read side sees the
/// client leave. `None` means `gone` won.
/// Test: `tests::activity_tests::a_progress_turn_writes_model_and_tool_events_in_order`,
/// `tests::activity_tests::a_turn_without_progress_writes_only_its_reply_line`.
pub async fn drive<F: Future + Unpin>(
    work: &mut F,
    gone: impl Future<Output = ()>,
    write: &mut OwnedWriteHalf,
    events: Option<UnboundedReceiver<StepEvent>>,
) -> Option<F::Output> {
    let Some(mut events) = events else {
        return tokio::select! {
            result = work => Some(result),
            () = gone => None,
        };
    };
    tokio::pin!(gone);
    loop {
        tokio::select! {
            biased;
            Some(event) = events.recv() => write_event(write, event).await,
            result = &mut *work => {
                while let Ok(event) = events.try_recv() {
                    write_event(write, event).await;
                }
                return Some(result);
            }
            () = &mut gone => return None,
        }
    }
}

/// Write `event` as one [`ActivityLine`].
async fn write_event(write: &mut OwnedWriteHalf, event: StepEvent) {
    let Ok(mut line) = serde_json::to_string(&ActivityLine { activity: event }) else {
        return;
    };
    line.push('\n');
    if let Err(e) = write.write_all(line.as_bytes()).await {
        tracing::debug!(error = %e, "ask daemon: activity line not written");
    }
}
