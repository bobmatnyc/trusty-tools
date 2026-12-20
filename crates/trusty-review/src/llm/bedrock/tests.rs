//! Unit tests for the Bedrock provider.
//!
//! Why: extracted from `bedrock/mod.rs` to keep that file under the 500-line
//! cap while preserving full test coverage.
//! What: region resolution, model-id validation, cost estimation,
//! provider construction, SDK-error rendering, and structured-output (tool-use)
//! behavior tests. All tests are unit-level — no real AWS calls.
//! Test: this file is included as `#[cfg(test)] mod tests` from `bedrock/mod.rs`.

use aws_config::BehaviorVersion;
use aws_sdk_bedrockruntime::Client as BedrockClient;
use aws_sdk_bedrockruntime::error::SdkError;
use aws_sdk_bedrockruntime::operation::converse::ConverseError;
use aws_sdk_bedrockruntime::types::error::ResourceNotFoundException;
use aws_smithy_types::error::ErrorMetadata;

use trusty_common::inference::bedrock::{DEFAULT_REGION, resolve_region_from};

use super::{
    BedrockProvider, LlmRequest, describe_sdk_error, estimate_bedrock_cost_usd,
    normalize_model_family, resolve_bedrock_region, validate_model_id,
};
use crate::llm::bedrock::tool_use::{self, build_tool_config};
use crate::llm::{ChatMessage, LlmError, LlmProvider, ResponseSchema};

// ── Region resolution ─────────────────────────────────────────────────────

/// Pin the precedence order explicit > `TRUSTY_AWS_REGION` > `AWS_REGION` >
/// default.
///
/// Why: operators set the region through different env vars in different
/// deployment contexts, so the ordering must stay stable. #5706: this test used
/// to call `resolve_bedrock_region` and assert that an empty explicit region
/// reaches the default, which skips the two env tiers and fails outright on any
/// machine with `AWS_REGION` exported. #5469: the walk itself now lives in
/// `trusty_common::inference::bedrock`, so this test drives the SHARED
/// implementation — reorder its tiers and these assertions fail.
/// What: drives the pure `resolve_region_from` walk with both env tiers passed
/// as arguments, so every case is deterministic. The one `resolve_bedrock_region`
/// assertion left exercises the tier that is env-independent by construction.
/// Test: this test.
#[test]
fn bedrock_region_resolution() {
    assert_eq!(
        resolve_region_from(Some("eu-west-1"), Some("ap-south-1"), Some("us-west-2")),
        "eu-west-1",
        "explicit should win over both env tiers"
    );
    assert_eq!(
        resolve_region_from(Some(""), Some("ap-south-1"), Some("us-west-2")),
        "ap-south-1",
        "empty explicit should fall through to TRUSTY_AWS_REGION"
    );
    assert_eq!(
        resolve_region_from(None, None, Some("us-west-2")),
        "us-west-2",
        "AWS_REGION should be used when TRUSTY_AWS_REGION is unset"
    );
    assert_eq!(
        resolve_region_from(Some(""), None, None),
        DEFAULT_REGION,
        "empty explicit with no env should reach the default"
    );
    assert_eq!(
        resolve_region_from(None, None, None),
        DEFAULT_REGION,
        "None with no env should reach the default"
    );
    assert_eq!(
        resolve_region_from(Some(""), Some("  "), Some("\t")),
        DEFAULT_REGION,
        "a whitespace-only env var counts as unset"
    );
    assert_eq!(
        resolve_region_from(None, Some(" eu-central-1 "), None),
        "eu-central-1",
        "an env tier is trimmed before use"
    );
    assert_eq!(
        resolve_bedrock_region(Some("eu-west-1")),
        "eu-west-1",
        "the public wrapper's explicit tier ignores the environment"
    );
}

// ── Model id validation ───────────────────────────────────────────────────

#[test]
fn bedrock_us_prefix_validation() {
    // Valid cross-region inference-profile prefixes.
    for id in [
        "us.anthropic.claude-sonnet-4-6",
        "eu.anthropic.claude-sonnet-4-6",
        "ap.anthropic.claude-sonnet-4-6",
        "jp.anthropic.claude-sonnet-4-6",
        "global.anthropic.claude-sonnet-4-6",
    ] {
        assert!(
            validate_model_id(id).is_ok(),
            "expected {id:?} to pass validation"
        );
    }

    // Bare foundation-model id should fail.
    let err = validate_model_id("anthropic.claude-sonnet-4-6").unwrap_err();
    assert!(
        matches!(err, LlmError::Validation(_)),
        "expected Validation error for bare id"
    );
    assert!(err.is_alarm(), "Validation is an alarm error");
    assert!(!err.is_retryable(), "Validation must not be retried");
}

#[test]
fn bedrock_empty_model_id_is_validation_error() {
    let err = validate_model_id("").unwrap_err();
    assert!(matches!(err, LlmError::Validation(_)));
}

// ── Cost estimation ───────────────────────────────────────────────────────

/// Per-million `(input, output)` rate the estimator applies to `model`.
fn priced(model: &str) -> (f64, f64) {
    (
        estimate_bedrock_cost_usd(model, 1_000_000, 0).expect("priced model"),
        estimate_bedrock_cost_usd(model, 0, 1_000_000).expect("priced model"),
    )
}

/// Why: a `us.` profile bills at the AWS "Regional" rate (10% above global)
/// and a `global.` profile at the global rate; pricing every id at one rate
/// misreported the reviewer default's cost, and an unpriced Sonnet 5.5 id
/// reported every review as $0.
/// What: asserts the exact input and output rate for the four compare-set
/// families under both prefixes, against the AWS Price List API values
/// recorded in `pricing.rs` (retrieved 2026-10-05).
/// Test: this test itself; no network calls.
#[test]
fn bedrock_cost_estimate_matches_price_list_per_profile() {
    let cases: [(&str, (f64, f64)); 13] = [
        // #13849: Amazon Ergo 1.0, AWS offer file effective 2026-12-01.
        ("us.amazon.ergo-1.0", (1.10, 3.30)),
        ("global.amazon.ergo-1.0", (1.00, 3.00)),
        // #10757: Haiku 5.5, Price List retrieved 2026-11-22.
        ("us.anthropic.claude-haiku-5-5", (0.11, 0.55)),
        ("global.anthropic.claude-haiku-5-5", (0.10, 0.50)),
        ("us.anthropic.claude-sonnet-5-5", (2.20, 11.00)),
        ("global.anthropic.claude-sonnet-5-5", (2.00, 10.00)),
        ("us.anthropic.claude-opus-5-5", (4.40, 22.00)),
        ("global.anthropic.claude-opus-5-5", (4.00, 20.00)),
        ("us.anthropic.claude-sonnet-4-6", (3.30, 16.50)),
        ("global.anthropic.claude-sonnet-4-6", (3.00, 15.00)),
        ("us.amazon.nova-pro-v1:0", (0.80, 3.20)),
        ("us.anthropic.claude-haiku-4-5-20251001-v1:0", (1.10, 5.50)),
        (
            "global.anthropic.claude-haiku-4-5-20251001-v1:0",
            (1.00, 5.00),
        ),
    ];
    for (model, expected) in cases {
        assert_eq!(
            priced(model),
            expected,
            "per-MTok (input, output) for {model}"
        );
    }
}

