//! Regression guards for replies cut off at the output-token limit (#12738).
//!
//! Why: an Ergo PM reply stopped at `max_tokens` = 8192 before its delegation,
//! and the loop ended the turn "finished" with no error and no retry.
//! What: scripted Bedrock-shaped responses (`finish_reason` `max_tokens`, as
//! the Converse transport lowercases `stopReason`) drive the loop through the
//! explicit limit, a stop then success on retry, and two stops in a row; a
//! cut-off tool call, the streaming (sink) path, and usage and cost across
//! the retry.
//! Test: this module is itself the test surface.

use std::collections::VecDeque;

use futures_util::stream;
use trusty_common::inference::{ChatStream, ChatStreamEvent, StopReason, StreamCompletion, Usage};

use super::*;
use crate::agents::AgentConfig;
use crate::provider::output_limit::BEDROCK_DEFAULT_MAX_TOKENS;

const ERGO: &str = "bedrock/us.amazon.ergo-1.0";

/// A reply cut off at the output-token limit with `stop` as its reason.
fn cut_off_response(text: &str, stop: &str, completion_tokens: u32) -> Value {
    json!({
        "id": "gen-cut",
        "choices": [{
            "message": { "role": "assistant", "content": text, "tool_calls": [] },
            "finish_reason": stop
        }],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": completion_tokens,
            "total_tokens": 100 + completion_tokens
        }
    })
}

/// A PM loop on Ergo with the limit the real resolver gives an unset config.
fn ergo_loop(llm: Arc<ScriptedLlm>) -> AgentLoop {
    let config = AgentLoopConfig {
        model: ERGO.to_string(),
        max_tokens: crate::provider::resolve_max_tokens(&AgentConfig::default(), ERGO),
        ..AgentLoopConfig::default()
    };
    make_loop(llm, registry_with_echo(false), config).with_agent("pm")
}

/// Why: Bedrock turns were sent the shared 8192 default.
/// What: an Ergo turn's request carries the agent-turn limit explicitly.
/// Test: this test.
#[tokio::test]
async fn bedrock_turn_request_carries_the_explicit_output_limit() {
    let llm = Arc::new(ScriptedLlm::from_json(&[stop_response("done")]));
    ergo_loop(llm.clone())
        .run("You are the PM.", "Plan the work.")
        .await
        .expect("loop should complete");
    assert_eq!(llm.max_tokens_seen(), vec![Some(16_384)]);
}

/// Why: a cut-off reply was taken as the turn's final answer.
/// What: a `max_tokens` stop is re-sent once with twice the limit; the cut-off
/// text never reaches the output and the retry's answer does.
/// Test: this test.
#[tokio::test]
async fn max_tokens_stop_is_retried_once_with_a_raised_limit() {
    let llm = Arc::new(ScriptedLlm::from_json(&[
        cut_off_response(
            "I will delegate to",
            "max_tokens",
            BEDROCK_DEFAULT_MAX_TOKENS,
        ),
        stop_response("delegated"),
    ]));
    let out = ergo_loop(llm.clone())
        .run("You are the PM.", "Plan the work.")
        .await
        .expect("the retry's reply completes the turn");
    assert_eq!(llm.calls(), 2, "exactly one retry");
    assert_eq!(
        llm.max_tokens_seen(),
        vec![
            Some(BEDROCK_DEFAULT_MAX_TOKENS),
            Some(BEDROCK_DEFAULT_MAX_TOKENS * 2)
        ]
    );
    assert_eq!(out.content, "delegated");
}

/// Why: the OpenAI dialect reports the same stop as `length`.
/// What: a `length` stop on a non-Bedrock route is retried the same way.
/// Test: this test.
#[tokio::test]
async fn length_stop_is_retried_like_max_tokens() {
    let llm = Arc::new(ScriptedLlm::from_json(&[
        cut_off_response("partial", "length", 8192),
        stop_response("whole"),
    ]));
    let config = AgentLoopConfig {
        max_tokens: 8192,
        ..AgentLoopConfig::default()
    };
    let out = make_loop(llm.clone(), registry_with_echo(false), config)
        .run("sys", "task")
        .await
        .expect("the retry's reply completes the turn");
    assert_eq!(llm.max_tokens_seen(), vec![Some(8192), Some(16_384)]);
    assert_eq!(out.content, "whole");
}

