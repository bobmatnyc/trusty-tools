//! Tests for Converse usage reading and unpriced-cost reporting (#13849).
//!
//! Each test drives a real `ConverseOutput` through the provider's
//! `llm_response` and reads the serialised JSON, the surface operators see.
//! Reading JSON rather than the Rust fields keeps every test compilable
//! against v0.42.5, where each one fails.

use aws_sdk_bedrockruntime::operation::converse::ConverseOutput;
use aws_sdk_bedrockruntime::types::{
    CacheDetail, CacheTtl, ContentBlock, ConversationRole, ConverseMetrics,
    ConverseOutput as Output, Message, StopReason, TokenUsage,
};
use serde_json::Value;

use crate::llm::LlmRequest;
use crate::models::ReviewResult;

/// A plain (unstructured) request; the model id is passed to `llm_response`.
fn request() -> LlmRequest {
    LlmRequest {
        model: String::new(),
        system: String::new(),
        messages: vec![],
        temperature: 0.0,
        max_tokens: 64,
        response_schema: None,
        reasoning: None,
    }
}

/// A one-text-block Converse reply carrying `usage`, or no usage block.
fn reply(usage: Option<TokenUsage>) -> ConverseOutput {
    let message = Message::builder()
        .role(ConversationRole::Assistant)
        .content(ContentBlock::Text("LGTM".to_string()))
        .build()
        .expect("message builds");
    ConverseOutput::builder()
        .output(Output::Message(message))
        .stop_reason(StopReason::EndTurn)
        .set_usage(usage)
        .metrics(
            ConverseMetrics::builder()
                .latency_ms(1)
                .build()
                .expect("metrics builds"),
        )
        .build()
        .expect("output builds")
}

/// A usage block with the given input, output, cache-read and cache-write counts.
fn usage(input: i32, output: i32, cache_read: i32, cache_write: i32) -> TokenUsage {
    usage_builder(input, output, cache_read, cache_write)
        .build()
        .expect("usage builds")
}

fn usage_builder(
    input: i32,
    output: i32,
    cache_read: i32,
    cache_write: i32,
) -> aws_sdk_bedrockruntime::types::builders::TokenUsageBuilder {
    TokenUsage::builder()
        .input_tokens(input)
        .output_tokens(output)
        .total_tokens(input + output + cache_read + cache_write)
        .cache_read_input_tokens(cache_read)
        .cache_write_input_tokens(cache_write)
}

/// The serialised `LlmResponse` for `model` answering with `resp`.
fn response_json(model: &str, resp: &ConverseOutput) -> Value {
    let llm = super::llm_response(&request(), model, resp, 5, None);
    serde_json::to_value(&llm).expect("LlmResponse serialises")
}

/// The serialised `ReviewResult` after applying that response.
fn review_json(model: &str, resp: &ConverseOutput) -> Value {
    let llm = super::llm_response(&request(), model, resp, 5, None);
    let mut result = ReviewResult::new("local", "diff", 0, "local diff", "");
    result.apply_llm_response(&llm);
    serde_json::to_value(&result).expect("ReviewResult serialises")
}

/// The JSON cost of `value[key]`, failing with the JSON when it is not a number.
fn cost(value: &Value, key: &str) -> f64 {
    value[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} must be a number: {value}"))
}

/// AC4 regression: an unknown Bedrock model reports a null, unpriced cost.
///
/// Why: v0.42.5 priced an unknown id at `(0.0, 0.0)`, so the review JSON read
/// `cost_estimate_usd: 0.0`, a cost that looked measured.
/// What: drives `us.example.unknown-1:0` through `llm_response` and
/// `ReviewResult`; asserts `cost_estimate_usd: null`, `cost_unpriced: true`.
/// Test: this test itself.
#[test]
fn unknown_bedrock_model_reports_null_cost_through_review_result() {
    let resp = reply(Some(usage(1_000, 200, 0, 0)));
    let json = review_json("us.example.unknown-1:0", &resp);
    assert!(
        json["cost_estimate_usd"].is_null(),
        "unknown model cost must be null, never 0.0: {}",
        json["cost_estimate_usd"]
    );
    assert_eq!(json["cost_unpriced"], Value::Bool(true), "{json}");
    assert_eq!(json["input_tokens"], 1_000, "tokens still reported");
}

