//! #14139: every model call an agent loop makes reports one start and one end.
//!
//! Why: `LlmRequested`/`LlmResponded` were defined and never emitted; these
//! pin that each call attempt, answered, failed or cancelled, reports both,
//! and that a count the provider did not report is unknown, never 0.
//! What: a scripted streaming adapter (no network) and a sink that records
//! the two hooks. The session-side forwarding is pinned by
//! `task::sink::tests::forwards_model_call_events_with_role`.
//! Test: this module is the contract surface.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::stream;
use trusty_common::inference::{ChatStream, ChatStreamEvent, StopReason, StreamCompletion, Usage};

use super::*;
use crate::agent_loop::{LlmCall, LlmCallOutcome};
use crate::run_result::{CallResult, Figure};

enum Attempt {
    HandshakeError(InferenceError),
    Events(Vec<Result<ChatStreamEvent, InferenceError>>),
    /// A stream that never yields: the call runs until it is dropped.
    Hang,
}

struct ScriptedStream {
    attempts: Mutex<VecDeque<Attempt>>,
}

impl ScriptedStream {
    fn new(attempts: Vec<Attempt>) -> Arc<Self> {
        Arc::new(Self {
            attempts: Mutex::new(attempts.into()),
        })
    }
}

#[async_trait]
impl InferenceAdapter for ScriptedStream {
    crate::llm::mock_adapter_identity!("mock-llm-call-events");

    async fn chat(&self, _request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        panic!("a loop with a sink streams")
    }

