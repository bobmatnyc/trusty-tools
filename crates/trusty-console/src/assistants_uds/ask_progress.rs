//! The opt-in live step stream of `POST /api/console/assistants/{id}/ask`
//! (#14098).
//!
//! Why: the chat clients showed no sign of work before the answer. The ask
//! daemon now sends model and tool step lines to a request that asks for them
//! (`trusty-assistants/src/ask/daemon/activity.rs`); the console is the hop
//! between the daemon and the chat server, so it must pass them on, and only
//! to a caller that asked.
//! What: [`wanted`] reads the `X-TA-Progress: 1` request header. Without it the
//! route answers one JSON body exactly as before. With it, [`streamed`]
//! answers `200` `application/x-ndjson`: one `{"activity": <StepEvent>}` line
//! per daemon step line, re-encoded from the typed mirror so only kind, state,
//! a checked name and milliseconds pass, then one final
//! `{"status": <code>, "body": <the plain route's body>}` line. A step still
//! open when the ask ends is settled first ([`OpenSteps`]): `done` after an
//! answer, `failed` after any failure. A caller that leaves drops the daemon
//! connection, which the daemon reads as a hang-up and cancels the ask.
//! Test: `ask_progress_tests.rs` beside this file.

use std::path::PathBuf;
use std::time::Instant;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::info;

use super::ask::{Answered, AskFailure, AskLimits, ask_socket_with_surface};
use super::owner_origin::AskIdentity;
use super::{AskKind, FilesSession, InstanceId};

/// The request header that asks for the step stream.
pub const PROGRESS_HEADER: &str = "x-ta-progress";

/// The content type of the step stream.
pub const NDJSON: &str = "application/x-ndjson";

/// Longest tool name passed on; a mirror of the daemon's `MAX_TOOL_NAME_LEN`.
/// Test: `ask_progress_tests::the_mirrored_event_matches_the_daemon_source`.
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Whether `headers` ask for the step stream: `X-TA-Progress` is exactly `1`.
/// Test: `ask_progress_tests::only_the_header_value_1_asks_for_the_stream`.
pub fn wanted(headers: &HeaderMap) -> bool {
    headers
        .get(PROGRESS_HEADER)
        .is_some_and(|v| v.as_bytes() == b"1")
}

/// What a step is; a mirror of the daemon's `StepKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// One model request.
    Model,
    /// One tool call.
    Tool,
}

/// Where a step is; a mirror of the daemon's `StepState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Started.
    Running,
    /// Ended with a result.
    Done,
    /// Ended without one.
    Failed,
}

/// One step event; a mirror of the daemon's `StepEvent`. Unknown fields are
/// dropped by the re-encode, so nothing the console does not know passes.
/// Test: `ask_progress_tests::the_mirrored_event_matches_the_daemon_source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEvent {
    pub(crate) kind: StepKind,
    pub state: StepState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

/// Where the exchange hands each step event.
pub type ActivityTx = UnboundedSender<StepEvent>;

/// `Some(event)` when `line` is a daemon activity line with a valid event,
/// `Some(None)` when it is an activity line that is not valid (dropped), and
/// `None` when it is any other line (the reply).
/// Test: `ask_progress_tests::an_activity_line_is_checked_and_a_reply_line_is_not_one`.
pub fn activity_of(line: &[u8]) -> Option<Option<StepEvent>> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let activity = value.get("activity")?;
    let event: Option<StepEvent> = serde_json::from_value(activity.clone()).ok();
    Some(event.filter(name_is_plain))
}

