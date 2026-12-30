//! Converse token usage, prompt-cache tokens included, and its USD cost.
//!
//! Why: #13849 — the provider read only `usage.inputTokens` and
//! `usage.outputTokens`, so prompt-cache tokens were neither reported nor
//! priced, and an absent `usage` block priced as a measured `$0`. Kept apart
//! from `bedrock/mod.rs`, which sits at the 500-SLOC cap.
//! What: [`ConverseUsage`] reads the Converse `usage` block and prices it
//! against [`bedrock_rates`]. Every path that cannot price a call returns
//! `None`; none returns `0.0`.
//! Test: `bedrock/usage_tests.rs`.

use aws_sdk_bedrockruntime::operation::converse::ConverseOutput;
use aws_sdk_bedrockruntime::types::{CacheTtl, TokenUsage};
use tracing::warn;

use super::arn;
use super::pricing::bedrock_rates;

/// Token counts from one Converse reply.
///
/// Why: cost and telemetry both need the cache counts next to the plain
/// input/output counts, plus the facts that make a call unpriceable.
/// What: the four counts, `non_default_ttl_write` (a cache write at a TTL
/// other than the default 5 minutes, which has no known rate), and
/// `usage_missing` (the reply carried no `usage` block). `Default` is a
/// reported, all-zero usage.
/// Test: `cache_tokens_are_reported_and_priced_at_their_rates`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConverseUsage {
    /// `usage.inputTokens`.
    pub input_tokens: u32,
    /// `usage.outputTokens`.
    pub output_tokens: u32,
    /// `usage.cacheReadInputTokens`; 0 when absent.
    pub cache_read_input_tokens: u32,
    /// `usage.cacheWriteInputTokens`; 0 when absent.
    pub cache_write_input_tokens: u32,
    /// `usage.cacheDetails` names a cache write at a non-default TTL.
    pub non_default_ttl_write: bool,
    /// The reply carried no `usage` block, so its token counts are unknown.
    pub usage_missing: bool,
}

impl ConverseUsage {
    /// Read the usage block of a Converse reply.
    ///
    /// What: [`Self::from_token_usage`] on `resp.usage()`; an absent block is
    /// all zeros with `usage_missing` set, so its cost is unpriced.
    /// Test: `absent_usage_is_unpriced_not_zero`.
    pub fn from_output(resp: &ConverseOutput) -> Self {
        resp.usage().map_or(
            Self {
                usage_missing: true,
                ..Self::default()
            },
            Self::from_token_usage,
        )
    }

    /// Read one SDK `TokenUsage`, clamping a negative count to 0.
    ///
    /// Test: `cache_tokens_are_reported_and_priced_at_their_rates`,
    /// `one_hour_cache_write_is_unpriced`.
    pub fn from_token_usage(u: &TokenUsage) -> Self {
        Self {
            input_tokens: count(u.input_tokens()),
            output_tokens: count(u.output_tokens()),
            cache_read_input_tokens: u.cache_read_input_tokens().map_or(0, count),
            cache_write_input_tokens: u.cache_write_input_tokens().map_or(0, count),
            non_default_ttl_write: u
                .cache_details()
                .iter()
                .any(|d| d.input_tokens() > 0 && *d.ttl() != CacheTtl::FiveMinutes),
            usage_missing: false,
        }
    }

    /// Estimated USD cost of this usage on `model`, or `None` when unpriced.
    ///
    /// Why: #13849 — a cost the table cannot compute must read as unpriced,
    /// never as a measured `0.0`.
    /// What: `input * in + output * out + cache_read * cr + cache_write * cw`,
    /// rates per million tokens. Assumption (unverified live): Converse
    /// `inputTokens` excludes the cache-read and cache-write tokens, as the
    /// Anthropic usage block does, so the four terms do not overlap. `None`
    /// when the reply had no usage block, the model has no price entry, a
    /// cache count is non-zero and the model has no cache rate, or a cache
    /// write used a non-default TTL. Each `None` logs a warning naming why.
    /// Test: `cache_tokens_are_reported_and_priced_at_their_rates`,
    /// `cache_tokens_on_a_model_with_no_cache_rate_are_unpriced`,
    /// `one_hour_cache_write_is_unpriced`, `absent_usage_is_unpriced_not_zero`.
    pub fn cost_usd(&self, model: &str) -> Option<f64> {
        let shown = arn::mask_account_ids(model);
        if self.usage_missing {
            warn!(model = %shown, "Converse reply carried no usage block — cost is unpriced (null)");
            return None;
        }
        let rates = bedrock_rates(model)?;
        if self.non_default_ttl_write {
            warn!(
                model = %shown,
                "Converse cache write at a non-default TTL has no known rate — cost is unpriced (null)"
            );
            return None;
        }
        let base = per_million(self.input_tokens, rates.input)
            + per_million(self.output_tokens, rates.output);
        if self.cache_read_input_tokens == 0 && self.cache_write_input_tokens == 0 {
            return Some(base);
        }
        let Some(cache) = rates.cache else {
            warn!(
                model = %shown,
                cache_read_input_tokens = self.cache_read_input_tokens,
                cache_write_input_tokens = self.cache_write_input_tokens,
                "Converse reply used the prompt cache on a model with no cache rate — cost is unpriced (null)"
            );
            return None;
        };
        Some(
            base + per_million(self.cache_read_input_tokens, cache.read)
                + per_million(self.cache_write_input_tokens, cache.write),
        )
    }
}

/// A Converse token count as `u32`; a negative count reads as 0.
fn count(n: i32) -> u32 {
    u32::try_from(n).unwrap_or(0)
}

/// USD for `tokens` at `rate` USD per million tokens.
fn per_million(tokens: u32, rate: f64) -> f64 {
    (f64::from(tokens) / 1_000_000.0) * rate
}
