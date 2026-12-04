//! #12453: what the Bedrock wrapper sends Amazon Ergo, tested on the Converse
//! messages the shared adapter builds.
//!
//! Why: Ergo answers HTTP 400 to every `cachePoint` and every `temperature`
//! ("This model doesn't support the ... field"), and to a cache point inside
//! a merged Converse user message ("Cache point cannot be inserted after the
//! preceding content block for this model"). Opus and Nova accept all three.
//! What: masked fixtures from MB1786 captures go through
//! `chat_stream_omitting_rejected_fields` / `chat_omitting_rejected_fields`
//! into a recording stub, or into [`ErgoConverse`], a stub that answers as
//! AWS answered Ergo in those runs. Requests are converted with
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

/// The request that failed MB1786 rerun slot 20 (turn 42), masked: a
/// compaction placeholder, three tool round trips, then a marked tool result
/// followed by the replayed, marked task message. The converter merges the
/// last two into one user message `[toolResult, cachePoint, text, cachePoint]`.
const SLOT20_FIXTURE: &str = include_str!("../../tests/fixtures/ergo_tool_then_user_request.json");

const ERGO: &str = "bedrock/us.amazon.ergo-1.0";
const OPUS: &str = "bedrock/us.anthropic.claude-opus-4-1-20250805-v1:0";
const NOVA: &str = "bedrock/us.amazon.nova-pro-v1:0";
/// An application inference profile hides the model it routes to, so the
/// wrapper cannot tell it runs Ergo (placeholder account).
const ERGO_APP_PROFILE: &str =
    "bedrock/arn:aws:bedrock:us-east-1:000000000000:application-inference-profile/synthetic";

/// AWS's answer to a cache point inside a merged Ergo user message, verbatim
/// from MB1786 (`/tmp/ergo-matrix/RESULT.md`, "Error texts in full").
const PLACEMENT_REJECTION: &str = "Cache point cannot be inserted after the preceding content \
     block for this model. Please remove the invalid cache point and try again.";
/// AWS's answer to any cachePoint on Ergo (#12549 live diagnostic).
const CACHE_POINT_REJECTION: &str =
    "This model doesn't support the cachePoint field. Remove cachePoint and try again.";
/// AWS's answer to `temperature` on Ergo (#12549 live diagnostic).
const TEMPERATURE_REJECTION: &str =
    "This model doesn't support the temperature field. Remove temperature and try again.";

/// `raw` as a `ChatRequest` for `model`.
///
/// What: `ChatMessage` decoding drops `cache_control`, so a message whose
/// content blocks carry one gets the marker back here.
fn request_from(raw: &str, model: &str) -> ChatRequest {
    let raw: serde_json::Value = serde_json::from_str(raw).expect("fixture is JSON");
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

/// The parallel-tool-results fixture as a `ChatRequest` for `model`.
fn fixture_request(model: &str) -> ChatRequest {
    request_from(FIXTURE, model)
}

/// Which messages, then which tools, carry a cache marker.
fn markers(request: &ChatRequest) -> Vec<bool> {
    let messages = request.messages.iter().map(|m| m.cache_control.is_some());
    let tools = request.tools.iter().flatten();
    messages
        .chain(tools.map(|t| t.function.cache_control.is_some()))
        .collect()
}

/// The content-block kinds of the last Converse message `request` converts to.
fn trailing_blocks_of(request: &ChatRequest) -> Vec<&'static str> {
    let (_, messages) = conversation_messages(request.messages.clone()).expect("converts");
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

    /// The one request recorded.
    fn only(&self) -> ChatRequest {
        let seen = self.seen.lock().expect("recorder lock");
        assert_eq!(seen.len(), 1, "one request, no retry");
        seen[0].clone()
    }

    /// The content-block kinds of the last Converse message of the one
    /// recorded request.
    fn trailing_blocks(&self) -> Vec<&'static str> {
        trailing_blocks_of(&self.only())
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
        chat_stream_omitting_rejected_fields(&stream, request, &RequestOverrides::default())
            .await
            .is_ok()
    );
    let unary = Recorder::default();
    assert!(
        chat_omitting_rejected_fields(&unary, request, &RequestOverrides::default())
            .await
            .is_ok()
    );
    let blocks = stream.trailing_blocks();
    assert_eq!(blocks, unary.trailing_blocks(), "stream and unary agree");
    blocks
}

/// A stand-in for Bedrock serving Ergo, answering as AWS did in MB1786.
///
/// What: checks each request in AWS's observed order and records it.
/// 1. A Converse message (built by the shared adapter's own conversion) with
///    a cache point followed by another block → [`PLACEMENT_REJECTION`]:
///    every placement-rejected capture had that shape, no accepted one did.
/// 2. Any cache marker → [`CACHE_POINT_REJECTION`].
/// 3. A `temperature` → [`TEMPERATURE_REJECTION`].
///
/// Anything else is accepted. No AWS, no network.
#[derive(Default)]
struct ErgoConverse {
    seen: Mutex<Vec<ChatRequest>>,
}