/// AC5: `us.amazon.ergo-1.0` has a price entry, at the geo rate; `global.` at
/// the global rate.
///
/// Test: this test itself.
#[test]
fn ergo_has_a_price_entry_per_profile() {
    let resp = reply(Some(usage(1_000_000, 1_000_000, 0, 0)));
    let geo = cost(&response_json("us.amazon.ergo-1.0", &resp), "cost_usd");
    assert!((geo - 4.40).abs() < 1e-9, "geo 1.10 + 3.30, got {geo}");
    let global = cost(&response_json("global.amazon.ergo-1.0", &resp), "cost_usd");
    assert!(
        (global - 4.00).abs() < 1e-9,
        "global 1.00 + 3.00, got {global}"
    );
    let review = review_json("us.amazon.ergo-1.0", &resp);
    assert_eq!(review.get("cost_unpriced"), None, "priced: flag omitted");
}

/// AC6: cache-read and cache-write tokens are reported in their own JSON
/// fields and priced at their rates.
///
/// What: Sonnet 4.6 `us.` with 1M input, 1M cache read, 1M cache write:
/// 3.30 + 0.33 + 4.125 = 7.755. Ergo `us.` with 1M cache read and 1M cache
/// write: 0.033 + 1.375 = 1.408.
/// Test: this test itself.
#[test]
fn cache_tokens_are_reported_and_priced_at_their_rates() {
    let resp = reply(Some(usage(1_000_000, 0, 1_000_000, 1_000_000)));
    let json = response_json("us.anthropic.claude-sonnet-4-6", &resp);
    assert_eq!(json["cache_read_input_tokens"], 1_000_000, "{json}");
    assert_eq!(json["cache_write_input_tokens"], 1_000_000, "{json}");
    let sonnet = cost(&json, "cost_usd");
    assert!((sonnet - 7.755).abs() < 1e-9, "got {sonnet}");

    let review = review_json("us.anthropic.claude-sonnet-4-6", &resp);
    assert_eq!(review["cache_read_input_tokens"], 1_000_000, "{review}");
    assert_eq!(review["cache_write_input_tokens"], 1_000_000, "{review}");
    assert_eq!(review["input_tokens"], 1_000_000, "input excludes cache");
    let total = cost(&review, "cost_estimate_usd");
    assert!((total - 7.755).abs() < 1e-9, "got {total}");

    let ergo_resp = reply(Some(usage(0, 0, 1_000_000, 1_000_000)));
    let ergo = cost(&response_json("us.amazon.ergo-1.0", &ergo_resp), "cost_usd");
    assert!((ergo - 1.408).abs() < 1e-9, "got {ergo}");
}

/// Fail-open check: cache tokens on a model with no published cache rate make
/// the call unpriced, never priced at 0 for the cache part.
///
/// Test: this test itself.
#[test]
fn cache_tokens_on_a_model_with_no_cache_rate_are_unpriced() {
    let model = "us.anthropic.claude-3-haiku-20240307-v1:0";
    let cached = reply(Some(usage(1_000, 100, 5_000, 0)));
    let json = response_json(model, &cached);
    assert!(json["cost_usd"].is_null(), "{json}");

    let plain = reply(Some(usage(1_000_000, 0, 0, 0)));
    let priced = cost(&response_json(model, &plain), "cost_usd");
    assert!((priced - 0.25).abs() < 1e-9, "no cache tokens stays priced");
}

/// Fail-open check: a cache write at the one-hour TTL has no known rate, so
/// the call is unpriced; a five-minute write is priced at the default rate.
///
/// Test: this test itself.
#[test]
fn one_hour_cache_write_is_unpriced() {
    let detail = |ttl| {
        CacheDetail::builder()
            .ttl(ttl)
            .input_tokens(1_000)
            .build()
            .expect("cache detail builds")
    };
    let model = "us.anthropic.claude-sonnet-4-6";
    let one_hour = usage_builder(0, 0, 0, 1_000)
        .cache_details(detail(CacheTtl::OneHour))
        .build()
        .expect("usage builds");
    let json = response_json(model, &reply(Some(one_hour)));
    assert!(json["cost_usd"].is_null(), "{json}");

    let five_min = usage_builder(0, 0, 0, 1_000_000)
        .cache_details(detail(CacheTtl::FiveMinutes))
        .build()
        .expect("usage builds");
    let priced = cost(&response_json(model, &reply(Some(five_min))), "cost_usd");
    assert!(
        (priced - 4.125).abs() < 1e-9,
        "default TTL rate, got {priced}"
    );
}

/// Fail-open check: a reply with no usage block has unknown token counts, so
/// its cost is unpriced rather than a measured `0.0`.
///
/// Test: this test itself.
#[test]
fn absent_usage_is_unpriced_not_zero() {
    let json = review_json("us.anthropic.claude-sonnet-4-6", &reply(None));
    assert!(json["cost_estimate_usd"].is_null(), "{json}");
    assert_eq!(json["cost_unpriced"], Value::Bool(true), "{json}");
}
