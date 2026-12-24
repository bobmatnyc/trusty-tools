//! The reviewer's reasoning setting, resolved and checked once per review
//! (#13849).
//!
//! Why: `[models.reviewer.reasoning_by_model]` names a setting per model id,
//! and whether it is valid depends on the provider the id runs on, its model
//! family, and the request's output cap. An invalid setting must fail the
//! review with an error naming the model, before any model call.
//! What: [`reviewer_reasoning`] returns the checked setting for one model and
//! cap; [`reviewer_call`] applies it to the single-pass request and sends it;
//! [`map_reduce_reasoning`] checks it once for the map-reduce branch.
//! Test: `pipeline/reasoning_tests.rs`.

use std::sync::Arc;

use crate::config::{Provider, ReviewConfig};
use crate::llm::reasoning::{ReasoningError, ReasoningSetting};
use crate::llm::{LlmError, LlmProvider, LlmRequest, LlmResponse, resolve_provider_and_model};

/// The checked reasoning setting for the reviewer `model` at `max_tokens`.
///
/// Why: one check for every reviewer call keeps the single-pass and
/// map-reduce paths from disagreeing about the same entry.
/// What: `Ok(None)` when the table has no entry for exactly `model`; nothing
/// else is read then, so the request is unchanged. With an entry: the shape is
/// parsed, the id must resolve to Bedrock (any other provider is refused), and
/// `bedrock::reasoning::check` decides whether the family takes it at this cap.
/// Test: `no_entry_resolves_to_none`, `entry_on_a_non_bedrock_provider_fails`,
/// `budget_entry_on_a_budget_family_resolves`.
pub(crate) fn reviewer_reasoning(
    config: &ReviewConfig,
    model: &str,
    max_tokens: u32,
) -> Result<Option<ReasoningSetting>, ReasoningError> {
    let roles = &config.role_models;
    let Some(setting) = roles.reviewer_reasoning.setting_for(model)? else {
        return Ok(None);
    };
    let (provider, bare) = resolve_provider_and_model(model, &roles.reviewer.provider)
        .map_err(|e| ReasoningError::new(model, format!("the model id does not resolve: {e}")))?;
    if provider != Provider::Bedrock {
        return Err(ReasoningError::new(
            model,
            format!(
                "the model runs on {provider}; reasoning settings apply to Bedrock Converse \
                 models only (allowed kinds on {provider}: none)"
            ),
        ));
    }
    crate::llm::bedrock::reasoning::check(model, &bare, setting, max_tokens)?;
    Ok(Some(setting))
}

/// Send the single-pass reviewer request with its reasoning setting applied.
///
/// Why: the unified path builds its request in `runner.rs`, which sits at the
/// line cap; this keeps the check to one call there.
/// What: checks the setting against `req.max_tokens`, sets `req.reasoning`,
/// and calls `llm`. An invalid setting returns `LlmError::Validation` carrying
/// the [`ReasoningError`] text, which the runner records as the review error
/// with an UNKNOWN verdict, before any model call.
/// Test: `reviewer_call_refuses_an_invalid_setting_before_the_call`,
/// `reviewer_call_sends_the_checked_setting`.
pub(crate) async fn reviewer_call(
    llm: &Arc<dyn LlmProvider>,
    mut req: LlmRequest,
    config: &ReviewConfig,
    model: &str,
) -> Result<LlmResponse, LlmError> {
    req.reasoning = reviewer_reasoning(config, model, req.max_tokens)
        .map_err(|e| LlmError::Validation(e.to_string()))?;
    llm.complete(req).await
}

/// The checked setting for the map-reduce branch's reviewer calls.
///
/// What: [`reviewer_reasoning`] at the per-file cap,
/// `prompt::reviewer_max_tokens`. The synthesis call that carries the same
/// setting is sent with at least that cap (`synthesis_max_tokens`), so one
/// check covers both.
/// Test: `map_reduce_reasoning_checks_the_per_file_cap`.
pub(crate) fn map_reduce_reasoning(
    config: &ReviewConfig,
    model: &str,
) -> Result<Option<ReasoningSetting>, ReasoningError> {
    let caps = &config.role_models.reviewer_output_caps;
    let max_tokens = crate::pipeline::prompt::reviewer_max_tokens(caps, model);
    reviewer_reasoning(config, model, max_tokens)
}

#[cfg(test)]
#[path = "reasoning_tests.rs"]
mod tests;