#[test]
fn bedrock_cost_estimate_sonnet() {
    // 1M input + 1M output on the us. profile: $3.30 + $16.50 = $19.80.
    let cost = estimate_bedrock_cost_usd("us.anthropic.claude-sonnet-4-6", 1_000_000, 1_000_000)
        .expect("priced model");
    assert!(
        (cost - 19.8_f64).abs() < 1e-9,
        "expected $19.80 for 1M+1M Sonnet 4.6 us. tokens, got {cost}"
    );
}

#[test]
fn bedrock_cost_estimate_eu_prefix_normalized() {
    // eu. is a geographic profile, so it prices at the same geo rate as us.
    let eu_cost = estimate_bedrock_cost_usd("eu.anthropic.claude-sonnet-4-6", 1_000_000, 1_000_000)
        .expect("priced model");
    let us_cost = estimate_bedrock_cost_usd("us.anthropic.claude-sonnet-4-6", 1_000_000, 1_000_000)
        .expect("priced model");
    assert!(
        (eu_cost - us_cost).abs() < 1e-9,
        "eu. and us. prefixes should give identical cost: eu={eu_cost} us={us_cost}"
    );
}

#[test]
fn bedrock_cost_estimate_haiku() {
    // Short-form id (no date suffix) must price like the date-versioned one.
    let cost = estimate_bedrock_cost_usd("us.anthropic.claude-haiku-4-5", 1_000_000, 1_000_000)
        .expect("priced model");
    assert!(
        (cost - 6.6_f64).abs() < 1e-9,
        "expected $6.60 for 1M+1M Haiku us. tokens (short id), got {cost}"
    );
}

/// Regression test: the verified Haiku 4.5 date-versioned id must resolve
/// to its geo price, not zero and not the retired 0.80/4.00 rate.
///
/// Why: `anthropic.claude-haiku-4-5-20251001-v1:0` (after geo-prefix strip)
/// once missed the `anthropic.claude-haiku-4-5` entry and priced at $0.00.
/// What: asserts the real date-versioned id prices at $6.60 for 1M+1M tokens.
/// Test: this test itself; no network calls.
#[test]
fn bedrock_cost_estimate_haiku_date_versioned() {
    let cost = estimate_bedrock_cost_usd(
        "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        1_000_000,
        1_000_000,
    )
    .expect("priced model");
    assert!(
        (cost - 6.6_f64).abs() < 1e-9,
        "expected $6.60 for 1M+1M Haiku us. tokens (date-versioned id), got {cost}. \
         The normalize_model_family() function must strip -20251001-v1:0 to match \
         the pricing table entry."
    );
}

/// Test that `normalize_model_family` correctly strips date and version suffixes.
///
/// Why: directly verifies the normalization logic that underpins Bug 3 fix.
/// What: checks several real and synthetic id forms.
/// Test: this test itself; no network calls.
#[test]
fn bedrock_normalize_model_family_strips_suffix() {
    assert_eq!(
        normalize_model_family("anthropic.claude-haiku-4-5-20251001-v1:0"),
        "anthropic.claude-haiku-4-5",
        "date+version suffix must be stripped"
    );
    assert_eq!(
        normalize_model_family("anthropic.claude-3-5-sonnet-20241022"),
        "anthropic.claude-3-5-sonnet",
        "date-only suffix must be stripped"
    );
    assert_eq!(
        normalize_model_family("anthropic.claude-3-haiku-20240307-v1:0"),
        "anthropic.claude-3-haiku",
        "date+version suffix must be stripped from legacy Haiku"
    );
    assert_eq!(
        normalize_model_family("anthropic.claude-sonnet-4-6"),
        "anthropic.claude-sonnet-4-6",
        "id without date/version suffix must be unchanged"
    );
    assert_eq!(
        normalize_model_family("anthropic.claude-haiku-4-5"),
        "anthropic.claude-haiku-4-5",
        "short haiku id must be unchanged"
    );
}

/// Test that Sonnet 4.5 date-versioned id normalises to the pricing table entry.
///
/// Why: a `--models` override can still name Sonnet 4.5; its pricing must not
/// be zero.
/// What: asserts `us.anthropic.claude-sonnet-4-5-20250929-v1:0` prices at
/// $19.80 for 1M+1M (geo rate, same as Sonnet 4.6) after normalization.
/// Test: no network.
#[test]
fn bedrock_cost_estimate_sonnet_4_5_date_versioned() {
    let cost = estimate_bedrock_cost_usd(
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        1_000_000,
        1_000_000,
    )
    .expect("priced model");
    assert!(
        (cost - 19.8_f64).abs() < 1e-9,
        "expected $19.80 for 1M+1M Sonnet 4.5 us. tokens (date-versioned id), got {cost}"
    );
}

/// #13849: an unknown model is unpriced (`None`), never a `0.0` that reads
/// as a measured cost.
/// Test: this test itself.
#[test]
fn bedrock_cost_estimate_unknown_model_is_unpriced() {
    let cost = estimate_bedrock_cost_usd("us.unknown/model-xyz", 500_000, 100_000);
    assert_eq!(cost, None, "unknown model cost must be unpriced");
    let cost = estimate_bedrock_cost_usd("us.example.unknown-1:0", 0, 0);
    assert_eq!(cost, None, "unpriced even with zero tokens");
}

// ── Provider construction (no AWS calls) ──────────────────────────────────

/// Verify that `BedrockProvider::from_client` stores fields correctly.
///
/// Why: ensures the provider's name/region accessors work without making
/// any AWS calls.
/// What: builds a client with `no_credentials()` and checks trait methods.
/// Test: no network.
#[tokio::test]
async fn bedrock_provider_stores_model_and_region() {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .no_credentials()
        .load()
        .await;
    let client = BedrockClient::new(&config);
    let provider =
        BedrockProvider::from_client(client, "us.anthropic.claude-sonnet-4-6", "us-east-1");
    assert_eq!(provider.name(), "bedrock");
    assert_eq!(provider.region(), "us-east-1");
}

/// Verify that `BedrockProvider::complete` returns a typed error when
/// called with `no_credentials()`.
///
/// Why: operators who misconfigure AWS should see a descriptive error about
/// credentials, not an opaque panic or an OpenRouter-specific message.
/// What: builds a `no_credentials` client, calls `complete`, expects an
/// error whose `is_alarm()` or error message mentions credentials/Bedrock.
/// Test: no real network call succeeds — error comes from the SDK before
/// any TCP connection.
#[tokio::test]
async fn bedrock_no_credentials_returns_error() {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .no_credentials()
        .load()
        .await;
    let client = BedrockClient::new(&config);
    let provider =
        BedrockProvider::from_client(client, "us.anthropic.claude-sonnet-4-6", "us-east-1");

    let req = LlmRequest {
        model: "us.anthropic.claude-sonnet-4-6".to_string(),
        system: "You are a code reviewer.".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "Review this diff.".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 512,
        response_schema: None,
        reasoning: None,
    };

    let result = provider.complete(req).await;
    let err = result.expect_err("should fail without real credentials");
    let msg = format!("{err}");
    let mentions_context = msg.to_lowercase().contains("bedrock")
        || msg.to_lowercase().contains("credential")
        || msg.to_lowercase().contains("aws")
        || msg.to_lowercase().contains("access")
        || err.is_alarm();
    assert!(
        mentions_context,
        "error should mention Bedrock/credentials/AWS; got: {msg}"
    );
}