/// Why: a run whose reply is cut off twice ended "finished" with no error.
/// What: two `max_tokens` stops (the second a truncated tool call emitted as
/// text) fail the turn with an error naming the role, model and tokens; no
/// third call is made.
/// Test: this test.
#[tokio::test]
async fn max_tokens_twice_fails_the_turn() {
    let llm = Arc::new(ScriptedLlm::from_json(&[
        cut_off_response(
            "I will delegate to",
            "max_tokens",
            BEDROCK_DEFAULT_MAX_TOKENS,
        ),
        cut_off_response(
            r#"{"name":"delegate_to_agent","arguments":{"agent":"eng"#,
            "max_tokens",
            BEDROCK_DEFAULT_MAX_TOKENS * 2,
        ),
        stop_response("never reached"),
    ]));
    let err = ergo_loop(llm.clone())
        .run("You are the PM.", "Plan the work.")
        .await
        .expect_err("a reply cut off twice must fail the turn");
    let AgentLoopError::Llm(inner) = &err else {
        panic!("expected AgentLoopError::Llm, got {err:?}");
    };
    let text = inner.to_string();
    for needle in [
        "role=pm",
        "model=bedrock/us.amazon.ergo-1.0",
        "max_tokens=32768",
        "completion_tokens=32768",
    ] {
        assert!(text.contains(needle), "{needle} missing from {text}");
    }
    assert_eq!(llm.calls(), 2, "bounded to one retry");
}

/// A reply that calls `probe` and is cut off at `max_tokens` (ergo-7's shape).
fn cut_off_tool_call_response(call_id: &str) -> Value {
    json!({
        "id": "gen-cut-tool",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": call_id,
                    "type": "function",
                    "function": { "name": "probe", "arguments": "{\"agent\":\"eng" }
                }]
            },
            "finish_reason": "max_tokens"
        }],
        "usage": { "prompt_tokens": 100, "completion_tokens": 16_384, "total_tokens": 16_484 }
    })
}

/// A tool that counts how often it runs.
struct ProbeTool {
    runs: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolExecutor for ProbeTool {
    fn name(&self) -> &str {
        "probe"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "probe",
                "description": "Counts its runs.",
                "parameters": { "type": "object", "properties": {} }
            }
        })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        self.runs.fetch_add(1, Ordering::SeqCst);
        ToolResult::ok("ran")
    }
}

/// Why: ergo-7's reply carried a tool call cut off at `max_tokens`; running
/// it would dispatch truncated arguments.
/// What: two cut-off tool-call replies; the tool never runs, the turn is
/// retried once at the raised limit, and the second stop fails the turn.
/// Test: this test.
#[tokio::test]
async fn truncated_tool_call_is_not_run_and_fails_after_one_retry() {
    let llm = Arc::new(ScriptedLlm::from_json(&[
        cut_off_tool_call_response("call-1"),
        cut_off_tool_call_response("call-2"),
        stop_response("never reached"),
    ]));
    let runs = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ProbeTool { runs: runs.clone() }));
    let config = AgentLoopConfig {
        model: ERGO.to_string(),
        max_tokens: 16_384,
        ..AgentLoopConfig::default()
    };
    let err = make_loop(llm.clone(), Arc::new(registry), config)
        .with_agent("pm")
        .run("You are the PM.", "Delegate the work.")
        .await
        .expect_err("a cut-off tool call twice must fail the turn");
    assert!(matches!(err, AgentLoopError::Llm(_)), "got {err:?}");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "a cut-off tool call never runs"
    );
    assert_eq!(llm.max_tokens_seen(), vec![Some(16_384), Some(32_768)]);
}

/// Why: a retry must be paid for; dropping the cut-off reply must not drop
/// its tokens or its cost from the run's accounting.
/// What: one cut-off reply then a whole one, each reporting a provider cost;
/// the perf totals carry both attempts' completion tokens and cost.
/// Test: this test.
#[tokio::test]
async fn usage_and_cost_include_the_cut_off_attempt() {
    let mut cut = cut_off_response("partial", "max_tokens", 16_384);
    cut["usage"]["cost"] = json!(0.25);
    let mut whole = stop_response("whole");
    whole["usage"]["cost"] = json!(0.5);
    let llm = Arc::new(ScriptedLlm::from_json(&[cut, whole]));
    let agent = ergo_loop(llm);
    let request = ChatRequest {
        model: ERGO.into(),
        messages: vec![],
        temperature: None,
        max_tokens: Some(16_384),
        tools: None,
        tool_choice: None,
        usage: None,
        response_schema: None,
        stop: None,
    };
    let mut perf = crate::perf::PerfCollector::new(0, "test", "task");
    let response = agent
        .chat_turn_capped(request, "turn-1", &mut perf)
        .await
        .expect("the retry completes the turn");
    assert_eq!(crate::llm::finish_reason(&response), Some("stop"));
    let totals = perf.build_record().totals;
    assert_eq!(totals.completion_tokens, 16_384 + 5);
    assert!(
        (totals.cost_usd - 0.75).abs() < 1e-9,
        "cost {}",
        totals.cost_usd
    );
}

