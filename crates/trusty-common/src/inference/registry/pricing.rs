//! Per-model pricing (issue #2402, epic #2400 Wave 1).
//!
//! Why: cost estimation (trusty-review's `compare` ranking, tga's SM accounting)
//! needs one pricing source rather than three hard-coded tables. This is the
//! seed the epic references ("pricing from trusty-review"): Claude's published
//! prices (`claude_pricing`, #13818) and trusty-review's GPT-5/Gemini rates.
//! Rates are a documented BEST-EFFORT snapshot — the provider's authoritative
//! `usage.cost` (carried on [`crate::inference::Usage::cost_usd`]) is always
//! preferred when present; this table is the offline/CI fallback.
//! What: [`Pricing`] (USD per MILLION tokens, four buckets) and [`pricing`],
//! returning `None` for a model with no known price: Claude by exact version,
//! GPT-5 and Gemini by substring. [`pricing_for_prompt`] also prices a model
//! whose rate depends on the prompt size.
//! Test: `pricing_claude_tests.rs`, and inline `tests` — `claude_family_rates`,
//! `claude_5_fable_and_mythos_rates`, `gpt5_and_gemini_rates`,
//! `unknown_model_is_none`, `estimate_matches_hand_calc`.

use super::claude_pricing;

/// USD-per-million-tokens pricing for one model family.
///
/// Why: a typed rate quartet lets callers compute a cost estimate from a
/// [`crate::inference::Usage`] without re-deriving the per-token math or the
/// wire field names.
/// What: `input`/`output`/`cache_read`/`cache_write` are USD per 1,000,000
/// tokens. Providers that publish no separate cache rate use `0.0` for those
/// buckets (a cache-read then bills at the input rate via the caller's own
/// accounting, or simply contributes nothing here).
/// Test: `estimate_matches_hand_calc`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pricing {
    /// USD per million input (prompt) tokens.
    pub input: f64,
    /// USD per million output (completion) tokens.
    pub output: f64,
    /// USD per million cache-read tokens.
    pub cache_read: f64,
    /// USD per million cache-write tokens; for Claude, the 5-minute cache. The
    /// 1-hour rate is [`super::cache_write_1h_rate`].
    pub cache_write: f64,
}

impl Pricing {
    /// Estimate the USD cost of a call from its token buckets.
    ///
    /// Why: a convenience for the offline/CI estimate path; live cost should
    /// prefer the provider's authoritative figure when available.
    /// What: sums each bucket × its per-million rate.
    /// Test: `estimate_matches_hand_calc`.
    pub fn estimate_usd(
        &self,
        input_tokens: u32,
        output_tokens: u32,
        cache_read_tokens: u32,
        cache_write_tokens: u32,
    ) -> f64 {
        let per_m = |tokens: u32, rate: f64| (tokens as f64 / 1_000_000.0) * rate;
        per_m(input_tokens, self.input)
            + per_m(output_tokens, self.output)
            + per_m(cache_read_tokens, self.cache_read)
            + per_m(cache_write_tokens, self.cache_write)
    }
}

/// Best-effort per-million pricing for a model slug.
///
/// Why: the registry's pricing query, for a caller that knows the model and not
/// the size of one request.
/// What: `None` means the price is unknown; report it so, never as `0`. A Claude
/// model is priced by its exact version from the published table (#13818): an
/// unlisted version is `None`, and so is Haiku 5.5, whose price depends on the
/// prompt size of each request (use [`pricing_for_prompt`]). GPT-5 and Gemini
/// match by substring, with rates from trusty-review `llm::openrouter`
/// (OpenRouter pricing page, best-effort, 2026 snapshot).
/// Test: `every_claude_version_has_its_published_price`,
/// `an_unlisted_claude_version_has_no_price`, `gpt5_and_gemini_rates`,
/// `unknown_model_is_none`.
pub fn pricing(model: &str) -> Option<Pricing> {
    // #13818: a Claude id never falls through to another vendor's row.
    if claude_pricing::is_claude(model) {
        return claude_pricing::flat(model);
    }
    let m = model.to_ascii_lowercase();

    // ── GPT-5 family (source: trusty-review llm::openrouter) ──
    if m.contains("gpt-5.5-pro") {
        return Some(Pricing {
            input: 30.0,
            output: 180.0,
            cache_read: 0.0,
            cache_write: 0.0,
        });
    }
    if m.contains("gpt-5.5") {
        return Some(Pricing {
            input: 5.0,
            output: 30.0,
            cache_read: 0.0,
            cache_write: 0.0,
        });
    }
    if m.contains("gpt-5.4-nano") {
        return Some(Pricing {
            input: 0.20,
            output: 1.25,
            cache_read: 0.0,
            cache_write: 0.0,
        });
    }
    if m.contains("gpt-5.4-mini") {
        return Some(Pricing {
            input: 0.75,
            output: 4.50,
            cache_read: 0.0,
            cache_write: 0.0,
        });
    }
    if m.contains("gpt-5.4") {
        return Some(Pricing {
            input: 2.50,
            output: 15.0,
            cache_read: 0.0,
            cache_write: 0.0,
        });
    }

    // ── Gemini family (source: trusty-review, best-effort tiers) ──
    if m.contains("gemini") {
        return Some(if m.contains("flash-lite") {
            Pricing {
                input: 0.10,
                output: 0.40,
                cache_read: 0.0,
                cache_write: 0.0,
            }
        } else if m.contains("flash") {
            Pricing {
                input: 0.30,
                output: 2.50,
                cache_read: 0.0,
                cache_write: 0.0,
            }
        } else {
            Pricing {
                input: 1.25,
                output: 10.0,
                cache_read: 0.0,
                cache_write: 0.0,
            }
        });
    }

    None
}