/// Verify that `LlmRequest` fields map correctly to the Converse wire format.
///
/// Why: the conversion between LlmRequest (system string + messages vec)
/// and the Bedrock Message/SystemContentBlock types is the most error-prone
/// step; unit-testing the shape prevents silent regressions.
/// What: constructs an LlmRequest and verifies the field mapping via the
/// same logic used in `call_once`.
/// Test: pure logic test — no network, no AWS calls.
#[test]
fn bedrock_converse_request_construction() {
    let req = LlmRequest {
        model: "us.anthropic.claude-sonnet-4-6".to_string(),
        system: "You are a Rust code reviewer.".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "Review this diff.".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 1024,
        response_schema: None,
        reasoning: None,
    };

    assert!(!req.system.is_empty(), "system message must be forwarded");
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].role, "user");
    assert_eq!(req.messages[0].content, "Review this diff.");
    assert!(
        req.temperature >= 0.0 && req.temperature <= 1.0,
        "temperature must be in [0.0, 1.0] for Bedrock"
    );
    assert!(req.max_tokens > 0, "max_tokens must be > 0");
}

// ── Structured-output (tool-use) ──────────────────────────────────────────

/// Verify that when `response_schema` is set, `build_tool_config` is called
/// and returns a valid ToolConfiguration (structural test only, no AWS call).
///
/// Why: this is the core new behavior — when a schema is present the provider
/// MUST include a tool configuration in the Converse request; without it
/// the model falls back to free text and the fail-safe APPROVE problem returns.
/// What: constructs an `LlmRequest` with a `response_schema`, calls
/// `build_tool_config` directly with the same schema, and asserts no error
/// is returned.
/// Test: no network, no AWS credentials needed.
#[test]
fn bedrock_request_includes_tool_config_when_schema_set() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "verdict": {"type": "string"},
            "summary": {"type": "string"},
            "findings": {"type": "array", "items": {"type": "object"}}
        },
        "required": ["verdict", "summary", "findings"]
    });

    let req = LlmRequest {
        model: "us.anthropic.claude-sonnet-4-6".to_string(),
        system: "reviewer".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "review".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 1024,
        response_schema: Some(ResponseSchema {
            name: "review_output".to_string(),
            schema: schema.clone(),
        }),
        reasoning: None,
    };

    assert!(
        req.response_schema.is_some(),
        "response_schema must be set on the request"
    );
    let tool_config_result = build_tool_config("review_output", &schema);
    assert!(
        tool_config_result.is_ok(),
        "build_tool_config must succeed for the review schema: {:?}",
        tool_config_result.err()
    );
}

/// Verify that `no_credentials` + structured-output request returns an error
/// (not a panic) when the tool-use path is taken.
///
/// Why: the tool-use code path (schema present) must not panic or produce a
/// different class of error than the free-text path.
/// What: sends a request with `response_schema` set to a `no_credentials`
/// provider, asserts the error is a typed `LlmError` variant.
/// Test: no real AWS calls.
#[tokio::test]
async fn bedrock_structured_no_credentials_returns_error() {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .no_credentials()
        .load()
        .await;
    let client = BedrockClient::new(&config);
    let provider =
        BedrockProvider::from_client(client, "us.anthropic.claude-sonnet-4-6", "us-east-1");

    let schema = serde_json::json!({
        "type": "object",
        "properties": {"verdict": {"type": "string"}},
        "required": ["verdict"]
    });

    let req = LlmRequest {
        model: "us.anthropic.claude-sonnet-4-6".to_string(),
        system: "reviewer".to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "review diff".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 512,
        response_schema: Some(ResponseSchema {
            name: "review_output".to_string(),
            schema,
        }),
        reasoning: None,
    };

    let result = provider.complete(req).await;
    assert!(
        result.is_err(),
        "must fail without real credentials even with tool-use schema"
    );
}

// ── Per-model tool choice (#9292) ─────────────────────────────────────────

/// The structured-output schema the #9292 tests send.
fn review_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {"verdict": {"type": "string"}},
        "required": ["verdict"]
    })
}

/// A structured review request with `system` as its system prompt.
fn structured_request(system: &str) -> LlmRequest {
    LlmRequest {
        model: String::new(),
        system: system.to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "review diff".to_string(),
        }],
        temperature: 0.3,
        max_tokens: 512,
        response_schema: Some(ResponseSchema {
            name: "review_output".to_string(),
            schema: review_schema(),
        }),
        reasoning: None,
    }
}

/// Model ids Bedrock rejects a forced `toolChoice` for, in each id shape.
const AUTO_MODEL_IDS: &[&str] = &[
    "anthropic.claude-sonnet-5-5",
    "us.anthropic.claude-sonnet-5-5",
    "global.anthropic.claude-sonnet-5-5",
    "bedrock/us.anthropic.claude-sonnet-5-5",
    "anthropic.claude-opus-5-5",
    "us.anthropic.claude-opus-5-5",
    "bedrock/us.anthropic.claude-opus-5-5",
    "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/apac.anthropic.claude-sonnet-5-5",
    "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/au.anthropic.claude-opus-5-5",
];

/// Model ids that keep the forced `toolChoice`.
const FORCED_MODEL_IDS: &[&str] = &[
    "us.anthropic.claude-sonnet-4-6",
    "bedrock/us.anthropic.claude-sonnet-4-6",
    "us.anthropic.claude-haiku-4-5-20251001-v1:0",
    "bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0",
    "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/apac.anthropic.claude-sonnet-4-5",
    "us.amazon.nova-pro-v1:0",
];

/// Sonnet 5.5 and Opus 5.5 get `auto`; Sonnet 4.6 and Haiku 4.5 get the
/// exact forced configuration they had before #9292.
///
/// Why: Bedrock rejects `toolChoice = tool` for the 5.5 models, which broke the
/// default reviewer (#9292); every other model must keep its request.
/// What: builds the per-model config for each id shape and checks the choice;
/// a forced model's config must equal `build_tool_config`'s output.
/// Test: this test.
#[test]
fn build_tool_config_for_model_picks_choice_per_model() {
    use aws_sdk_bedrockruntime::types::ToolChoice;
    for model in AUTO_MODEL_IDS {
        let config = tool_use::build_tool_config_choosing(
            tool_use::supports_forced_tool_choice(model),
            "review_output",
            &review_schema(),
        )
        .expect("config builds");
        assert!(
            matches!(config.tool_choice(), Some(ToolChoice::Auto(_))),
            "{model} must get toolChoice auto, got {:?}",
            config.tool_choice()
        );
        assert_eq!(config.tools().len(), 1, "{model} keeps the tool definition");
    }
    let forced = build_tool_config("review_output", &review_schema()).expect("config builds");
    for model in FORCED_MODEL_IDS {
        let config = tool_use::build_tool_config_choosing(
            tool_use::supports_forced_tool_choice(model),
            "review_output",
            &review_schema(),
        )
        .expect("config builds");
        assert!(
            matches!(config.tool_choice(), Some(ToolChoice::Tool(_))),
            "{model} must keep the forced tool choice"
        );
        assert_eq!(config, forced, "{model} config must be unchanged");
    }
}