/// A streaming transport replaying scripted `(text, stop, completion)` turns.
///
/// What: `chat_stream` emits the text as one delta and a terminal `Done`
/// carrying the stop reason as Bedrock's stream does (`Other("max_tokens")`).
/// `chat` fails, so a test passing through it proves the sink path ran.
struct StreamingScript {
    turns: Mutex<VecDeque<(&'static str, StopReason, u32)>>,
    max_tokens_seen: Mutex<Vec<Option<u32>>>,
}

impl StreamingScript {
    fn new(turns: Vec<(&'static str, StopReason, u32)>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            max_tokens_seen: Mutex::new(Vec::new()),
        }
    }

    fn max_tokens_seen(&self) -> Vec<Option<u32>> {
        self.max_tokens_seen.lock().expect("lock").clone()
    }
}

#[async_trait]
impl InferenceAdapter for StreamingScript {
    crate::llm::mock_adapter_identity!("mock-streaming-script");

    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        Err(InferenceError::MissingConfig(
            "blocking chat used on the sink path".into(),
        ))
    }

    async fn chat_stream(&self, req: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.max_tokens_seen
            .lock()
            .expect("lock")
            .push(req.max_tokens);
        let Some((text, stop, completion)) = self.turns.lock().expect("lock").pop_front() else {
            return Err(InferenceError::MissingConfig("script exhausted".into()));
        };
        let events: Vec<Result<ChatStreamEvent, InferenceError>> = vec![
            Ok(ChatStreamEvent::Delta(text.to_string())),
            Ok(ChatStreamEvent::Done(StreamCompletion {
                finish_reason: Some(stop),
                usage: Usage {
                    completion_tokens: completion,
                    ..Usage::default()
                },
                reasoning: Vec::new(),
            })),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

/// A sink recording each `agent_message` turn id.
#[derive(Default)]
struct TurnIdSink {
    turn_ids: Mutex<Vec<String>>,
}

#[async_trait]
impl ToolEventSink for TurnIdSink {
    async fn tool_started(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}

    async fn tool_finished(&self, _: &str, _: &str, _: &str, _: &str, _: bool, _: &str) {}

    async fn tool_error(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}

    async fn agent_message(&self, _: &str, _: &str, turn_id: &str, _: &str, _: bool) {
        self.turn_ids
            .lock()
            .expect("lock")
            .push(turn_id.to_string());
    }
}

/// An Ergo PM loop on the streaming path.
fn streaming_ergo_loop(llm: Arc<StreamingScript>, sink: Arc<TurnIdSink>) -> AgentLoop {
    let config = AgentLoopConfig {
        model: ERGO.to_string(),
        max_tokens: 16_384,
        ..AgentLoopConfig::default()
    };
    AgentLoop::new(config, llm, registry_with_echo(false))
        .with_tool_event_sink(sink)
        .with_agent("pm")
}

/// Why: the daemon and TUI run the sink (streaming) path, not blocking chat.
/// What: a streamed `max_tokens` stop is retried once at the raised limit
/// under a fresh turn id, and the retry's text is the answer.
/// Test: this test.
#[tokio::test]
async fn streamed_max_tokens_stop_is_retried_once() {
    let llm = Arc::new(StreamingScript::new(vec![
        (
            "I will delegate to",
            StopReason::Other("max_tokens".into()),
            16_384,
        ),
        ("delegated", StopReason::Stop, 5),
    ]));
    let sink = Arc::new(TurnIdSink::default());
    let out = streaming_ergo_loop(llm.clone(), sink.clone())
        .run("You are the PM.", "Plan the work.")
        .await
        .expect("the retry's reply completes the turn");
    assert_eq!(out.content, "delegated");
    assert_eq!(llm.max_tokens_seen(), vec![Some(16_384), Some(32_768)]);
    let mut ids = sink.turn_ids.lock().expect("lock").clone();
    ids.dedup();
    assert_eq!(ids.len(), 2, "the retry streams under its own turn id");
}

/// Why: the streaming path must fail the same way the blocking path does.
/// What: two streamed `max_tokens` stops fail the turn with an error naming
/// the role, model and tokens; no third stream is opened.
/// Test: this test.
#[tokio::test]
async fn streamed_max_tokens_twice_fails_the_turn() {
    let llm = Arc::new(StreamingScript::new(vec![
        (
            "I will delegate to",
            StopReason::Other("max_tokens".into()),
            16_384,
        ),
        (
            "{\"agent\":\"eng",
            StopReason::Other("max_tokens".into()),
            32_768,
        ),
        ("never reached", StopReason::Stop, 5),
    ]));
    let err = streaming_ergo_loop(llm.clone(), Arc::new(TurnIdSink::default()))
        .run("You are the PM.", "Plan the work.")
        .await
        .expect_err("a streamed reply cut off twice must fail the turn");
    let AgentLoopError::Llm(inner) = &err else {
        panic!("expected AgentLoopError::Llm, got {err:?}");
    };
    let text = inner.to_string();
    assert!(text.contains("role=pm"), "{text}");
    assert!(text.contains("completion_tokens=32768"), "{text}");
    assert_eq!(llm.max_tokens_seen().len(), 2, "bounded to one retry");
}
