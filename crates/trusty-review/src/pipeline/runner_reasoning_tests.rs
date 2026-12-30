//! The reviewer's reasoning setting through the real pipeline (#13849).
//!
//! Why: a setting must reach every reviewer call on both review paths, and an
//! invalid one must fail the review with its own error before any model call.
//! What: drives `run_review_with` down the GitHub path with the fixture PR of
//! `runner_optional_context_off_tests.rs`, a Bedrock reviewer id, and a
//! reviewer fake that records each request's reasoning and output cap.
//! Test: this module.

use std::sync::Mutex;

use super::optional_context_off::{
    BODY, BillingReviewer, FakePrSource, billing_diff, github_input, hermetic_config,
    mapreduce_diff,
};
use super::*;
use crate::config::{Provider, ReviewerOutputCaps, ReviewerReasoning};
use crate::llm::reasoning::ReasoningSetting;

const MODEL: &str = "bedrock/us.anthropic.claude-sonnet-4-5-20250929-v1:0";

/// Records `(reasoning, max_tokens)` per reviewer call, answering as
/// [`BillingReviewer`].
#[derive(Default)]
struct ReasoningRecorder {
    seen: Mutex<Vec<(Option<ReasoningSetting>, u32)>>,
}

#[async_trait]
impl LlmProvider for ReasoningRecorder {
    fn name(&self) -> &str {
        "reasoning-recorder"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.seen
            .lock()
            .expect("lock")
            .push((req.reasoning, req.max_tokens));
        BillingReviewer.complete(req).await
    }
}

/// `hermetic_config` with a Bedrock reviewer, a 16000 cap for [`MODEL`], and
/// `entry` as its `reasoning_by_model` entry.
fn config_with(entry: &str) -> ReviewConfig {
    let mut config = hermetic_config();
    config.role_models.reviewer.provider = Provider::Bedrock;
    config.role_models.reviewer_output_caps = ReviewerOutputCaps {
        configured: None,
        by_model: [(MODEL.to_string(), 16_000)].into_iter().collect(),
    };
    let text = format!("[reasoning_by_model]\n\"{MODEL}\" = {entry}\n");
    let raw: toml::Value = toml::from_str(&text).expect("fixture TOML");
    let table = raw.get("reasoning_by_model").cloned();
    config.role_models.reviewer_reasoning = ReviewerReasoning::from_raw(table);
    config
}

async fn run(config: &ReviewConfig, diff: &str) -> (ReviewResult, Arc<ReasoningRecorder>) {
    let recorder = Arc::new(ReasoningRecorder::default());
    let verifier = Arc::new(FakeVerifier {
        judgment: "CONFIRMED",
    });
    let deps = ready_deps(recorder.clone(), Some(verifier));
    let mut options = ReviewOptions::new(Default::default());
    options.pr_source = Some(Arc::new(FakePrSource::new(BODY, diff)));
    let mut input = github_input(CallerContext::default());
    input.reviewer_model = MODEL.to_string();
    let outcome = run_review_with(config, input, deps, options).await;
    (outcome.result, recorder)
}

/// A budget reaches the unified reviewer call at the per-model cap.
#[tokio::test]
async fn budget_reaches_the_unified_reviewer_call() {
    let (result, recorder) = run(&config_with("{ budget_tokens = 4096 }"), &billing_diff()).await;
    assert_eq!(result.error, None);
    let seen = recorder.seen.lock().expect("lock").clone();
    assert_eq!(seen, [(Some(ReasoningSetting::BudgetTokens(4096)), 16_000)]);
}

/// A budget reaches every map-reduce per-file call and the synthesis call,
/// each sent with at least the cap the budget was checked against.
#[tokio::test]
async fn budget_reaches_every_mapreduce_call() {
    let (result, recorder) = run(&config_with("{ budget_tokens = 4096 }"), &mapreduce_diff()).await;
    assert_ne!(result.verdict, Verdict::Unknown, "{:?}", result.error);
    let seen = recorder.seen.lock().expect("lock").clone();
    assert!(seen.len() > 12, "per-file calls plus synthesis: {seen:?}");
    for (reasoning, max_tokens) in seen {
        assert_eq!(reasoning, Some(ReasoningSetting::BudgetTokens(4096)));
        assert!(max_tokens >= 16_000, "{max_tokens}");
    }
}

/// An invalid setting fails the review on both paths with an error naming
/// the model and the allowed kinds, and no reviewer call is made.
#[tokio::test]
async fn invalid_setting_fails_the_review_before_any_call() {
    for diff in [billing_diff(), mapreduce_diff()] {
        let (result, recorder) = run(&config_with("{ effort = \"high\" }"), &diff).await;
        assert_eq!(result.verdict, Verdict::Unknown);
        let error = result.error.expect("the review records the error");
        assert!(error.contains(MODEL), "{error}");
        assert!(error.contains("allowed kinds: budget_tokens"), "{error}");
        assert!(recorder.seen.lock().expect("lock").is_empty());
    }
}
