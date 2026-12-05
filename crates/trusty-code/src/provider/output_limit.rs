//! Output-token limits for one agent turn (#12738).
//!
//! Why: every Bedrock chat turn was sent `maxTokens = 8192`, the fallback
//! `super::DEFAULT_MAX_TOKENS` that applies to every provider. Ergo PM turns
//! ran into it before they emitted their delegation, so the reply was cut off.
//! What: [`default_max_tokens`] is the per-route default an unset
//! `[llm].max_tokens` resolves to; [`clamp_to_model`] caps a limit at the
//! pair's known maximum; [`raised_max_tokens`] is the limit the one retry after
//! a `max_tokens` stop is sent.
//! Test: `provider::output_limit::tests::*`.

use super::pair::{RouteProvider, pair_capabilities, routed_provider};

/// Default output-token limit of a Bedrock chat turn when `[llm].max_tokens`
/// is unset.
///
/// Why: an agent turn can carry a long plan or a whole file in one tool call.
/// Ergo PM replies peaked at 8127 tokens in passing runs and ran past 8192 in
/// two failing ones; 16384 is twice the observed peak. It stays below the
/// 32k range so a model with a smaller, unrecorded maximum is less likely to
/// reject the request.
/// What: the value [`default_max_tokens`] returns for every `bedrock/*` slug.
/// `[llm].max_tokens` in the agent config overrides it.
/// Test: `provider::output_limit::tests::bedrock_turns_default_to_the_agent_turn_limit`.
pub const BEDROCK_DEFAULT_MAX_TOKENS: u32 = 16_384;

// #12738: the Bedrock default must give more room than the shared one.
const _: () = assert!(BEDROCK_DEFAULT_MAX_TOKENS > super::DEFAULT_MAX_TOKENS);

/// Factor the one retry after a `max_tokens` stop multiplies the limit by.
const RETRY_FACTOR: u32 = 2;

/// Assumed output maximum the one retry never exceeds.
///
/// Why: no Bedrock pair has a documented output maximum recorded in
/// [`super::PairCapabilities`], so an unbounded doubling could send a limit
/// the model rejects. 32768 is twice the Bedrock default.
/// What: the ceiling [`raised_max_tokens`] applies after any known maximum.
/// Test: `provider::output_limit::tests::retry_limit_never_exceeds_the_assumed_maximum`.
// #12738: conservative cap in place of a documented Bedrock maximum.
pub const RETRY_MAX_TOKENS_CAP: u32 = 32_768;

/// The output-token limit a turn to `model` gets when its agent sets none.
///
/// What: [`BEDROCK_DEFAULT_MAX_TOKENS`] when `model` routes to Bedrock, else
/// `super::DEFAULT_MAX_TOKENS` (other providers are unchanged).
/// Test: `provider::output_limit::tests::bedrock_turns_default_to_the_agent_turn_limit`,
/// `provider::output_limit::tests::other_routes_keep_the_shared_default`.
pub fn default_max_tokens(model: &str) -> u32 {
    match routed_provider(model) {
        RouteProvider::Bedrock => BEDROCK_DEFAULT_MAX_TOKENS,
        _ => super::DEFAULT_MAX_TOKENS,
    }
}

/// `max_tokens` capped at the maximum `model` is known to accept.
///
/// What: `min(max_tokens, max_output_tokens)` from the pair's
/// [`super::PairCapabilities`]; unchanged when the maximum is not known.
/// Test: `provider::output_limit::tests::limit_is_clamped_to_a_known_model_maximum`.
pub fn clamp_to_model(model: &str, max_tokens: u32) -> u32 {
    clamp_to(max_tokens, pair_capabilities(model).max_output_tokens)
}

/// The limit for the one retry after a reply stopped at `max_tokens`.
///
/// What: twice `max_tokens` (saturating), clamped as [`clamp_to_model`] says,
/// then capped at [`RETRY_MAX_TOKENS_CAP`]. A configured limit already above
/// the cap is retried at the cap.
/// Test: `provider::output_limit::tests::retry_limit_doubles_and_is_clamped`,
/// `provider::output_limit::tests::retry_limit_never_exceeds_the_assumed_maximum`.
pub fn raised_max_tokens(model: &str, max_tokens: u32) -> u32 {
    // #12738: never above the known or the assumed maximum.
    clamp_to_model(model, max_tokens.saturating_mul(RETRY_FACTOR)).min(RETRY_MAX_TOKENS_CAP)
}

/// `max_tokens` capped at `model_max` when one is given.
fn clamp_to(max_tokens: u32, model_max: Option<u32>) -> u32 {
    model_max.map_or(max_tokens, |max| max_tokens.min(max))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ERGO: &str = "bedrock/us.amazon.ergo-1.0";

    /// Why: the Ergo PM was cut off at the shared 8192 default.
    /// What: a Bedrock slug defaults to the agent-turn limit, above 8192.
    #[test]
    fn bedrock_turns_default_to_the_agent_turn_limit() {
        assert_eq!(default_max_tokens(ERGO), 16_384);
    }

    /// Why: the fix is scoped to Bedrock; other providers keep their default.
    #[test]
    fn other_routes_keep_the_shared_default() {
        for slug in ["anthropic/claude-sonnet-5", "openai/gpt-4o-mini"] {
            assert_eq!(
                default_max_tokens(slug),
                super::super::DEFAULT_MAX_TOKENS,
                "{slug}"
            );
        }
    }

    /// Why: a limit above the model's maximum is a rejected request.
    /// What: a known maximum caps the limit; an unknown one leaves it.
    #[test]
    fn limit_is_clamped_to_a_known_model_maximum() {
        assert_eq!(clamp_to(40_000, Some(32_000)), 32_000);
        assert_eq!(clamp_to(16_384, Some(32_000)), 16_384);
        assert_eq!(clamp_to(40_000, None), 40_000);
        assert_eq!(clamp_to_model(ERGO, 40_000), 40_000);
    }

    /// Why: the retry must have more room than the attempt that was cut off.
    #[test]
    fn retry_limit_doubles_and_is_clamped() {
        assert_eq!(raised_max_tokens(ERGO, 16_384), 32_768);
        assert_eq!(raised_max_tokens(ERGO, 8_192), 16_384);
    }

    /// Why: every pair's maximum is unknown, so doubling alone is unchecked.
    /// What: no retry limit exceeds the assumed cap, whatever was sent first.
    #[test]
    fn retry_limit_never_exceeds_the_assumed_maximum() {
        for sent in [20_000, 32_768, 40_000, u32::MAX] {
            assert_eq!(raised_max_tokens(ERGO, sent), 32_768, "{sent}");
        }
    }
}
