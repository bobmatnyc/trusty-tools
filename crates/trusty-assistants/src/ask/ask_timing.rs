//! Timing spans on the ask path, for cold-start measurement (#12453 M48).
//!
//! Why: a cold first answer takes about 6 s longer than a warm one, and no
//! log line splits the time between the MCP load and the `ask: tool calls=`
//! end line. These lines split it, so a warm-up can be designed from data.
//! What: [`AskClock`] starts at the `ask: instance=` line and logs one
//! [`timing_line`] per phase, at info, in the log the ask daemon already
//! writes. [`wrap`] puts a [`TimedAdapter`] around the ask's adapter, which
//! marks `request_sent`, `first_byte` and `first_token` for each model
//! request, and logs its [`offered_tools_line`] (#12798). Timing never
//! changes an ask's result and has no error path. #13441: an ask run inside
//! [`recording_first_model_event`] also stores its first model event there,
//! for the daemon's one per-turn timing line. #14098: each model request
//! is also one model step of the daemon turn's live activity
//! ([`super::daemon::activity`]), opened as it is handed to the provider.
//! Test: `tests::ask_timing_tests`, `daemon::tests::activity_tests`.

use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use async_trait::async_trait;
use futures::StreamExt as _;
use serde_json::Value;
use trusty_code::llm::{
    ChatRequest, ChatResponse, ChatStream, ChatStreamEvent, InferenceAdapter, InferenceError,
};
use trusty_common::inference::{ProviderCapabilities, ToolChoice};

use super::daemon::activity::{self, Sink, StepKind};
use crate::assistants::AssistantInstanceId;

/// Phase: the pre-model memory read (turn log or thread history) begins.
pub const PHASE_MEMORY_RECALL_START: &str = "memory_recall_start";
/// Phase: the pre-model memory read is done; carries `took_ms`.
pub const PHASE_MEMORY_RECALL_DONE: &str = "memory_recall_done";
/// Phase: a model request is handed to the provider adapter.
pub const PHASE_REQUEST_SENT: &str = "request_sent";
/// Phase: the provider's first response bytes are in hand.
pub const PHASE_FIRST_BYTE: &str = "first_byte";
/// Phase: the first text or tool-call token is in hand.
pub const PHASE_FIRST_TOKEN: &str = "first_token";

/// One timing line: `ask timing: instance=<id> phase=<name> ms=<n>[ <extra>]`.
///
/// Why: one grep-able shape for every phase, so old and new logs line up.
/// Test: `tests::ask_timing_tests::the_timing_line_has_one_grepable_shape`.
pub fn timing_line(instance: &str, phase: &str, ms: u128, extra: &str) -> String {
    if extra.is_empty() {
        format!("ask timing: instance={instance} phase={phase} ms={ms}")
    } else {
        format!("ask timing: instance={instance} phase={phase} ms={ms} {extra}")
    }
}

/// One offered-tools line:
/// `ask tools: instance=<id> request=<n> offered=<count> names=<a,b,...>`.
///
/// Why: #12798, a request's tool list was not logged, so "the model ignored
/// an offered tool" could not be told from "the tool never reached the wire".
/// What: the count and the sorted, comma-joined tool names of `request`, as
/// handed to the provider adapter. Names only: no description, schema or
/// argument. A request with no tools reads `offered=0 names=`.
/// Test: `tests::ask_timing_tests::each_request_logs_the_offered_tool_names_only`.
pub fn offered_tools_line(instance: &str, index: u32, request: &ChatRequest) -> String {
    let mut names: Vec<&str> = request
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.as_str())
        .collect();
    names.sort_unstable();
    format!(
        "ask tools: instance={instance} request={index} offered={} names={}",
        names.len(),
        names.join(",")
    )
}

tokio::task_local! {
    // #13441: the slot an ask's first model event is stored in.
    static FIRST_MODEL_EVENT: Arc<FirstModelEvent>;
}