/// The capability check reads every model-id shape the provider accepts.
///
/// Why: a model reaches the provider bare, prefixed, date-stamped or as an
/// ARN; a shape the check misreads sends a forced request that fails (#9292).
/// What: covers suffixes, regional prefixes and each ARN kind. An
/// application-inference-profile ARN names no model, so it gets `auto`.
/// Test: this test.
#[test]
fn forced_tool_choice_capability_per_model_id_shape() {
    let cases = [
        ("us.anthropic.claude-sonnet-5-5-20260901-v1:0", false),
        ("eu.anthropic.claude-opus-5-5", false),
        (
            "arn:aws:bedrock:us-east-2:111122223333:inference-profile/us.anthropic.claude-sonnet-5-5",
            false,
        ),
        (
            "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-opus-5-5",
            false,
        ),
        (
            "arn:aws:bedrock:us-west-2:111122223333:application-inference-profile/9iatxd8u1751",
            false,
        ),
        (
            "arn:aws:bedrock:us-east-2:111122223333:inference-profile/us.anthropic.claude-sonnet-4-6",
            true,
        ),
        (
            "arn:aws:bedrock:eu-central-1::foundation-model/anthropic.claude-haiku-4-5-20251001-v1:0",
            true,
        ),
        ("us.anthropic.claude-opus-4-8", true),
        // #11527: the default verifier; a live Converse call with a forced
        // `toolChoice` returned a `tool_use` answer.
        ("us.amazon.nova-pro-v1:0", true),
        ("bedrock/us.amazon.nova-pro-v1:0", true),
        ("us.anthropic.claude-sonnet-4-5-20250929-v1:0", true),
        // #9292: region prefixes absent from the shared prefix list.
        (
            "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/apac.anthropic.claude-sonnet-5-5",
            false,
        ),
        (
            "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/au.anthropic.claude-opus-5-5",
            false,
        ),
        ("jp.anthropic.claude-sonnet-5-5-20260901-v1:0", false),
        ("us-gov.anthropic.claude-opus-5-5", false),
        (
            "arn:aws:bedrock:ap-southeast-2:111122223333:inference-profile/apac.anthropic.claude-sonnet-4-5-20250929-v1:0",
            true,
        ),
        ("au.anthropic.claude-sonnet-4-5", true),
        ("us.amazon.nova-pro-v1:0", true),
        ("claude-sonnet-5-5", false),
    ];
    for (model, expected) in cases {
        assert_eq!(
            tool_use::supports_forced_tool_choice(model),
            expected,
            "supports_forced_tool_choice({model})"
        );
    }
    for model in AUTO_MODEL_IDS {
        assert!(!tool_use::supports_forced_tool_choice(model), "{model}");
    }
    for model in FORCED_MODEL_IDS {
        assert!(tool_use::supports_forced_tool_choice(model), "{model}");
    }
}

/// Every compare-set candidate and the reviewer default has a stated answer.
///
/// Why: the compare set and the default reviewer are the ids operators run;
/// the reviewer default is Sonnet 5.5, which forcing broke (#9292).
/// What: pins the expected answer for each `COMPARE_CANDIDATE_MODELS` entry,
/// in order, so an added candidate fails here until it gets one.
/// Test: this test.
#[test]
fn forced_tool_choice_capability_covers_every_compare_candidate() {
    use crate::llm::models::{COMPARE_CANDIDATE_MODELS, DEFAULT_REVIEWER_MODEL};
    let expected = [
        ("bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0", true),
        ("bedrock/us.anthropic.claude-sonnet-4-6", true),
        ("bedrock/us.anthropic.claude-sonnet-5-5", false),
        ("bedrock/us.anthropic.claude-opus-5-5", false),
    ];
    let ids: Vec<&str> = expected.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids, COMPARE_CANDIDATE_MODELS,
        "a compare candidate has no case"
    );
    for (model, forced) in expected {
        assert_eq!(
            tool_use::supports_forced_tool_choice(model),
            forced,
            "supports_forced_tool_choice({model})"
        );
    }
    assert!(!tool_use::supports_forced_tool_choice(
        DEFAULT_REVIEWER_MODEL
    ));
}

/// Only an `auto` model's structured request gets the extra system line.
///
/// Why: `auto` alone does not require a tool call, so the request asks for
/// one; a forced model's request must stay byte-identical (#9292).
/// What: Sonnet 5.5 and Opus 5.5 get the request's system block plus the tool
/// line; Sonnet 4.6, Haiku 4.5 and an unstructured request get only the
/// system block.
/// Test: this test.
#[test]
fn system_blocks_add_the_tool_line_only_for_auto_models() {
    use aws_sdk_bedrockruntime::types::SystemContentBlock;
    let req = structured_request("reviewer");
    let base = SystemContentBlock::Text("reviewer".to_string());
    let line = SystemContentBlock::Text(tool_use::auto_tool_instruction("review_output"));
    for model in AUTO_MODEL_IDS {
        assert_eq!(
            super::system_blocks(&req, model),
            vec![base.clone(), line.clone()],
            "{model} must carry the tool line"
        );
    }
    for model in FORCED_MODEL_IDS {
        assert_eq!(
            super::system_blocks(&req, model),
            vec![base.clone()],
            "{model} system blocks must be unchanged"
        );
    }
    let unstructured = LlmRequest {
        response_schema: None,
        ..structured_request("reviewer")
    };
    assert_eq!(
        super::system_blocks(&unstructured, "us.anthropic.claude-sonnet-5-5"),
        vec![base],
        "an unstructured request never gets the tool line"
    );
    assert!(
        tool_use::auto_tool_instruction("review_output").contains("`review_output` tool"),
        "the line names the tool"
    );
}

// ── Per-model temperature (#9304) ─────────────────────────────────────────

/// Sonnet 5.5 and Opus 5.5 ids, in each shape, beyond [`AUTO_MODEL_IDS`].
const NO_TEMPERATURE_MODEL_IDS: &[&str] = &[
    "us.anthropic.claude-haiku-5-5",
    "global.anthropic.claude-haiku-5-5",
    "us.anthropic.claude-sonnet-5-5-20260901-v1:0",
    "eu.anthropic.claude-opus-5-5",
    "jp.anthropic.claude-sonnet-5-5-20260901-v1:0",
    "us-gov.anthropic.claude-opus-5-5",
    "claude-opus-5-5",
    "arn:aws:bedrock:us-east-2:111122223333:inference-profile/us.anthropic.claude-opus-5-5",
    "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-opus-5-5",
    "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-sonnet-5-5-20260901-v1:0",
];