/// Whether `event`'s name, if any, is a plain token: the daemon's rule, again.
fn name_is_plain(event: &StepEvent) -> bool {
    event.name.as_deref().is_none_or(|n| {
        !n.is_empty()
            && n.len() <= MAX_TOOL_NAME_LEN
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}

/// The steps started and not yet ended, in start order.
///
/// Why: #14098 — every open step settles on answer, stop, failure and lost
/// connection, so no client is left showing a step that ended.
/// Test: `ask_with_progress_settles_the_open_step_when_the_daemon_hangs_up` (`tests/assistants_ask.rs`).
#[derive(Debug, Default)]
pub struct OpenSteps(Vec<StepEvent>);

impl OpenSteps {
    /// Track `event`: a start opens a step, an end closes the oldest match.
    pub fn track(&mut self, event: &StepEvent) {
        if event.state == StepState::Running {
            self.0.push(event.clone());
        } else if let Some(i) = self
            .0
            .iter()
            .position(|o| o.kind == event.kind && o.name == event.name)
        {
            self.0.remove(i);
        }
    }

    /// An end event for every open step, in start order, as `state`.
    pub fn settle(&mut self, state: StepState) -> Vec<StepEvent> {
        self.0
            .drain(..)
            .map(|open| StepEvent {
                state,
                ms: None,
                ..open
            })
            .collect()
    }
}

/// One dial of the daemon, with everything it needs owned.
///
/// Why: the plain route awaits it in place; the stream runs it in a task.
pub(crate) struct AskCall {
    pub(crate) socket: PathBuf,
    pub(crate) question: String,
    pub(crate) files_session: Option<FilesSession>,
    pub(crate) thread_key: Option<String>,
    pub(crate) client_surface: Option<String>,
    pub(crate) reply_feedback: Vec<(String, bool)>,
    pub(crate) kind: Option<AskKind>,
    /// #14330: the message's upload names.
    pub(crate) attachments: Vec<String>,
    pub(crate) identity: AskIdentity,
    /// #14811: how the caller marked the turn, typed or spoken; `None` is no mark.
    pub(crate) input: Option<super::TurnInput>,
    pub(crate) limits: AskLimits,
}

impl AskCall {
    /// Ask once; with `activity`, the request asks for step lines too.
    pub(crate) async fn run(&self, activity: Option<&ActivityTx>) -> Result<Answered, AskFailure> {
        ask_socket_with_surface(
            &self.socket,
            &self.question,
            self.files_session.as_ref(),
            self.thread_key.as_deref(),
            self.client_surface.as_deref(),
            self.reply_feedback.clone(),
            self.kind,
            self.attachments.clone(),
            self.identity,
            self.input,
            self.limits,
            activity,
        )
        .await
    }
}

/// The plain route's status, log outcome and body for one ask's `result`.
///
/// What: an answer is `200 {"instance","answer","files","owner"}` plus
/// `drafts` when there are some (#13525, #13193); a failure is
/// [`super::ask_route::failure_response`].
/// Test: `ask_passes_the_engines_drafts_through_unchanged` (`tests/assistants_ask.rs`).
pub fn reply_body(
    id: &InstanceId,
    owner: bool,
    result: Result<Answered, AskFailure>,
) -> (StatusCode, &'static str, Value) {
    match result {
        Ok(answered) => {
            let mut body = json!({
                "instance": id, "answer": answered.answer, "files": answered.files, "owner": owner
            });
            // #13525: the reply drafts pass through unchanged; none, no key.
            if !answered.drafts.is_empty() {
                body["drafts"] = json!(answered.drafts);
            }
            (StatusCode::OK, "answer", body)
        }
        Err(failure) => super::ask_route::failure_response(id, &failure),
    }
}

/// `200` `application/x-ndjson`: the ask's step lines, then its final line.
///
/// What: `call` runs in a task holding `permit`, so the ask pool stays bounded
/// for the whole stream. The task ends when the ask ends or the caller leaves;
/// either way it logs one `assistants: ask stream ended` line with the
/// instance, the outcome and the duration, never the question or the answer.
/// Test: `ask_with_progress_streams_checked_steps_then_one_final_line` (`tests/assistants_ask.rs`),
/// `ask_with_progress_settles_the_open_step_when_the_daemon_hangs_up` (`tests/assistants_ask.rs`).
pub(crate) fn streamed(
    id: InstanceId,
    owner: bool,
    permit: OwnedSemaphorePermit,
    call: AskCall,
) -> Response {
    let (lines_tx, lines_rx) = unbounded_channel::<String>();
    tokio::spawn(async move {
        let _permit = permit;
        let started = Instant::now();
        let outcome = run_stream(&id, owner, &call, &lines_tx).await;
        info!(
            instance = id.as_str(),
            outcome,
            duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "assistants: ask stream ended"
        );
    });
    let body = Body::from_stream(futures_util::stream::unfold(lines_rx, next_line));
    ([(header::CONTENT_TYPE, NDJSON)], body).into_response()
}

/// The next queued line of the stream, as body bytes.
async fn next_line(
    mut rx: UnboundedReceiver<String>,
) -> Option<(
    Result<String, std::convert::Infallible>,
    UnboundedReceiver<String>,
)> {
    rx.recv().await.map(|line| (Ok(line), rx))
}

/// Run `call`, queueing each step and the final line on `out`; the log outcome.
async fn run_stream(
    id: &InstanceId,
    owner: bool,
    call: &AskCall,
    out: &UnboundedSender<String>,
) -> &'static str {
    let (events_tx, mut events_rx) = unbounded_channel::<StepEvent>();
    let mut open = OpenSteps::default();
    let ask = call.run(Some(&events_tx));
    tokio::pin!(ask);
    let result = loop {
        tokio::select! {
            biased;
            Some(event) = events_rx.recv() => {
                open.track(&event);
                send_line(out, &json!({ "activity": event }));
            }
            result = &mut ask => break result,
            // #14098: the caller left; dropping `ask` hangs up on the daemon.
            () = out.closed() => return "client_gone",
        }
    };
    while let Ok(event) = events_rx.try_recv() {
        open.track(&event);
        send_line(out, &json!({ "activity": event }));
    }
    let settle_as = if result.is_ok() {
        StepState::Done
    } else {
        StepState::Failed
    };
    for event in open.settle(settle_as) {
        send_line(out, &json!({ "activity": event }));
    }
    let (status, outcome, body) = reply_body(id, owner, result);
    send_line(out, &json!({ "status": status.as_u16(), "body": body }));
    outcome
}

/// Queue `value` as one line; a caller already gone is not an error.
fn send_line(out: &UnboundedSender<String>, value: &Value) {
    let _ = out.send(format!("{value}\n"));
}