    async fn chat_stream(&self, _request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        let attempt = self
            .attempts
            .lock()
            .expect("attempt lock")
            .pop_front()
            .expect("scripted attempt");
        match attempt {
            Attempt::HandshakeError(error) => Err(error),
            Attempt::Events(events) => Ok(Box::pin(stream::iter(events))),
            Attempt::Hang => Ok(Box::pin(stream::pending())),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Report {
    Requested(LlmCall),
    Responded(LlmCall, LlmCallOutcome),
}

#[derive(Default)]
struct CallSink {
    reports: Mutex<Vec<Report>>,
}

impl CallSink {
    fn reports(&self) -> Vec<Report> {
        self.reports.lock().expect("report lock").clone()
    }

    /// The outcomes, in order, each checked against its own start.
    fn outcomes(&self) -> Vec<LlmCallOutcome> {
        let reports = self.reports();
        assert_eq!(reports.len() % 2, 0, "every start has an end: {reports:?}");
        reports
            .chunks(2)
            .map(|pair| match pair {
                [Report::Requested(start), Report::Responded(end, outcome)] => {
                    assert_eq!(start, end, "the end names the call it started");
                    outcome.clone()
                }
                other => panic!("a start then its end: {other:?}"),
            })
            .collect()
    }
}

#[async_trait]
impl ToolEventSink for CallSink {
    async fn tool_started(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}

    async fn tool_finished(&self, _: &str, _: &str, _: &str, _: &str, _: bool, _: &str) {}

    async fn tool_error(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}

    fn llm_requested(&self, call: &LlmCall) {
        let report = Report::Requested(call.clone());
        self.reports.lock().expect("report lock").push(report);
    }

    fn llm_responded(&self, call: &LlmCall, outcome: &LlmCallOutcome) {
        let report = Report::Responded(call.clone(), outcome.clone());
        self.reports.lock().expect("report lock").push(report);
    }
}

fn answer(usage: Usage) -> Attempt {
    Attempt::Events(vec![
        Ok(ChatStreamEvent::Delta("done".to_string())),
        Ok(ChatStreamEvent::Done(StreamCompletion {
            finish_reason: Some(StopReason::Stop),
            usage,
            reasoning: Vec::new(),
        })),
    ])
}

async fn run(
    llm: Arc<ScriptedStream>,
    sink: Arc<CallSink>,
    config: AgentLoopConfig,
) -> Result<String, AgentLoopError> {
    AgentLoop::new(config, llm, Arc::new(ToolRegistry::new()))
        .with_tool_event_sink(sink)
        .with_agent("pm")
        .with_agent_id("pm-s1")
        .run("system", "task")
        .await
        .map(|output| output.content)
}

#[tokio::test]
async fn a_streamed_call_emits_a_requested_and_a_responded_event() {
    let usage = Usage {
        prompt_tokens: 7,
        completion_tokens: 5,
        cache_read_tokens: 3,
        cache_creation_tokens: 2,
        ..Usage::default()
    };
    let sink = Arc::new(CallSink::default());
    let config = AgentLoopConfig::default();
    let model = config.model.clone();

    let content = run(
        ScriptedStream::new(vec![answer(usage)]),
        sink.clone(),
        config,
    )
    .await
    .expect("the run answers");

    assert_eq!(content, "done");
    let Some(Report::Requested(call)) = sink.reports().first().cloned() else {
        panic!("the start comes first: {:?}", sink.reports());
    };
    assert_eq!(
        (call.agent.as_str(), call.agent_id.as_str()),
        ("pm", "pm-s1")
    );
    assert_eq!(call.model, model);
    assert!(!call.call_id.is_empty());
    let outcome = &sink.outcomes()[0];
    assert_eq!(outcome.result, CallResult::Ok);
    assert_eq!(outcome.model, model);
    assert_eq!(outcome.prompt_tokens, Figure::Known(7));
    assert_eq!(outcome.completion_tokens, Figure::Known(5));
    assert_eq!(outcome.cache_read_tokens, Figure::Known(3));
    assert_eq!(outcome.cache_write_tokens, Figure::Known(2));
}

#[tokio::test]
async fn a_call_without_usage_reports_unknown_counts() {
    let sink = Arc::new(CallSink::default());
    let llm = ScriptedStream::new(vec![answer(Usage::default())]);

    run(llm, sink.clone(), AgentLoopConfig::default())
        .await
        .expect("the run answers");

    let outcome = &sink.outcomes()[0];
    assert_eq!(outcome.result, CallResult::Ok);
    for count in [
        outcome.prompt_tokens,
        outcome.completion_tokens,
        outcome.cache_read_tokens,
        outcome.cache_write_tokens,
    ] {
        assert_eq!(count, Figure::Unknown, "a count nobody reported is not 0");
    }
}

/// #14139: the shared usage type stores a cache count the provider left out as
/// 0, so a counted call's cache 0 is unknown; a reported cache count stays.
#[tokio::test]
async fn a_counted_call_without_cache_counts_reports_them_unknown() {
    let usage = Usage {
        prompt_tokens: 7,
        completion_tokens: 5,
        cache_read_tokens: 0,
        cache_creation_tokens: 2,
        ..Usage::default()
    };
    let sink = Arc::new(CallSink::default());

    run(
        ScriptedStream::new(vec![answer(usage)]),
        sink.clone(),
        AgentLoopConfig::default(),
    )
    .await
    .expect("the run answers");

    let outcome = &sink.outcomes()[0];
    assert_eq!(outcome.prompt_tokens, Figure::Known(7));
    assert_eq!(outcome.cache_read_tokens, Figure::Unknown, "{outcome:?}");
    assert_eq!(outcome.cache_write_tokens, Figure::Known(2), "{outcome:?}");
}

#[tokio::test]
async fn a_failed_call_is_responded_as_failed() {
    let sink = Arc::new(CallSink::default());
    let refused = InferenceError::Api {
        status: 400,
        body: "bad request".into(),
    };
    let llm = ScriptedStream::new(vec![Attempt::HandshakeError(refused)]);

    run(llm, sink.clone(), AgentLoopConfig::default())
        .await
        .expect_err("a 400 is not retried");

    let outcomes = sink.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].result, CallResult::Failed);
    assert_eq!(outcomes[0].prompt_tokens, Figure::Unknown);
}

#[tokio::test(start_paused = true)]
async fn each_retry_attempt_is_its_own_call() {
    let sink = Arc::new(CallSink::default());
    let broken = Attempt::Events(vec![Err(InferenceError::Transport("reset".into()))]);
    let llm = ScriptedStream::new(vec![
        Attempt::HandshakeError(InferenceError::Transport("refused".into())),
        broken,
        answer(Usage {
            prompt_tokens: 7,
            completion_tokens: 5,
            ..Usage::default()
        }),
    ]);

    run(llm, sink.clone(), AgentLoopConfig::default())
        .await
        .expect("the third attempt answers");

    let results: Vec<CallResult> = sink.outcomes().iter().map(|o| o.result).collect();
    assert_eq!(
        results,
        [CallResult::Failed, CallResult::Failed, CallResult::Ok]
    );
    let mut ids: Vec<String> = sink
        .reports()
        .into_iter()
        .filter_map(|report| match report {
            Report::Requested(call) => Some(call.call_id),
            Report::Responded(..) => None,
        })
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3, "a call id per attempt: {ids:?}");
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_call_is_responded_as_failed() {
    let sink = Arc::new(CallSink::default());
    let config = AgentLoopConfig {
        timeout_secs: 1,
        ..AgentLoopConfig::default()
    };
    let llm = ScriptedStream::new(vec![Attempt::Hang]);

    let ended = tokio::time::timeout(Duration::from_secs(5), run(llm, sink.clone(), config)).await;

    assert!(
        matches!(ended, Ok(Err(_))),
        "the run deadline ends the call"
    );
    let outcomes = sink.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].result, CallResult::Failed);
}