/// Pricing for one request whose prompt size is known.
///
/// Why (#13818): Haiku 5.5 bills a whole request at a higher price once its
/// prompt passes 100,000 tokens.
/// What: `prompt_tokens` counts all input tokens of ONE request, cache reads and
/// writes included. Never pass a sum over several requests: each is priced
/// alone. Same as [`pricing`] for every model with one price.
/// Test: `haiku_5_5_is_priced_by_the_prompt_size_of_one_request`.
pub fn pricing_for_prompt(model: &str, prompt_tokens: u64) -> Option<Pricing> {
    if claude_pricing::is_claude(model) {
        return claude_pricing::for_prompt(model, prompt_tokens);
    }
    pricing(model)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "pricing_claude_tests.rs"]
mod claude_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a routed Claude slug must price as the version it names.
    /// Test: itself.
    #[test]
    fn claude_family_rates() {
        let haiku = pricing("anthropic/claude-haiku-4-5").expect("haiku priced");
        assert_eq!(haiku.input, 1.0);
        assert_eq!(haiku.output, 5.0);
        let sonnet = pricing("bedrock/us.anthropic.claude-sonnet-4-6").expect("sonnet priced");
        assert_eq!(sonnet.input, 3.0);
        let opus = pricing("claude-opus-4-1").expect("opus priced");
        assert_eq!(opus.output, 75.0);
    }

    /// Why (#6972): the Claude 5 Fable/Mythos tier names no
    /// `opus`/`sonnet`/`haiku` family word, so it fell through every Claude arm
    /// and priced as `None`. A `None` here is not a cosmetic gap — trusty-mpm's
    /// divert savings ledger declines to write a row for a model it cannot
    /// price, so a Fable parent session recorded no savings at all.
    /// Test: itself.
    #[test]
    fn claude_5_fable_and_mythos_rates() {
        for (slug, cache_read) in [
            ("claude-fable-5-1", 0.25),
            ("claude-fable-5", 1.0),
            ("claude-mythos-5-1", 0.25),
            ("anthropic/claude-fable-5-1", 0.25),
            ("bedrock/us.anthropic.claude-mythos-5-1", 0.25),
        ] {
            let p = pricing(slug).unwrap_or_else(|| panic!("{slug} must be priced, not None"));
            assert_eq!(p.input, 10.0, "{slug} input rate");
            assert_eq!(p.output, 50.0, "{slug} output rate");
            assert_eq!(p.cache_read, cache_read, "{slug} cache-read rate");
            assert_eq!(p.cache_write, 12.50, "{slug} cache-write rate");
        }
    }

    /// Why (#13818): Opus 5 and Sonnet 5 had the prices of Opus 4 and Sonnet 4.
    /// Test: itself.
    #[test]
    fn claude_5_opus_and_sonnet_have_their_own_rates() {
        let opus = pricing("claude-opus-5").expect("opus 5 priced");
        assert_eq!(opus.input, 5.0);
        assert_eq!(opus.output, 25.0);
        let sonnet = pricing("claude-sonnet-5").expect("sonnet 5 priced");
        assert_eq!(sonnet.input, 2.0);
        assert_eq!(sonnet.output, 10.0);
    }

    /// Why: the GPT-5 and Gemini families must price via substring, most-specific
    /// first (nano/mini before the bare 5.4; flash-lite before flash).
    /// Test: itself.
    #[test]
    fn gpt5_and_gemini_rates() {
        assert_eq!(pricing("openai/gpt-5.5-pro-20260423").unwrap().input, 30.0);
        assert_eq!(pricing("openai/gpt-5.4-nano-20260317").unwrap().input, 0.20);
        assert_eq!(pricing("openai/gpt-5.4-mini-20260317").unwrap().input, 0.75);
        assert_eq!(pricing("openai/gpt-5.4-20260305").unwrap().input, 2.50);
        assert_eq!(pricing("google/gemini-2.5-flash-lite").unwrap().input, 0.10);
        assert_eq!(pricing("google/gemini-2.5-flash").unwrap().input, 0.30);
        assert_eq!(pricing("google/gemini-2.5-pro").unwrap().input, 1.25);
    }

    /// Why: an unknown model must be `None`, not a fabricated rate.
    /// Test: itself.
    #[test]
    fn unknown_model_is_none() {
        assert!(pricing("cohere/command-r-plus").is_none());
    }

    /// Why: the estimate math must be a plain per-million weighted sum.
    /// Test: itself.
    #[test]
    fn estimate_matches_hand_calc() {
        let p = Pricing {
            input: 3.0,
            output: 15.0,
            cache_read: 0.30,
            cache_write: 3.75,
        };
        // 1M input @3 + 1M output @15 + 1M cr @0.30 + 1M cw @3.75 = 22.05
        let cost = p.estimate_usd(1_000_000, 1_000_000, 1_000_000, 1_000_000);
        assert!((cost - 22.05).abs() < 1e-9, "cost was {cost}");
    }
}