/// The instant of a turn's first model event; empty until one happens.
///
/// Why: #13441 — the daemon's per-turn timing line needs the first model
/// event, which only the adapter wrapper sees, deep inside the ask.
/// What: the first mark wins; later marks change
/// nothing. A turn with no model response leaves it empty, so the stage is
/// absent, never 0.
/// Test: `daemon::tests::turn_timing_tests::one_turn_writes_one_ordered_timing_line_with_no_text`.
#[derive(Debug, Default)]
pub struct FirstModelEvent(OnceLock<Instant>);

impl FirstModelEvent {
    /// When the first model event happened; `None` when none has.
    pub fn at(&self) -> Option<Instant> {
        self.0.get().copied()
    }

    /// Store now as the first model event, unless one is stored already.
    fn mark(&self) {
        let _ = self.0.set(Instant::now());
    }
}

/// Run `work` so each [`AskClock`] started in it stores its first model event
/// in `slot`.
///
/// Why: #13441 — the engine's signature and the provider boundary stay as
/// they are; the slot reaches the clock through a task-local, as the ask
/// turn does ([`super::owner_turns::in_turn`]).
/// What: a clock captures the slot when it starts, so a later spawn does not
/// lose it. Outside this scope a clock records nothing.
/// Test: `daemon::tests::turn_timing_tests::one_turn_writes_one_ordered_timing_line_with_no_text`.
pub fn recording_first_model_event<F: Future>(
    slot: Arc<FirstModelEvent>,
    work: F,
) -> impl Future<Output = F::Output> {
    FIRST_MODEL_EVENT.scope(slot, work)
}

/// The clock of one ask, started at its `ask: instance=` line.
///
/// Why: every phase is measured from the same start, so the lines of one ask
/// add up to its wall time.
/// What: holds the instance id, the start instant and the next model-request
/// index. [`AskClock::mark`] logs one [`timing_line`]; it cannot fail.
/// Test: `tests::ask_timing_tests::a_mocked_ask_logs_each_phase_in_order`.
#[derive(Debug)]
pub struct AskClock {
    instance: String,
    started: Instant,
    next_request: AtomicU32,
    /// #13441: where the first model event goes; `None` outside the daemon.
    first_model: Option<Arc<FirstModelEvent>>,
    /// #14098: the turn's live activity sink; `None` when no client asked.
    activity: Option<Arc<Sink>>,
}

impl AskClock {
    /// A clock for `instance`, started now.
    pub fn start(instance: &AssistantInstanceId) -> Arc<Self> {
        Arc::new(Self {
            instance: instance.to_string(),
            started: Instant::now(),
            next_request: AtomicU32::new(0),
            first_model: FIRST_MODEL_EVENT.try_with(Arc::clone).ok(),
            activity: activity::current(),
        })
    }

    /// #13441: store now as the turn's first model event, if one is recorded.
    fn model_event(&self) {
        if let Some(slot) = &self.first_model {
            slot.mark();
        }
    }

    /// Milliseconds since the ask started.
    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }

    /// Log `phase` at the current elapsed time, with `extra` fields appended.
    pub fn mark(&self, phase: &str, extra: &str) {
        let line = timing_line(&self.instance, phase, self.elapsed_ms(), extra);
        tracing::info!("{line}");
    }

    /// Claim the index of the next model request of this ask (0-based).
    fn claim_request(&self) -> u32 {
        self.next_request.fetch_add(1, Ordering::Relaxed)
    }

    /// Log the [`offered_tools_line`] of request `index`, at info.
    fn offered(&self, index: u32, request: &ChatRequest) {
        let line = offered_tools_line(&self.instance, index, request);
        tracing::info!("{line}");
    }
}

/// `inner` wrapped so each model request logs its timing phases on `clock`.
///
/// Why: the request, first-byte and first-token times live inside the
/// adapter call; a wrapper reads them without touching trusty-code.
/// Test: `tests::ask_timing_tests::a_mocked_ask_logs_each_phase_in_order`,
/// `tests::ask_timing_tests::a_streamed_request_marks_first_byte_then_first_token`.
pub fn wrap(inner: Arc<dyn InferenceAdapter>, clock: Arc<AskClock>) -> Arc<dyn InferenceAdapter> {
    Arc::new(TimedAdapter { inner, clock })
}