impl ErgoConverse {
    fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("stub lock").clone()
    }

    fn answer(&self, request: &ChatRequest) -> Result<(), InferenceError> {
        self.seen.lock().expect("stub lock").push(request.clone());
        let (_, messages) = conversation_messages(request.messages.clone()).expect("converts");
        let misplaced = messages.iter().any(|message| {
            message
                .content()
                .windows(2)
                .any(|pair| pair[0].is_cache_point() && !pair[1].is_cache_point())
        });
        let reason = if misplaced {
            PLACEMENT_REJECTION
        } else if carries_cache_markers(request) {
            CACHE_POINT_REJECTION
        } else if request.temperature.is_some() {
            TEMPERATURE_REJECTION
        } else {
            return Ok(());
        };
        Err(rejection(request, reason))
    }
}

/// A 400 `ValidationException` in the shape the shared adapter classifies
/// it: AWS's reason twice, as the SDK's display chain renders it.
fn rejection(request: &ChatRequest, reason: &str) -> InferenceError {
    InferenceError::Bedrock(BedrockError::Api {
        status: 400,
        code: Some("ValidationException".into()),
        message: format!(
            "ConverseStream call failed (model={}, region=us-east-1): service error: \
             ValidationException: {reason}: ValidationException: {reason}",
            request.model
        ),
    })
}

#[async_trait]
impl InferenceAdapter for ErgoConverse {
    fn name(&self) -> &str {
        "bedrock"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::Bedrock)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.answer(request)?;
        Ok(ChatResponse {
            id: "stub".into(),
            model: request.model.clone(),
            choices: Vec::new(),
            usage: Default::default(),
        })
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.answer(request)?;
        Ok(Box::pin(futures_util::stream::empty::<
            Result<ChatStreamEvent, InferenceError>,
        >()))
    }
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

/// Why (#12453): Ergo rejects every cache point, so the one-result shape the
/// first fix kept was only ever accepted after the cachePoint retry.
/// What: the fixture cut to one tool call and its result reaches Ergo with
/// no cache point after the result.
/// Test: this test.
#[tokio::test]
async fn ergo_sends_no_cache_point_after_a_single_tool_result() {
    let mut request = fixture_request(ERGO);
    request.messages.pop();
    if let Some(calls) = request.messages[2].tool_calls.as_mut() {
        calls.truncate(1);
    }
    let blocks = sent_trailing_blocks(&request).await;
    assert_eq!(blocks, vec!["toolResult"]);
}

/// Why (#12453): MB1786 slot 20 failed on a tool result followed by the
/// replayed task message, and every accepted Ergo call cost two rejected
/// attempts first (cachePoint, then temperature).
/// What: the masked slot-20 request sent to [`ErgoConverse`] is accepted on
/// the first and only request, on the stream and the unary path, and that
/// request carries no cache marker and no temperature.
/// Test: this test.
#[tokio::test]
async fn ergo_slot20_tool_then_user_turn_is_one_accepted_request() {
    let request = request_from(SLOT20_FIXTURE, ERGO);

    let stream = ErgoConverse::default();
    let opened =
        chat_stream_omitting_rejected_fields(&stream, &request, &RequestOverrides::default()).await;
    assert!(opened.is_ok(), "stream: {:?}", opened.err());
    let unary = ErgoConverse::default();
    let reply = chat_omitting_rejected_fields(&unary, &request, &RequestOverrides::default()).await;
    assert!(reply.is_ok(), "unary: {:?}", reply.err());

    for (path, stub) in [("stream", &stream), ("unary", &unary)] {
        let sent = stub.requests();
        assert_eq!(sent.len(), 1, "{path}: one call, one request");
        assert!(!carries_cache_markers(&sent[0]), "{path}: no cache marker");
        assert_eq!(sent[0].temperature, None, "{path}: no temperature");
    }
}

/// Why (#12453): a model id that hides Ergo (an application inference
/// profile) still gets the placement rejection, whose text says "cache
/// point", not "cachePoint"; with no retry the turn failed.
/// What: the rejection text, verbatim, makes `without_rejected_field` drop
/// every cache marker; the slot-20 request sent through such an id is
/// retried without cache points, then without temperature, and succeeds.
/// Test: this test.
#[tokio::test]
async fn cache_point_placement_rejection_retries_without_cache_points() {
    let request = request_from(SLOT20_FIXTURE, ERGO_APP_PROFILE);
    let retry = without_rejected_field(
        &request,
        &rejection(&request, PLACEMENT_REJECTION),
        &RequestOverrides::default(),
    )
    .expect("the placement rejection names a field the wrapper drops");
    assert!(!carries_cache_markers(&retry));
    assert_eq!(retry.temperature, request.temperature);

    let stub = ErgoConverse::default();
    let reply = chat_omitting_rejected_fields(&stub, &request, &RequestOverrides::default()).await;
    assert!(reply.is_ok(), "the turn must reach the model: {reply:?}");
    let marked: Vec<bool> = stub.requests().iter().map(carries_cache_markers).collect();
    assert_eq!(marked, vec![true, false, false]);
}

