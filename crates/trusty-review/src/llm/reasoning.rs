//! The typed per-model reasoning setting a reviewer request carries (#13849).
//!
//! Why: a reasoning model spends output tokens thinking before it answers, and
//! with no budget it can spend the whole cap before the review's tool call.
//! The owner ruled for one typed setting per model id, validated before any
//! call, rather than a pass-through JSON blob.
//! What: [`ReasoningSetting`] (a token budget or an effort level),
//! [`ReasoningEffort`], and [`ReasoningError`], the one error every invalid
//! setting surfaces as. The Bedrock provider turns a setting into Converse
//! fields in `bedrock::reasoning`; the config table is parsed in
//! `config::reasoning`.
//! Test: `config::reasoning` tests (`reasoning_*`) and the Bedrock request
//! tests in `bedrock/reasoning_tests.rs`.

use serde::{Deserialize, Serialize};

/// Effort level for an adaptive-thinking model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    /// `effort = "low"`.
    Low,
    /// `effort = "medium"`.
    Medium,
    /// `effort = "high"`.
    High,
}

impl ReasoningEffort {
    /// The config and wire spelling: `low`, `medium` or `high`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parse the config spelling; `None` for any other string.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// One model's reasoning setting: exactly one of a budget or an effort.
///
/// Why: Bedrock's Claude families take one of two incompatible thinking
/// controls, and a typed value lets the provider send the right field.
/// What: `BudgetTokens(n)` sends extended thinking with `budget_tokens = n`;
/// `Effort(level)` sends adaptive thinking with that effort.
/// Test: `budget_request_carries_thinking_and_auto_tool_choice`,
/// `effort_request_carries_adaptive_thinking_and_effort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSetting {
    /// `budget_tokens = N`.
    BudgetTokens(u32),
    /// `effort = "low" | "medium" | "high"`.
    Effort(ReasoningEffort),
}

impl ReasoningSetting {
    /// The config key this setting came from: `budget_tokens` or `effort`.
    pub fn kind(self) -> &'static str {
        match self {
            Self::BudgetTokens(_) => "budget_tokens",
            Self::Effort(_) => "effort",
        }
    }
}

/// An invalid reasoning setting for one model (#13849).
///
/// Why: a setting the model cannot take must fail the review loudly, never be
/// dropped, and never send the whole config file back to its defaults.
/// What: names the config table entry (the exact model id, any ARN account id
/// masked) and the reason, which states the kinds the model allows.
/// Test: `reasoning_setting_shape_errors_name_the_model`,
/// `reasoning_setting_rejects_each_unsupported_model`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid [models.reviewer.reasoning_by_model.{model:?}]: {reason}")]
pub struct ReasoningError {
    /// The configured model id, with any ARN account id masked.
    pub model: String,
    /// What is wrong and which kinds are allowed.
    pub reason: String,
}

impl ReasoningError {
    /// An error for the table entry keyed by `model`.
    pub fn new(model: &str, reason: impl Into<String>) -> Self {
        Self {
            model: crate::llm::bedrock::arn::mask_account_ids(model).into_owned(),
            reason: reason.into(),
        }
    }
}
