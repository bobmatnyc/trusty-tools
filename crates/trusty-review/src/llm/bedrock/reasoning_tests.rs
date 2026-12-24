//! Tests for the Bedrock reasoning fields (#13849).
//!
//! The request tests read the `ConverseInput` the SDK actually built, through
//! an interceptor that captures it and halts the call before identity
//! resolution or any network I/O, as `request_metadata_tests.rs` does.

use std::sync::{Arc, Mutex};

use aws_sdk_bedrockruntime::config::interceptors::BeforeSerializationInterceptorContextRef;
use aws_sdk_bedrockruntime::config::{BehaviorVersion, ConfigBag, Intercept, Region};
use aws_sdk_bedrockruntime::operation::converse::ConverseInput;
use aws_sdk_bedrockruntime::types::{
    ContentBlock, ConversationRole, InferenceConfiguration, Message, SystemContentBlock, ToolChoice,
};

use super::{MIN_BUDGET_TOKENS, check, document};
use crate::llm::bedrock::{BedrockProvider, document_to_json_string, tool_use};
use crate::llm::reasoning::{ReasoningEffort, ReasoningSetting};
use crate::llm::{ChatMessage, LlmError, LlmRequest};

const SONNET_4_5: &str = "us.anthropic.claude-sonnet-4-5-20250929-v1:0";
const OPUS_4_8: &str = "us.anthropic.claude-opus-4-8";

/// Captures the built `ConverseInput`, then halts the call.
#[derive(Debug, Clone, Default)]
struct CaptureInput {
    seen: Arc<Mutex<Option<ConverseInput>>>,
}

impl Intercept for CaptureInput {
    fn name(&self) -> &'static str {
        "CaptureInput"
    }

    fn read_before_execution(
        &self,
        context: &BeforeSerializationInterceptorContextRef<'_>,
        _cfg: &mut ConfigBag,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let input = context
            .input()
            .downcast_ref::<ConverseInput>()
            .ok_or("operation input is not a ConverseInput")?;
        *self.seen.lock().expect("capture lock") = Some(input.clone());
        Err("request captured; halting before any network I/O".into())
    }
}

/// Send `req` through `call_once`; return the built input, or `None` when the
/// provider refused the request before the SDK built one, with its error.
async fn sent(req: &LlmRequest) -> (Option<ConverseInput>, LlmError) {
    let capture = CaptureInput::default();
    let conf = aws_sdk_bedrockruntime::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .interceptor(capture.clone())
        .build();
    let client = aws_sdk_bedrockruntime::Client::from_conf(conf);
    let provider = BedrockProvider::from_client(client, req.model.clone(), "us-east-1");
    let err = provider
        .call_once(req)
        .await
        .expect_err("the interceptor halts every call");
    let input = capture.seen.lock().expect("capture lock").take();
    (input, err)
}

/// A structured reviewer request to `model`.
fn reviewer_request(model: &str, reasoning: Option<ReasoningSetting>) -> LlmRequest {
    LlmRequest {
        model: model.to_string(),
        system: "system".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "review this".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 16_000,
        response_schema: Some(crate::pipeline::prompt::review_response_schema()),
        reasoning,
    }
}

fn json(doc: &aws_smithy_types::Document) -> serde_json::Value {
    let text = document_to_json_string(doc).expect("document renders");
    serde_json::from_str(&text).expect("document is JSON")
}

/// A request with no setting is the request built before #13849, field for
/// field.
///
/// Why: a model with no `reasoning_by_model` entry must send exactly what it
/// sent before; the new field must not leak into it.
/// What: builds the expected `ConverseInput` by hand from the pre-#13849
/// pieces (forced tool choice, temperature, one system block, no
/// `additionalModelRequestFields`) and compares it to the captured one.
/// Test: this test.
#[tokio::test]
async fn no_reasoning_entry_sends_the_same_converse_request() {
    let req = reviewer_request(SONNET_4_5, None);
    let (input, _) = sent(&req).await;
    let input = input.expect("the SDK built the request");
    let schema = req.response_schema.as_ref().expect("schema");
    let expected = ConverseInput::builder()
        .model_id(SONNET_4_5)
        .inference_config(
            InferenceConfiguration::builder()
                .max_tokens(16_000)
                .temperature(0.3)
                .build(),
        )
        .messages(
            Message::builder()
                .role(ConversationRole::User)
                .content(ContentBlock::Text("review this".to_string()))
                .build()
                .expect("message builds"),
        )
        .system(SystemContentBlock::Text("system".to_string()))
        .set_request_metadata(input.request_metadata().cloned())
        .tool_config(
            tool_use::build_tool_config(&schema.name, &schema.schema).expect("forced config"),
        )
        .build()
        .expect("input builds");
    assert_eq!(input, expected);
    assert!(input.additional_model_request_fields().is_none());
}

/// A budget sends extended thinking, no temperature, and `toolChoice = auto`
/// with the #9292 system line.
///
/// Why: Bedrock rejects a budget alongside a temperature change or a forced
/// tool choice; Sonnet 4.5 forces its tool without a setting.
/// What: captures the request for a Sonnet 4.5 budget of 4096.
/// Test: this test.
#[tokio::test]
async fn budget_request_carries_thinking_and_auto_tool_choice() {
    let req = reviewer_request(SONNET_4_5, Some(ReasoningSetting::BudgetTokens(4096)));
    let (input, _) = sent(&req).await;
    let input = input.expect("the SDK built the request");
    let fields = input
        .additional_model_request_fields()
        .expect("thinking field sent");
    assert_eq!(
        json(fields),
        serde_json::json!({"thinking": {"type": "enabled", "budget_tokens": 4096}})
    );
    let inference = input.inference_config().expect("inference config");
    assert_eq!(inference.temperature(), None, "a budget omits temperature");
    assert_eq!(inference.max_tokens(), Some(16_000));
    let tools = input.tool_config().expect("tool config");
    assert!(
        matches!(tools.tool_choice(), Some(ToolChoice::Auto(_))),
        "got {:?}",
        tools.tool_choice()
    );
    assert_eq!(input.system().len(), 2, "the auto tool line is added");
}

