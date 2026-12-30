//! Bedrock Converse fields for a per-model reasoning setting (#13849).
//!
//! Why: Bedrock's Claude families take thinking through
//! `additionalModelRequestFields`, in one of two shapes, and each shape has
//! side rules (no temperature, no forced tool choice). Keeping them here keeps
//! `bedrock/mod.rs` flat.
//! What: [`check`] decides whether a model family takes a setting;
//! [`additional_fields`] builds the Converse document. Thinking also turns
//! off temperature (`inference_config`) and forced tool choice
//! (`tool_use::forces_tool_choice`). Family facts are from the Bedrock user
//! guide pages for extended and adaptive thinking.
//! Test: `bedrock/reasoning_tests.rs`.

use std::collections::HashMap;

use aws_smithy_types::{Document, Number};

use super::{tool_use, vendor};
use crate::llm::LlmRequest;
use crate::llm::error::LlmError;
use crate::llm::reasoning::{ReasoningError, ReasoningSetting};

/// Families that take `thinking.type = enabled` with `budget_tokens`.
pub(crate) const BUDGET_FAMILIES: &[&str] =
    &["claude-sonnet-4-5", "claude-haiku-4-5", "claude-sonnet-4-6"];

/// Families that take `thinking.type = adaptive` with `output_config.effort`.
pub(crate) const EFFORT_FAMILIES: &[&str] = &[
    "claude-sonnet-5-5",
    "claude-opus-5-5",
    "claude-haiku-5-5",
    "claude-opus-4-8",
    "claude-sonnet-4-6",
];

/// Smallest `budget_tokens` Bedrock accepts.
pub(crate) const MIN_BUDGET_TOKENS: u32 = 1024;

/// The two family lists, for an error that names what is allowed where.
fn supported_list() -> String {
    format!(
        "`budget_tokens` is taken by {}; `effort` by {}",
        BUDGET_FAMILIES.join(", "),
        EFFORT_FAMILIES.join(", ")
    )
}

/// Check that the Bedrock `model` can take `setting` in a request capped at
/// `max_tokens`.
///
/// Why: a setting the family cannot take must fail before the call, with the
/// kinds the family does take, rather than reach Bedrock or be dropped.
/// What: reads the family with [`tool_use::bedrock_model_family`]. Amazon Ergo
/// is refused with the cap remedy; an id naming no family, or a family in
/// neither list, is refused with both lists; a kind the family lacks is
/// refused with the kinds it has; a budget must be `>= 1024` and below
/// `max_tokens`. `key` names the table entry in the error.
/// Test: `reasoning_setting_rejects_each_unsupported_model`,
/// `reasoning_budget_must_sit_between_1024_and_max_tokens`,
/// `reasoning_kind_must_match_the_family`.
pub(crate) fn check(
    key: &str,
    model: &str,
    setting: ReasoningSetting,
    max_tokens: u32,
) -> Result<(), ReasoningError> {
    if vendor::names_amazon_ergo(model) {
        return Err(ReasoningError::new(
            key,
            "Amazon Ergo reasons at a fixed effort and takes no reasoning setting \
             (allowed kinds: none); give its reasoning room by raising its output cap \
             in [models.reviewer.max_tokens_by_model] instead",
        ));
    }
    let Some(family) = tool_use::bedrock_model_family(model) else {
        return Err(ReasoningError::new(
            key,
            format!(
                "the model id names no model family (an application inference profile), so \
                 no reasoning kind is allowed; {}",
                supported_list()
            ),
        ));
    };
    let allowed: Vec<&str> = [
        BUDGET_FAMILIES.contains(&family).then_some("budget_tokens"),
        EFFORT_FAMILIES.contains(&family).then_some("effort"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if allowed.is_empty() {
        return Err(ReasoningError::new(
            key,
            format!(
                "model family `{family}` takes no reasoning setting (allowed kinds: none); {}",
                supported_list()
            ),
        ));
    }
    if !allowed.contains(&setting.kind()) {
        return Err(ReasoningError::new(
            key,
            format!(
                "model family `{family}` does not take `{}`; allowed kinds: {}",
                setting.kind(),
                allowed.join(", ")
            ),
        ));
    }
    if let ReasoningSetting::BudgetTokens(n) = setting
        && (n < MIN_BUDGET_TOKENS || n >= max_tokens)
    {
        return Err(ReasoningError::new(
            key,
            format!(
                "budget_tokens = {n} must be at least {MIN_BUDGET_TOKENS} and below the \
                 request's max_tokens ({max_tokens}); raise the cap in \
                 [models.reviewer.max_tokens_by_model] or lower the budget"
            ),
        ));
    }
    Ok(())
}

/// A Converse document object from `pairs`.
fn object<const N: usize>(pairs: [(&str, Document); N]) -> Document {
    Document::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<HashMap<_, _>>(),
    )
}

/// The `additionalModelRequestFields` document for `setting`.
///
/// What: a budget sends `{"thinking":{"type":"enabled","budget_tokens":N}}`;
/// an effort sends `{"thinking":{"type":"adaptive"},
/// "output_config":{"effort":"<level>"}}`.
/// Test: `reasoning_document_shape_per_kind`.
pub(crate) fn document(setting: ReasoningSetting) -> Document {
    match setting {
        ReasoningSetting::BudgetTokens(n) => object([(
            "thinking",
            object([
                ("type", Document::String("enabled".into())),
                ("budget_tokens", Document::Number(Number::PosInt(n.into()))),
            ]),
        )]),
        ReasoningSetting::Effort(level) => object([
            (
                "thinking",
                object([("type", Document::String("adaptive".into()))]),
            ),
            (
                "output_config",
                object([("effort", Document::String(level.as_str().into()))]),
            ),
        ]),
    }
}

/// The Converse `additionalModelRequestFields` for `req` sent to `model`.
///
/// Why: the reviewer's setting reaches Bedrock only through this field; a
/// request with no setting must send exactly what it sent before #13849.
/// What: `Ok(None)` when `req.reasoning` is unset. Otherwise re-runs [`check`]
/// against `req.max_tokens` (the pipeline already checked it; this guards any
/// other caller) and returns [`document`].
/// Test: `no_reasoning_entry_sends_the_same_converse_request`,
/// `budget_request_carries_thinking_and_auto_tool_choice`.
pub(crate) fn additional_fields(
    req: &LlmRequest,
    model: &str,
) -> Result<Option<Document>, LlmError> {
    let Some(setting) = req.reasoning else {
        return Ok(None);
    };
    check(model, model, setting, req.max_tokens)
        .map_err(|e| LlmError::Validation(e.to_string()))?;
    Ok(Some(document(setting)))
}

#[cfg(test)]
#[path = "reasoning_tests.rs"]
mod tests;