/// An adapter that forwards every call and marks the timing phases.
///
/// What: `chat` is non-streaming, so its whole response arrives at once:
/// `first_byte` and `first_token` are both marked when it returns, and the
/// `first_token` line says `mode=non_streaming same_as=first_byte`.
/// `chat_stream` marks `first_byte` when the stream handle returns and
/// `first_token` at the first non-empty text delta or tool-call fragment.
/// A failed request marks nothing after `request_sent`.
struct TimedAdapter {
    inner: Arc<dyn InferenceAdapter>,
    clock: Arc<AskClock>,
}

#[async_trait]
impl InferenceAdapter for TimedAdapter {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        self.inner.capabilities()
    }

    fn capabilities_for(&self, model: &str) -> &ProviderCapabilities {
        self.inner.capabilities_for(model)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let index = self.clock.claim_request();
        // #12798: the tool names this request hands the provider adapter.
        self.clock.offered(index, request);
        self.clock.mark(
            PHASE_REQUEST_SENT,
            &format!("request={index} mode=non_streaming"),
        );
        // #14098: the model step starts here; an error drops it as failed.
        let step = activity::open_on(self.clock.activity.clone(), StepKind::Model, None);
        let response = self.inner.chat(request).await?;
        if let Some(step) = step {
            step.finish(true);
        }
        // #13441: the whole response is the first model event.
        self.clock.model_event();
        self.clock.mark(
            PHASE_FIRST_BYTE,
            &format!("request={index} mode=non_streaming"),
        );
        self.clock.mark(
            PHASE_FIRST_TOKEN,
            &format!("request={index} mode=non_streaming same_as=first_byte"),
        );
        Ok(response)
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        let index = self.clock.claim_request();
        // #12798: the tool names this request hands the provider adapter.
        self.clock.offered(index, request);
        self.clock.mark(
            PHASE_REQUEST_SENT,
            &format!("request={index} mode=streaming"),
        );
        // #14098: settled by the stream's `Done` or error; a drop is failed.
        let mut step = activity::open_on(self.clock.activity.clone(), StepKind::Model, None);
        let stream = self.inner.chat_stream(request).await?;
        // #13441: the opened stream is the first model event.
        self.clock.model_event();
        self.clock
            .mark(PHASE_FIRST_BYTE, &format!("request={index} mode=streaming"));
        let clock = Arc::clone(&self.clock);
        let mut token_seen = false;
        Ok(Box::pin(stream.map(move |event| {
            let settled = match &event {
                Ok(ChatStreamEvent::Done(_)) => Some(true),
                Err(_) => Some(false),
                _ => None,
            };
            if let Some(open) = settled.and_then(|_| step.take()) {
                open.finish(settled == Some(true));
            }
            let is_token = match &event {
                Ok(ChatStreamEvent::Delta(chunk)) => !chunk.is_empty(),
                Ok(ChatStreamEvent::ToolCall(_)) => true,
                _ => false,
            };
            if is_token && !token_seen {
                token_seen = true;
                clock.mark(
                    PHASE_FIRST_TOKEN,
                    &format!("request={index} mode=streaming"),
                );
            }
            event
        })))
    }

    fn map_tool_choice(&self, choice: ToolChoice) -> Value {
        self.inner.map_tool_choice(choice)
    }

    fn supports_native_tools(&self) -> bool {
        self.inner.supports_native_tools()
    }

    fn supports_prompt_caching(&self) -> bool {
        self.inner.supports_prompt_caching()
    }

    fn supports_structured_output(&self) -> bool {
        self.inner.supports_structured_output()
    }

    fn ensure_structured_output_supported(
        &self,
        request: &ChatRequest,
    ) -> Result<(), InferenceError> {
        self.inner.ensure_structured_output_supported(request)
    }

    fn wants_detailed_usage(&self) -> bool {
        self.inner.wants_detailed_usage()
    }

    fn context_window(&self, model: &str) -> usize {
        self.inner.context_window(model)
    }
}