/// An effort sends adaptive thinking with that effort, and `auto`.
///
/// What: captures the request for an Opus 4.8 `effort = "high"`; Opus 4.8
/// forces its tool without a setting.
/// Test: this test.
#[tokio::test]
async fn effort_request_carries_adaptive_thinking_and_effort() {
    let effort = ReasoningSetting::Effort(ReasoningEffort::High);
    let (input, _) = sent(&reviewer_request(OPUS_4_8, Some(effort))).await;
    let input = input.expect("the SDK built the request");
    assert_eq!(
        json(input.additional_model_request_fields().expect("sent")),
        serde_json::json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": "high"}})
    );
    let inference = input.inference_config().expect("inference config");
    assert_eq!(inference.temperature(), None);
    let tools = input.tool_config().expect("tool config");
    assert!(matches!(tools.tool_choice(), Some(ToolChoice::Auto(_))));
}

/// The provider re-checks a setting and refuses one the model cannot take
/// before the SDK builds a request.
#[tokio::test]
async fn provider_refuses_a_setting_the_model_cannot_take() {
    for (model, setting) in [
        ("us.amazon.ergo-1.0", ReasoningSetting::BudgetTokens(4096)),
        (SONNET_4_5, ReasoningSetting::BudgetTokens(16_000)),
    ] {
        let (input, err) = sent(&reviewer_request(model, Some(setting))).await;
        assert!(input.is_none(), "{model}: nothing was sent");
        assert!(
            matches!(&err, LlmError::Validation(m) if m.contains("reasoning_by_model")),
            "{model}: {err:?}"
        );
    }
}

/// Every model outside both family lists is refused, naming the model and
/// saying no kind is allowed; Ergo's error points at the output cap.
#[test]
fn reasoning_setting_rejects_each_unsupported_model() {
    let budget = ReasoningSetting::BudgetTokens(2048);
    let effort = ReasoningSetting::Effort(ReasoningEffort::Low);
    for model in [
        "us.amazon.ergo-1.0",
        "bedrock/us.amazon.ergo-1.0",
        "us.amazon.nova-pro-v1:0",
        "us.anthropic.claude-3-5-sonnet-20241022-v2:0",
        "us.anthropic.claude-3-haiku-20240307-v1:0",
        "arn:aws:bedrock:us-west-2:111122223333:application-inference-profile/9iatxd8u1751",
    ] {
        for setting in [budget, effort] {
            let err = check(model, model, setting, 8192).expect_err(model);
            let text = err.to_string();
            assert!(
                text.contains("allowed kinds: none") || text.contains("no reasoning kind"),
                "{text}"
            );
            assert!(!text.contains("111122223333"), "account id masked: {text}");
            assert!(text.contains("reasoning_by_model"), "{text}");
        }
    }
    let ergo = check("e", "us.amazon.ergo-1.0", budget, 8192).expect_err("ergo");
    assert!(ergo.reason.contains("max_tokens_by_model"), "{ergo}");
}

/// A family takes only its own kinds; Sonnet 4.6 takes both.
#[test]
fn reasoning_kind_must_match_the_family() {
    let budget = ReasoningSetting::BudgetTokens(2048);
    let effort = ReasoningSetting::Effort(ReasoningEffort::Medium);
    let err = check("m", SONNET_4_5, effort, 8192).expect_err("sonnet 4.5 effort");
    assert!(
        err.reason.ends_with("allowed kinds: budget_tokens"),
        "{err}"
    );
    for model in ["us.anthropic.claude-opus-5-5", OPUS_4_8] {
        let err = check("m", model, budget, 8192).expect_err(model);
        assert!(err.reason.ends_with("allowed kinds: effort"), "{err}");
        check("m", model, effort, 8192).expect(model);
    }
    for model in ["us.anthropic.claude-haiku-4-5-20251001-v1:0", SONNET_4_5] {
        check("m", model, budget, 8192).expect(model);
    }
    for setting in [budget, effort] {
        check("m", "us.anthropic.claude-sonnet-4-6", setting, 8192).expect("sonnet 4.6");
    }
}

/// A budget must be at least 1024 and below the request's `max_tokens`.
#[test]
fn reasoning_budget_must_sit_between_1024_and_max_tokens() {
    let at = |n| check("m", SONNET_4_5, ReasoningSetting::BudgetTokens(n), 2048);
    assert!(at(MIN_BUDGET_TOKENS - 1).is_err());
    assert!(at(MIN_BUDGET_TOKENS).is_ok());
    assert!(at(2047).is_ok());
    let err = at(2048).expect_err("equal to max_tokens");
    assert!(err.reason.contains("max_tokens (2048)"), "{err}");
}

/// Each kind renders the Converse document the Bedrock guide names.
#[test]
fn reasoning_document_shape_per_kind() {
    assert_eq!(
        json(&document(ReasoningSetting::BudgetTokens(1024))),
        serde_json::json!({"thinking": {"type": "enabled", "budget_tokens": 1024}})
    );
    for (level, text) in [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "medium"),
        (ReasoningEffort::High, "high"),
    ] {
        assert_eq!(
            json(&document(ReasoningSetting::Effort(level))),
            serde_json::json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": text}})
        );
    }
}