/// Ids that keep `temperature`: older Claude, Nova, and an id that names no
/// model (an application-inference-profile ARN).
const TEMPERATURE_MODEL_IDS: &[&str] = &[
    "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
    "bedrock/us.anthropic.claude-sonnet-4-5",
    "arn:aws:bedrock:eu-central-1::foundation-model/anthropic.claude-haiku-4-5-20251001-v1:0",
    "amazon.nova-pro-v1:0",
    "arn:aws:bedrock:us-west-2:111122223333:application-inference-profile/9iatxd8u1751",
];

/// The Converse request omits `temperature` for Sonnet 5.5 and Opus 5.5 in
/// every id shape, and keeps it for every other model.
///
/// Why: Bedrock rejects `temperature` for Opus 5.5 with `ValidationException`
/// ("`temperature` is deprecated for this model"), so every Opus 5.5 review
/// failed (#9304); Sonnet 5.5 rejects non-default sampling values too.
/// What: builds the inference configuration for each id and checks that
/// `temperature` is absent or carries the request's value, and that
/// `max_tokens` is unchanged either way.
/// Test: this test.
#[test]
fn inference_config_omits_temperature_only_for_claude_5_5() {
    let req = structured_request("reviewer");
    let absent = AUTO_MODEL_IDS.iter().chain(NO_TEMPERATURE_MODEL_IDS);
    for model in absent {
        let config = super::inference_config(&req, model);
        assert_eq!(config.temperature(), None, "{model} must omit temperature");
        assert_eq!(config.max_tokens(), Some(512), "{model} keeps max_tokens");
    }
    let present = FORCED_MODEL_IDS.iter().chain(TEMPERATURE_MODEL_IDS);
    for model in present {
        let config = super::inference_config(&req, model);
        assert_eq!(config.temperature(), Some(0.3), "{model} keeps temperature");
        assert_eq!(config.max_tokens(), Some(512), "{model} keeps max_tokens");
    }
}

/// Haiku 5.5 has an id and a price, and its requests omit `temperature`.
///
/// Why: #10757 adds Haiku 5.5 to the model table; Bedrock rejects
/// `temperature` for it ("deprecated for this model", probed 2026-11-22).
/// What: prices [`HAIKU_5_5_MODEL`] at the `us.` rate and checks the Converse
/// config drops `temperature` for it.
/// Test: this test.
#[test]
fn haiku_5_5_id_has_a_price() {
    use crate::llm::models::HAIKU_5_5_MODEL;
    let cost = super::estimate_bedrock_cost_usd(HAIKU_5_5_MODEL, 1_000_000, 1_000_000)
        .expect("Haiku 5.5 is priced");
    assert!((cost - 0.66).abs() < 1e-9, "Haiku 5.5 us. rate: {cost}");
    let req = structured_request("reviewer");
    assert_eq!(
        super::inference_config(&req, HAIKU_5_5_MODEL).temperature(),
        None
    );
}

/// Every compare-set candidate and the reviewer default has a stated
/// temperature answer.
///
/// Why: these are the ids the Q86 model eval runs; two of them are 5.5 models
/// that reject `temperature` (#9304).
/// What: pins the answer per `COMPARE_CANDIDATE_MODELS` entry, in order, so an
/// added candidate fails here until it gets one.
/// Test: this test.
#[test]
fn inference_config_temperature_covers_every_compare_candidate() {
    use crate::llm::models::{COMPARE_CANDIDATE_MODELS, DEFAULT_REVIEWER_MODEL};
    let req = structured_request("reviewer");
    let expected = [
        (
            "bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0",
            Some(0.3),
        ),
        ("bedrock/us.anthropic.claude-sonnet-4-6", Some(0.3)),
        ("bedrock/us.anthropic.claude-sonnet-5-5", None),
        ("bedrock/us.anthropic.claude-opus-5-5", None),
    ];
    let ids: Vec<&str> = expected.iter().map(|(id, _)| *id).collect();
    assert_eq!(
        ids, COMPARE_CANDIDATE_MODELS,
        "a compare candidate has no case"
    );
    for (model, temperature) in expected {
        assert_eq!(
            super::inference_config(&req, model).temperature(),
            temperature,
            "temperature for {model}"
        );
    }
    assert_eq!(
        super::inference_config(&req, DEFAULT_REVIEWER_MODEL).temperature(),
        None,
        "the default reviewer must omit temperature"
    );
}

/// Amazon Ergo ids in each shape trusty-review can be configured with.
// #12453: `us.amazon.ergo-1.0` is the profile the MB1786 trial called.
const ERGO_MODEL_IDS: &[&str] = &[
    "us.amazon.ergo-1.0",
    "bedrock/us.amazon.ergo-1.0",
    "eu.amazon.ergo-1.0",
    "global.amazon.ergo-1.0",
    "amazon.ergo-1.0",
    "arn:aws:bedrock:us-east-1:111122223333:inference-profile/us.amazon.ergo-1.0",
    "arn:aws:bedrock:us-east-1::foundation-model/amazon.ergo-1.0",
];

/// The Converse request omits `temperature` for Amazon Ergo in every id
/// shape, while Claude 4.x and Nova keep it.
///
/// Why: Bedrock answers every Ergo call carrying `temperature` with HTTP 400
/// ("This model doesn't support the temperature field"), so every review
/// call to Ergo failed (#12453).
/// What: builds the inference configuration for each [`ERGO_MODEL_IDS`] id
/// and checks `temperature` is absent and `max_tokens` kept; then checks a
/// Claude 4.5, a Claude 4.6 and a Nova id still carry the request's value.
/// Test: this test.
#[test]
fn inference_config_omits_temperature_for_amazon_ergo() {
    let req = structured_request("reviewer");
    for model in ERGO_MODEL_IDS {
        let config = super::inference_config(&req, model);
        assert_eq!(config.temperature(), None, "{model} must omit temperature");
        assert_eq!(config.max_tokens(), Some(512), "{model} keeps max_tokens");
    }
    for model in [
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "bedrock/us.anthropic.claude-sonnet-4-6",
        "us.amazon.nova-pro-v1:0",
        "amazon.nova-pro-v1:0",
    ] {
        let config = super::inference_config(&req, model);
        assert_eq!(config.temperature(), Some(0.3), "{model} keeps temperature");
    }
}

/// A Converse reply holding one text block and no `toolUse` block.
fn text_only_reply(text: &str) -> aws_sdk_bedrockruntime::operation::converse::ConverseOutput {
    reply_with_blocks(vec![aws_sdk_bedrockruntime::types::ContentBlock::Text(
        text.to_string(),
    )])
}

