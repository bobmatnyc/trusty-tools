//! #12453: cache-point placement after parallel tool results, tested on the
//! Converse messages the shared adapter builds.
//!
//! Why: Ergo answered HTTP 400 "Cache point cannot be inserted after the
//! preceding content block" to every request ending in two or more tool
//! results; Opus accepts the same shape.
//! What: a fixture masked from one captured failing request goes through
//! `chat_stream_omitting_rejected_fields` / `chat_omitting_rejected_fields`
//! into a recording stub; the recorded request is converted with
//! `conversation_messages`, the conversion the shared adapter sends.
//! Test: this module.

use std::sync::Mutex;

use trusty_common::inference::bedrock::conversation_messages;
use trusty_common::inference::{CacheControl, ChatStreamEvent, ProviderId, capabilities};

use super::*;

/// One request masked from an MB1786 Ergo capture: system, user, an
/// assistant turn with two tool calls, then two marked tool results. It lives
/// under `tests/fixtures/`: `src/` holds only `.rs` files (ADR-0064).
const FIXTURE: &str = include_str!("../../tests/fixtures/ergo_parallel_tool_results_request.json");

const ERGO: &str = "bedrock/us.amazon.ergo-1.0";
const OPUS: &str = "bedrock/us.anthropic.claude-opus-4-1-20250805-v1:0";

/// The fixture as a `ChatRequest` for `model`.
///
/// What: `ChatMessage` decoding drops `cache_control`, so a message whose
/// content blocks carry one gets the marker back here.
fn fixture_request(model: &str) -> ChatRequest {
    let raw: serde_json::Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    let mut request: ChatRequest =
        serde_json::from_value(raw.clone()).expect("fixture is a ChatRequest");
    for (message, wire) in request
        .messages
        .iter_mut()
        .zip(raw["messages"].as_array().into_iter().flatten())
    {
        let marked = wire["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|b| b.get("cache_control").is_some()));
        if marked {
            message.cache_control = Some(CacheControl::ephemeral());
        }
    }
    request.model = model.into();
    request
}

/// Records every request it is sent and accepts it.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<ChatRequest>>,
}

impl Recorder {
    fn record(&self, request: &ChatRequest) {
        self.seen
            .lock()
            .expect("recorder lock")
            .push(request.clone());
    }

    /// The content-block kinds of the last Converse message of the one
    /// recorded request.
    fn trailing_blocks(&self) -> Vec<&'static str> {
        let seen = self.seen.lock().expect("recorder lock");
        assert_eq!(seen.len(), 1, "one request, no retry");
        let (_, messages) = conversation_messages(seen[0].messages.clone()).expect("converts");
        let last = messages.last().expect("a trailing message");
        last.content()
            .iter()
            .map(|block| {
                if block.is_tool_result() {
                    "toolResult"
                } else if block.is_cache_point() {
                    "cachePoint"
                } else {
                    "other"
                }
            })
            .collect()
    }
}

#[async_trait]
impl InferenceAdapter for Recorder {
    fn name(&self) -> &str {
        "bedrock"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::Bedrock)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.record(request);
        Ok(ChatResponse {
            id: "stub".into(),
            model: request.model.clone(),
            choices: Vec::new(),
            usage: Default::default(),
        })
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.record(request);
        Ok(Box::pin(futures_util::stream::empty::<
            Result<ChatStreamEvent, InferenceError>,
        >()))
    }
}

/// The trailing Converse blocks `request` produces on the stream and the
/// unary path; both must agree.
async fn sent_trailing_blocks(request: &ChatRequest) -> Vec<&'static str> {
    let stream = Recorder::default();
    assert!(
        chat_stream_omitting_rejected_fields(&stream, request)
            .await
            .is_ok()
    );
    let unary = Recorder::default();
    assert!(chat_omitting_rejected_fields(&unary, request).await.is_ok());
    let blocks = stream.trailing_blocks();
    assert_eq!(blocks, unary.trailing_blocks(), "stream and unary agree");
    blocks
}

/// Why (#12453): Ergo rejects a request whose cache point follows one of two
/// or more trailing tool results.
/// What: the captured shape sent to Ergo ends in two tool results and no
/// cache point.
/// Test: this test.
#[tokio::test]
async fn ergo_sends_no_cache_point_after_parallel_tool_results() {
    let blocks = sent_trailing_blocks(&fixture_request(ERGO)).await;
    assert_eq!(blocks, vec!["toolResult", "toolResult"]);
}

/// Why (#12453): Opus accepts the captured shape and keeps its history cache.
/// What: the same request sent to Opus keeps a cache point after each tool
/// result.
/// Test: this test.
#[tokio::test]
async fn opus_keeps_cache_points_after_parallel_tool_results() {
    let blocks = sent_trailing_blocks(&fixture_request(OPUS)).await;
    assert_eq!(
        blocks,
        vec!["toolResult", "cachePoint", "toolResult", "cachePoint"]
    );
}

/// Why (#12453): Ergo accepted every request with one trailing tool result,
/// so that placement must not change.
/// What: the fixture cut to one tool call and its result keeps the cache
/// point after the result.
/// Test: this test.
#[tokio::test]
async fn ergo_keeps_cache_point_after_a_single_tool_result() {
    let mut request = fixture_request(ERGO);
    request.messages.pop();
    if let Some(calls) = request.messages[2].tool_calls.as_mut() {
        calls.truncate(1);
    }
    let blocks = sent_trailing_blocks(&request).await;
    assert_eq!(blocks, vec!["toolResult", "cachePoint"]);
}