/// Why (#12453): Opus and Nova accept cache points and temperature, so the
/// Ergo rule must not change what they are sent.
/// What: the slot-20 request reaches each in one request, unchanged: its
/// markers, its temperature and the trailing `[toolResult, cachePoint, text,
/// cachePoint]` message.
/// Test: this test.
#[tokio::test]
async fn opus_and_nova_keep_cache_points_and_temperature() {
    for model in [OPUS, NOVA] {
        let request = request_from(SLOT20_FIXTURE, model);
        let recorder = Recorder::default();
        assert!(
            chat_omitting_rejected_fields(&recorder, &request, &RequestOverrides::default())
                .await
                .is_ok()
        );
        let sent = recorder.only();
        let wire = |r: &ChatRequest| serde_json::to_value(r).expect("serializes");
        assert_eq!(wire(&sent), wire(&request), "{model}: sent unchanged");
        assert_eq!(markers(&sent), markers(&request), "{model}: markers kept");
        assert_eq!(sent.temperature, Some(0.0), "{model}: temperature kept");
        assert_eq!(
            trailing_blocks_of(&sent),
            vec!["toolResult", "cachePoint", "other", "cachePoint"],
            "{model}"
        );
    }
}

/// Why (#12453): the rule must catch every spelling of an Ergo id and no
/// other model (critic MEDIUM #2).
/// What: table of model ids and whether `names_ergo` holds for each.
/// Test: this test.
#[test]
fn names_ergo_matches_every_ergo_spelling_and_nothing_else() {
    let cases = [
        ("amazon.ergo-1.0", true),
        ("us.amazon.ergo-1.0", true),
        ("eu.amazon.ergo-1.0", true),
        ("global.amazon.ergo-1.0", true),
        ("bedrock/us.amazon.ergo-1.0", true),
        ("BEDROCK/us.amazon.ergo-1.0", true),
        (
            "arn:aws:bedrock:us-east-1::foundation-model/amazon.ergo-1.0",
            true,
        ),
        (
            "arn:aws:bedrock:us-east-1:000000000000:inference-profile/us.amazon.ergo-1.0",
            true,
        ),
        ("us.amazon.nova-pro-v1:0", false),
        (NOVA, false),
        (OPUS, false),
        ("amazon.ergonomic-1.0", false),
        (ERGO_APP_PROFILE, false),
    ];
    for (model, expected) in cases {
        assert_eq!(ergo::names_ergo(model), expected, "{model}");
    }
}

// ── #12518: a forced cache placement (the Stage 1 probe) ────────────────────

/// Overrides forcing `placement`.
fn forced(placement: &str) -> RequestOverrides {
    RequestOverrides {
        cache_placement: Some(placement.parse().expect("a known placement")),
        ..RequestOverrides::default()
    }
}

/// Why (#12518): the probe sends Ergo cache markers on purpose; the Ergo
/// shaping must not strip them, though it still drops `temperature`.
/// What: under a forced placement the shaped Ergo request keeps every marker
/// and has no temperature; with no override the markers are stripped as
/// before.
/// Test: this test.
#[test]
fn forced_placement_keeps_ergo_cache_markers() {
    let request = fixture_request(ERGO);
    let mut hot = request.clone();
    hot.temperature = Some(0.0);
    assert!(markers(&request).contains(&true), "the fixture is marked");

    let kept = ergo::placed_for_model(&hot, &forced("system,messages"));
    assert_eq!(markers(&kept), markers(&request));
    assert_eq!(kept.temperature, None);

    let stripped = ergo::placed_for_model(&hot, &RequestOverrides::default());
    assert!(!markers(&stripped).contains(&true));
}

/// Why (#12518): a forced placement asks whether Bedrock accepts it, so a
/// rejection must reach the caller with AWS's reason, not be retried away.
/// What: against the Ergo stub, both paths make exactly one request, which
/// carries the markers, and return the cache-point rejection.
/// Test: this test.
#[tokio::test]
async fn forced_placement_rejection_surfaces_unretried() {
    let request = fixture_request(ERGO);
    let overrides = forced("messages");

    let unary = ErgoConverse::default();
    let err = chat_omitting_rejected_fields(&unary, &request, &overrides)
        .await
        .expect_err("the rejection surfaces");
    assert!(err.to_string().contains("Cache point"), "{err}");
    assert_eq!(unary.requests().len(), 1, "not retried");
    assert!(carries_cache_markers(&unary.requests()[0]));

    let stream = ErgoConverse::default();
    let opened = chat_stream_omitting_rejected_fields(&stream, &request, &overrides).await;
    assert!(opened.is_err(), "the stream handshake rejection surfaces");
    assert_eq!(stream.requests().len(), 1, "not retried");
}
