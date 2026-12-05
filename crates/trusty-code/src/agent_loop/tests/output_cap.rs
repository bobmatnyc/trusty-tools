//! Regression guards for replies cut off at the output-token limit (#12738).
//!
//! Why: an Ergo PM reply stopped at `max_tokens` = 8192 before its delegation,
//! and the loop ended the turn "finished" with no error and no retry.
//! What: scripted Bedrock-shaped responses (`finish_reason` `max_tokens`, as
//! the Converse transport lowercases `stopReason`) drive the loop through the
//! explicit limit, a stop then success on retry, and two stops in a row.
//! Test: this module is itself the test surface.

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
