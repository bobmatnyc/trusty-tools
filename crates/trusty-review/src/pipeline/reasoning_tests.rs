//! Tests for the reviewer reasoning check (#13849).

use std::sync::Mutex;

use async_trait::async_trait;

use super::*;
use crate::config::{ReviewerOutputCaps, ReviewerReasoning};
use crate::llm::ChatMessage;

const SONNET_4_5: &str = "bedrock/us.anthropic.claude-sonnet-4-5-20250929-v1:0";

/// A config whose reviewer runs on `provider`, with `entries` (TOML inline
/// tables keyed by model id) as its reasoning table and the given caps.
fn config(provider: Provider, entries: &[(&str, &str)], caps: ReviewerOutputCaps) -> ReviewConfig {
    let mut config = ReviewConfig::load(None);
    config.role_models.reviewer.provider = provider;
    config.role_models.reviewer_output_caps = caps;
    let body: String = entries
        .iter()
        .map(|(model, entry)| format!("\"{model}\" = {entry}\n"))
        .collect();
    let raw: toml::Value = toml::from_str(&body).expect("fixture TOML");
    config.role_models.reviewer_reasoning = ReviewerReasoning::from_raw(Some(raw));
    config
}

fn request(max_tokens: u32) -> LlmRequest {
    LlmRequest {
        model: "us.anthropic.claude-sonnet-4-5-20250929-v1:0".to_string(),
        system: String::new(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "review".to_string(),
        }],
        temperature: 0.3,
        max_tokens,
        response_schema: None,
        reasoning: None,
    }
}

/// Records the reasoning of every request it receives.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<Option<ReasoningSetting>>>,
}

#[async_trait]
impl LlmProvider for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.seen.lock().expect("lock").push(req.reasoning);
        Ok(LlmResponse {
            text: String::new(),
            model: req.model,
            input_tokens: 0,
            output_tokens: 0,
            latency_ms: 0,
            cost_usd: Some(0.0),
            finish_reason: None,
            ..Default::default()
        })
    }
}

/// A model with no entry resolves to no setting, even when another model's
/// entry is invalid and the reviewer is not on Bedrock.
#[test]
fn no_entry_resolves_to_none() {
    let config = config(
        Provider::OpenRouter,
        &[("other/model", "{ effort = \"extreme\" }")],
        ReviewerOutputCaps::default(),
    );
    assert_eq!(reviewer_reasoning(&config, SONNET_4_5, 8192), Ok(None));
}

/// An entry for a model that runs on another provider is refused.
#[test]
fn entry_on_a_non_bedrock_provider_fails() {
    for model in [
        "openrouter/anthropic/claude-sonnet-4.5",
        "anthropic/claude-sonnet-4.5",
    ] {
        let config = config(
            Provider::OpenRouter,
            &[(model, "{ budget_tokens = 2048 }")],
            ReviewerOutputCaps::default(),
        );
        let err = reviewer_reasoning(&config, model, 8192).expect_err(model);
        assert!(err.reason.contains("Bedrock Converse models only"), "{err}");
        assert!(
            err.reason.contains("allowed kinds on openrouter: none"),
            "{err}"
        );
        assert_eq!(err.model, model);
    }
}

/// A budget entry for a budget family resolves to that budget.
#[test]
fn budget_entry_on_a_budget_family_resolves() {
    let config = config(
        Provider::Bedrock,
        &[(SONNET_4_5, "{ budget_tokens = 2048 }")],
        ReviewerOutputCaps::default(),
    );
    assert_eq!(
        reviewer_reasoning(&config, SONNET_4_5, 8192),
        Ok(Some(ReasoningSetting::BudgetTokens(2048)))
    );
}

/// An invalid setting returns a validation error and never calls the model.
#[tokio::test]
async fn reviewer_call_refuses_an_invalid_setting_before_the_call() {
    let config = config(
        Provider::Bedrock,
        &[(SONNET_4_5, "{ budget_tokens = 8192 }")],
        ReviewerOutputCaps::default(),
    );
    let recorder = Arc::new(Recorder::default());
    let llm: Arc<dyn LlmProvider> = recorder.clone();
    let err = reviewer_call(&llm, request(8192), &config, SONNET_4_5)
        .await
        .expect_err("budget equal to max_tokens");
    assert!(
        matches!(&err, LlmError::Validation(m) if m.contains("max_tokens (8192)")),
        "{err:?}"
    );
    assert!(recorder.seen.lock().expect("lock").is_empty());
}

/// A valid setting reaches the request; no entry sends none.
#[tokio::test]
async fn reviewer_call_sends_the_checked_setting() {
    let config = config(
        Provider::Bedrock,
        &[(SONNET_4_5, "{ budget_tokens = 2048 }")],
        ReviewerOutputCaps::default(),
    );
    let recorder = Arc::new(Recorder::default());
    let llm: Arc<dyn LlmProvider> = recorder.clone();
    for model in [SONNET_4_5, "bedrock/us.anthropic.claude-haiku-4-5"] {
        reviewer_call(&llm, request(8192), &config, model)
            .await
            .expect("sent");
    }
    let seen = recorder.seen.lock().expect("lock").clone();
    assert_eq!(seen, [Some(ReasoningSetting::BudgetTokens(2048)), None]);
}

/// The map-reduce check uses the per-file cap: a budget valid only under a
/// per-model cap fails without it.
#[test]
fn map_reduce_reasoning_checks_the_per_file_cap() {
    let entry = [(SONNET_4_5, "{ budget_tokens = 6000 }")];
    let raised = ReviewerOutputCaps {
        configured: None,
        by_model: [(SONNET_4_5.to_string(), 16_000)].into_iter().collect(),
    };
    let ok = config(Provider::Bedrock, &entry, raised);
    assert_eq!(
        map_reduce_reasoning(&ok, SONNET_4_5),
        Ok(Some(ReasoningSetting::BudgetTokens(6000)))
    );
    // Built-in default cap for a Claude model is 4096.
    let low = config(Provider::Bedrock, &entry, ReviewerOutputCaps::default());
    let err = map_reduce_reasoning(&low, SONNET_4_5).expect_err("6000 >= 4096");
    assert!(err.reason.contains("max_tokens (4096)"), "{err}");
}