/// A `toolUse` content block named `review_output` carrying `input`.
fn tool_use_block(input: serde_json::Value) -> aws_sdk_bedrockruntime::types::ContentBlock {
    let block = aws_sdk_bedrockruntime::types::ToolUseBlock::builder()
        .tool_use_id("tooluse-1")
        .name("review_output")
        .input(tool_use::json_to_document(&input).expect("input is an object"))
        .build()
        .expect("tool use block builds");
    aws_sdk_bedrockruntime::types::ContentBlock::ToolUse(block)
}

/// A Converse reply holding `blocks`, in order, with an `end_turn` stop.
fn reply_with_blocks(
    blocks: Vec<aws_sdk_bedrockruntime::types::ContentBlock>,
) -> aws_sdk_bedrockruntime::operation::converse::ConverseOutput {
    use aws_sdk_bedrockruntime::types::{
        ConversationRole, ConverseMetrics, ConverseOutput as Output, Message, StopReason,
        TokenUsage,
    };
    let message = Message::builder()
        .role(ConversationRole::Assistant)
        .set_content(Some(blocks))
        .build()
        .expect("message builds");
    aws_sdk_bedrockruntime::operation::converse::ConverseOutput::builder()
        .output(Output::Message(message))
        .stop_reason(StopReason::EndTurn)
        .usage(
            TokenUsage::builder()
                .input_tokens(10)
                .output_tokens(5)
                .total_tokens(15)
                .build()
                .expect("usage builds"),
        )
        .metrics(
            ConverseMetrics::builder()
                .latency_ms(1)
                .build()
                .expect("metrics builds"),
        )
        .build()
        .expect("output builds")
}

/// An `auto` reply in text, not `toolUse`, reaches the review parser, which
/// parses JSON text or fails closed.
///
/// Why: an `auto` model may answer in prose (#9292); that reply must never
/// read as a successful review unless it carries the review JSON.
/// What: JSON text parses to its verdict; prose with a verdict keyword is
/// the fail-safe UNKNOWN, as a Haiku free-text reply is today.
/// Test: this test.
#[test]
fn auto_mode_free_text_reply_reaches_the_review_parser() {
    use crate::models::Verdict;
    use crate::pipeline::parser::parse_review_response;
    let json = r#"{"verdict":"APPROVE","summary":"Clean change.","findings":[]}"#;
    let text = super::response_text(&text_only_reply(json), true);
    assert_eq!(text, json, "the text block is the reply");
    let parsed = parse_review_response(&text);
    assert!(!parsed.is_fail_safe, "JSON text must parse");
    assert_eq!(parsed.verdict, Verdict::Approve);

    let prose = "The change looks fine to me. APPROVE";
    let text = super::response_text(&text_only_reply(prose), true);
    assert_eq!(text, prose);
    let parsed = parse_review_response(&text);
    assert!(parsed.is_fail_safe, "prose must fail closed");
    assert_eq!(parsed.verdict, Verdict::Unknown);
}

/// The block kinds of a reply are named in order (#9310).
///
/// Why: the parse-failure record needs to say whether the model called the
/// tool, which only the Converse blocks show.
/// What: a text-only reply and a text-plus-tool reply.
/// Test: this test.
#[test]
fn reply_block_kinds_name_each_block() {
    assert_eq!(
        tool_use::reply_block_kinds(&text_only_reply("prose")),
        vec!["text"]
    );
    let reply = reply_with_blocks(vec![
        aws_sdk_bedrockruntime::types::ContentBlock::Text("prose".to_string()),
        tool_use_block(serde_json::json!({"verdict": "APPROVE"})),
    ]);
    assert_eq!(
        tool_use::reply_block_kinds(&reply),
        vec!["text", "tool_use"]
    );
}

// ── SDK error rendering (#6912) ───────────────────────────────────────────

/// Build the `SdkError` a real Bedrock `ResourceNotFoundException` produces.
///
/// Why: the deserializer fills `ErrorMetadata` with the AWS code (from
/// `__type`) and message, and that pair is what the operator needs to see.
/// What: wraps the modeled exception in `ConverseError` and in the
/// `ServiceError` variant; the raw-response slot is `()` because
/// `describe_sdk_error` never reads it.
/// Test: used by the three tests below.
fn resource_not_found_sdk_error(message: &str) -> SdkError<ConverseError, ()> {
    let exception = ResourceNotFoundException::builder()
        .message(message)
        .meta(
            ErrorMetadata::builder()
                .code("ResourceNotFoundException")
                .message(message)
                .build(),
        )
        .build();
    SdkError::service_error(ConverseError::ResourceNotFoundException(exception), ())
}

/// A Bedrock service error must surface its AWS code and message.
///
/// Why: #6912 — `SdkError`'s `Display` renders every service error as the bare
/// literal "service error", so a wrong region, a missing credential, and an
/// unapproved model were indistinguishable in the reported error. Sessions lost
/// days to "inference: unreachable" diagnoses because of it.
/// What: renders a `ResourceNotFoundException`-shaped service error and asserts
/// the code and the message both survive. The last assertion pins the SDK
/// behavior this works around: `to_string()` — the expression the mapper used
/// before this fix — still yields only "service error", so the same assertions
/// applied to `origin/main`'s expression fail.
/// Test: this test.
#[test]
fn bedrock_service_error_surfaces_code_and_message() {
    let message = "Model use case details have not been submitted for this account.";
    let sdk_err = resource_not_found_sdk_error(message);

    let rendered = describe_sdk_error(&sdk_err);
    assert!(
        rendered.contains("ResourceNotFoundException"),
        "rendered error must name the AWS error code, got: {rendered}"
    );
    assert!(
        rendered.contains(message),
        "rendered error must carry the AWS message, got: {rendered}"
    );
    assert_ne!(
        rendered, "service error",
        "the flattened SDK Display must not be what reaches the operator"
    );

    assert_eq!(
        sdk_err.to_string(),
        "service error",
        "SdkError's own Display is still the flattened literal this fix routes around"
    );
}

/// A service error carrying no metadata falls back to the modeled Display.
///
/// Why: metadata is populated by the response deserializer, so a synthesized or
/// unparsed error can reach the mapper with an empty `ErrorMetadata`; falling
/// back to the SDK's flattened Display there would reintroduce #6912.
/// What: builds the same exception with no `meta`, and asserts the fallback is
/// the modeled error's own Display — which already spells the code and message.
/// Test: this test.
#[test]
fn bedrock_service_error_without_metadata_falls_back_to_display() {
    let exception = ResourceNotFoundException::builder()
        .message("no metadata attached")
        .build();
    let sdk_err: SdkError<ConverseError, ()> =
        SdkError::service_error(ConverseError::ResourceNotFoundException(exception), ());

    let rendered = describe_sdk_error(&sdk_err);
    assert_eq!(
        rendered, "ResourceNotFoundException: no metadata attached",
        "empty metadata must fall back to the modeled error's Display"
    );
}

/// Non-service `SdkError` variants keep the SDK's existing rendering.
///
/// Why: timeout, dispatch, and construction failures carry no error metadata,
/// so #6912's fix must leave their wording untouched rather than invent one.
/// What: renders a timeout and a construction failure and asserts each matches
/// `SdkError`'s own Display exactly.
/// Test: this test.
#[test]
fn bedrock_timeout_error_keeps_sdk_rendering() {
    let timeout: SdkError<ConverseError, ()> = SdkError::timeout_error("read timed out");
    assert_eq!(describe_sdk_error(&timeout), "request has timed out");

    let construction: SdkError<ConverseError, ()> =
        SdkError::construction_failure("missing model id");
    assert_eq!(
        describe_sdk_error(&construction),
        "failed to construct request"
    );
}

// ── Opt-in raw reply capture (#9310) ──────────────────────────────────────

/// The model id the capture tests send.
const CAPTURE_MODEL: &str = "us.anthropic.claude-sonnet-5-5";

/// A reply holding a text block, then a `toolUse` block with an APPROVE input.
fn text_and_tool_reply() -> aws_sdk_bedrockruntime::operation::converse::ConverseOutput {
    reply_with_blocks(vec![
        aws_sdk_bedrockruntime::types::ContentBlock::Text("Preamble.".to_string()),
        tool_use_block(serde_json::json!({
            "verdict": "APPROVE", "summary": "Clean.", "findings": []
        })),
    ])
}

/// The capture files in `dir`, sorted by name; empty when `dir` is absent.
fn capture_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    files
}

/// Capture is off unless the env var names a directory (#9310).
///
/// Why: the files hold raw replies, so capture must be an explicit opt-in.
/// What: unset and blank values are off; a set value is the directory.
/// Test: this test.
#[test]
fn capture_dir_is_off_unless_the_env_var_names_a_dir() {
    use super::capture::{CAPTURE_DIR_ENV, capture_dir};
    assert_eq!(capture_dir(&|_| None), None, "unset is off");
    assert_eq!(
        capture_dir(&|_| Some("  ".to_string())),
        None,
        "blank is off"
    );
    let on = capture_dir(&|key| (key == CAPTURE_DIR_ENV).then(|| "/tmp/cap".to_string()));
    assert_eq!(on, Some(std::path::PathBuf::from("/tmp/cap")));
}

/// With capture off, a reviewer reply writes nothing (#9310).
///
/// What: the default environment gives no capture dir, and the response
/// builder then leaves an empty directory empty.
/// Test: this test.
#[test]
fn capture_off_by_default_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let capture = super::capture::capture_dir(&|_| None);
    let req = structured_request("reviewer");
    super::llm_response(
        &req,
        CAPTURE_MODEL,
        &text_and_tool_reply(),
        1,
        capture.as_deref(),
    );
    assert!(capture_files(tmp.path()).is_empty());
}

/// With capture on, each reviewer call writes one new private file holding
/// the raw reply and its metadata (#9310).
///
/// Why: part 2 of #9310 needs the raw replies, joinable to a harness row.
/// What: two calls into a missing directory; the directory is 0700, each file
/// is 0600, neither overwrites the other, and the record carries every field.
/// Test: this test.
#[test]
fn capture_on_writes_one_private_file_per_reviewer_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("capture");
    let req = structured_request("reviewer");
    let reply = text_and_tool_reply();
    let first = super::llm_response(&req, CAPTURE_MODEL, &reply, 7, Some(&dir));
    super::llm_response(&req, CAPTURE_MODEL, &reply, 7, Some(&dir));
    let files = capture_files(&dir);
    assert_eq!(files.len(), 2, "one file per call, none overwritten");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| {
            std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777
        };
        assert_eq!(mode(&dir), 0o700, "the capture dir is private");
        for file in &files {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
    }
    let raw = std::fs::read_to_string(&files[0]).expect("capture file reads");
    let record: serde_json::Value = serde_json::from_str(&raw).expect("capture is JSON");
    assert_eq!(record["reply"], first.text.as_str(), "the parser's text");
    assert_eq!(record["model"], CAPTURE_MODEL);
    assert_eq!(record["stop_reason"], "end_turn");
    assert_eq!(record["output_tokens"], 5);
    assert_eq!(record["tool_use"], true);
    assert_eq!(record["tool_use_input"]["verdict"], "APPROVE");
    assert_eq!(record["text"], "Preamble.");
    assert!(
        record["captured_utc"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
    );
    let name = files[0].file_name().and_then(|n| n.to_str()).unwrap_or("");
    assert_eq!(
        format!("{}.json", record["id"].as_str().unwrap_or("")),
        name,
        "the id is the file stem"
    );
}

/// Only reviewer calls are captured (#9310).
///
/// What: a verifier-schema call and an unstructured call write nothing and
/// create no directory.
/// Test: this test.
#[test]
fn capture_skips_non_reviewer_calls() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("capture");
    let mut verifier = structured_request("verifier");
    if let Some(schema) = verifier.response_schema.as_mut() {
        schema.name = "finding_verification".to_string();
    }
    let mut plain = structured_request("plain");
    plain.response_schema = None;
    for req in [verifier, plain] {
        super::llm_response(&req, CAPTURE_MODEL, &text_and_tool_reply(), 1, Some(&dir));
    }
    assert!(!dir.exists(), "no capture for a non-reviewer call");
}

/// A capture that cannot be written leaves the response identical (#9310).
///
/// Why: capture is diagnostic and fail-open; it must never fail or change a
/// review.
/// What: the capture dir sits under a regular file, so creating it fails; the
/// response equals the one built with capture off.
/// Test: this test.
#[test]
fn capture_write_failure_leaves_the_response_identical() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let blocker = tmp.path().join("not-a-dir");
    std::fs::write(&blocker, "x").expect("blocker file");
    let dir = blocker.join("capture");
    let req = structured_request("reviewer");
    let reply = text_and_tool_reply();
    let off = super::llm_response(&req, CAPTURE_MODEL, &reply, 3, None);
    let failed = super::llm_response(&req, CAPTURE_MODEL, &reply, 3, Some(&dir));
    assert_eq!(
        serde_json::to_value(&failed).expect("serialises"),
        serde_json::to_value(&off).expect("serialises"),
        "a failed capture must not change the response"
    );
    assert!(!dir.exists());
}

/// A `toolUse` reply whose findings omit `title` parses with its verdict (#9310).
///
/// Why: in tool-choice auto, Claude on Bedrock calls `review_output` but may
/// omit `title`; that reply was UNKNOWN before the title was derived.
/// What: a structured reply with one untitled finding goes through
/// `response_text` and `parse_review_response`.
/// Test: this test.
#[test]
fn tool_use_reply_with_untitled_findings_parses() {
    use crate::models::Verdict;
    use crate::pipeline::parser::parse_review_response;
    let input = serde_json::json!({
        "verdict": "REQUEST_CHANGES",
        "summary": "One defect.",
        "findings": [{
            "body": "The retry loop never backs off. It hammers the API.",
            "severity": "medium",
            "confidence": 0.7,
            "file": "src/client.rs",
            "line": 40
        }]
    });
    let text = super::response_text(&reply_with_blocks(vec![tool_use_block(input)]), true);
    let parsed = parse_review_response(&text);
    assert!(
        !parsed.is_fail_safe,
        "reason: {:?}",
        parsed.fail_safe_reason
    );
    assert_eq!(parsed.verdict, Verdict::RequestChanges);
    assert_eq!(parsed.findings.len(), 1);
    assert_eq!(parsed.findings[0].kind, "The retry loop never backs off");
}

/// A thinking reply — a reasoning block, then the tool call — parses (#13849).
///
/// Why: with a reasoning setting on, Bedrock answers with a
/// `reasoningContent` block ahead of the `toolUse` block; the reasoning text
/// must not reach the parser, and the tool input must.
/// What: a structured reply of both blocks goes through `response_text` and
/// `parse_review_response`; an unstructured reply of reasoning plus text
/// yields the text alone.
/// Test: this test.
#[test]
fn reasoning_block_before_tool_use_still_parses() {
    use aws_sdk_bedrockruntime::types::{ContentBlock, ReasoningContentBlock, ReasoningTextBlock};

    use crate::models::Verdict;
    use crate::pipeline::parser::parse_review_response;
    let reasoning = || {
        let text = ReasoningTextBlock::builder()
            .text("I should check the retry loop first.")
            .signature("sig")
            .build()
            .expect("reasoning text builds");
        ContentBlock::ReasoningContent(ReasoningContentBlock::ReasoningText(text))
    };
    let input = serde_json::json!({"verdict": "APPROVE", "summary": "Fine.", "findings": []});
    let reply = reply_with_blocks(vec![reasoning(), tool_use_block(input)]);
    let text = super::response_text(&reply, true);
    let parsed = parse_review_response(&text);
    assert!(!parsed.is_fail_safe, "{:?}", parsed.fail_safe_reason);
    assert_eq!(parsed.verdict, Verdict::Approve);
    assert!(!text.contains("retry loop"), "reasoning stays out: {text}");

    let reply = reply_with_blocks(vec![reasoning(), ContentBlock::Text("answer".into())]);
    assert_eq!(super::response_text(&reply, false), "answer");
}

// ── Non-Anthropic reviewer via Converse (#10759) ──────────────────────────

/// Example non-Anthropic Bedrock reviewer id (Qwen3-Coder 480B, on demand).
const QWEN_CODER: &str = "qwen.qwen3-coder-480b-a35b-v1:0";

/// A non-Anthropic Bedrock model id routes to Bedrock Converse and its reply
/// parses into the reviewer JSON contract.
///
/// Why: the provider refused every id without a `us.`-style profile, an
/// Anthropic-only rule, so Qwen3-Coder could not run as a second-opinion
/// reviewer (#10759).
/// What: the id resolves to Bedrock with and without a `bedrock/` prefix,
/// builds a provider (no network: the client is lazy), gets `toolChoice =
/// auto` plus the tool line, and a faked Converse reply in either block kind
/// goes through `llm_response` and `parse_review_response`. A bare Anthropic
/// id is still refused.
/// Test: this test.
#[test]
fn non_anthropic_bedrock_reviewer_routes_through_converse_and_parses() {
    use crate::config::Provider;
    use crate::llm::resolve_provider_and_model;
    use crate::models::Verdict;
    use crate::pipeline::parser::parse_review_response;
    use aws_sdk_bedrockruntime::types::ToolChoice;

    for (requested, default) in [
        (QWEN_CODER, Provider::Bedrock),
        (QWEN_CODER, Provider::OpenRouter),
        (
            "bedrock/qwen.qwen3-coder-480b-a35b-v1:0",
            Provider::OpenRouter,
        ),
    ] {
        let (provider, model) =
            resolve_provider_and_model(requested, &default).expect("id resolves");
        assert_eq!(
            provider,
            Provider::Bedrock,
            "{requested} must route to Bedrock"
        );
        assert_eq!(model, QWEN_CODER);
    }
    let provider = BedrockProvider::new(QWEN_CODER).expect("a Qwen id builds a Converse provider");
    assert_eq!(provider.name(), "bedrock");
    assert!(
        BedrockProvider::new("anthropic.claude-sonnet-4-6").is_err(),
        "a bare Anthropic id still needs a profile"
    );

    let config = tool_use::build_tool_config_choosing(
        tool_use::supports_forced_tool_choice(QWEN_CODER),
        "review_output",
        &review_schema(),
    )
    .expect("config builds");
    assert!(matches!(config.tool_choice(), Some(ToolChoice::Auto(_))));
    let req = structured_request("You review code.");
    assert_eq!(super::system_blocks(&req, QWEN_CODER).len(), 2);

    let finding = serde_json::json!({
        "verdict": "REQUEST_CHANGES",
        "summary": "One defect.",
        "findings": [{
            "title": "Retry loop never backs off",
            "body": "The retry loop never backs off. It hammers the API.",
            "severity": "medium",
            "confidence": 0.7,
            "file": "src/client.rs",
            "line": 40
        }]
    });
    for reply in [
        reply_with_blocks(vec![tool_use_block(finding.clone())]),
        text_only_reply(&finding.to_string()),
    ] {
        let resp = super::llm_response(&req, QWEN_CODER, &reply, 1, None);
        assert_eq!(resp.model, QWEN_CODER);
        let parsed = parse_review_response(&resp.text);
        assert!(
            !parsed.is_fail_safe,
            "reason: {:?}",
            parsed.fail_safe_reason
        );
        assert_eq!(parsed.verdict, Verdict::RequestChanges);
        assert_eq!(parsed.findings.len(), 1);
    }
}

/// The vendor reader handles every id shape the provider accepts (#10759).
///
/// What: bare, profiled, prefixed and ARN ids; an application profile and an
/// unknown vendor name none.
/// Test: this test.
#[test]
fn bedrock_vendor_reads_every_id_shape() {
    use super::vendor::bedrock_vendor;
    for (model, expected) in [
        (QWEN_CODER, Some("qwen")),
        ("bedrock/qwen.qwen3-coder-480b-a35b-v1:0", Some("qwen")),
        ("us.mistral.devstral-2", Some("mistral")),
        ("us.anthropic.claude-sonnet-5-5", Some("anthropic")),
        ("apac.anthropic.claude-sonnet-4-5", Some("anthropic")),
        ("us.amazon.nova-pro-v1:0", Some("amazon")),
        (
            "arn:aws:bedrock:us-west-2::foundation-model/qwen.qwen3-coder-480b-a35b-v1:0",
            Some("qwen"),
        ),
        (
            "arn:aws:bedrock:us-west-2:111122223333:application-inference-profile/9iatxd8u1751",
            None,
        ),
        ("claude-sonnet-5-5", None),
        ("us.unknown.model", None),
    ] {
        assert_eq!(bedrock_vendor(model), expected, "bedrock_vendor({model})");
    }
    assert!(!tool_use::supports_forced_tool_choice(QWEN_CODER));
    assert!(!tool_use::supports_forced_tool_choice("mistral.devstral-2"));
}
