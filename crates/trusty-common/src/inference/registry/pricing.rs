//! Per-model pricing (issue #2402, epic #2400 Wave 1).
//!
//! Why: cost estimation (trusty-review's `compare` ranking, tga's SM accounting)
//! needs one pricing source rather than three hard-coded tables. This is the
//! seed the epic references ("pricing from trusty-review"), consolidating
//! tcode's Claude rates and trusty-review's GPT-5/Gemini rates into one lookup.
//! Rates are a documented BEST-EFFORT snapshot — the provider's authoritative
//! `usage.cost` (carried on [`crate::inference::Usage::cost_usd`]) is always
//! preferred when present; this table is the offline/CI fallback.
//! What: [`Pricing`] (USD per MILLION tokens, four buckets) and [`pricing`], a
//! substring lookup returning `Some(Pricing)` for known families, `None`
//! otherwise.
//! Test: inline `tests` — `claude_family_rates`, `claude_5_fable_and_mythos_rates`,
//! `gpt5_and_gemini_rates`, `unknown_model_is_none`, `estimate_matches_hand_calc`.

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
    /// USD per million cache-write tokens.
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
/// Why: the registry's pricing query. Substring matching (rather than exact
/// slugs) keeps version-stamped point releases priced without a table churn.
/// What: returns `Some(Pricing)` for the Claude, GPT-5, and Gemini families this
/// project uses; `None` for anything unrecognised (the caller then relies on the
/// provider's authoritative cost or reports "unknown"). Claude opus/sonnet/haiku
/// rates are from tcode `perf::pricing`; the Fable/Mythos rates are from the
/// bundled `claude-api` skill's published model table (see the arm's comment);
/// GPT-5/Gemini rates from trusty-review `llm::openrouter` (OpenRouter pricing
/// page, best-effort, 2026 snapshot).
/// Test: `claude_family_rates`, `claude_5_fable_and_mythos_rates`,
/// `gpt5_and_gemini_rates`, `unknown_model_is_none`.
pub fn pricing(model: &str) -> Option<Pricing> {
    let m = model.to_ascii_lowercase();

    // ── Claude family ──
    // #6972: the Fable/Mythos tier carries no `opus`/`sonnet`/`haiku` substring,
    // so before this arm existed a `claude-fable-5-1` parent session priced as
    // `None` and the divert savings ledger declined every row. Rates are the
    // published Anthropic first-party figures for `claude-fable-5`,
    // `claude-fable-5-1` and `claude-mythos-5-1` — $10.00 input / $50.00 output
    // per million tokens — from the bundled `claude-api` skill's model table
    // (cached 2026-06-24); Mythos 5.1 is the same underlying model at the same
    // price. `cache_read` is Fable 5.1's published $0.25/Mtok; Mythos 5.1's is
    // open at launch and inherits it rather than a fabricated figure. No
    // cache-write rate is published for the family, so it stays 0.0 under this
    // module's documented convention. Matched FIRST because it is the most
    // specific Claude arm.
    if m.contains("claude-fable") || m.contains("claude-mythos") {
        return Some(Pricing {
            input: 10.0,
            output: 50.0,
            cache_read: 0.25,
            cache_write: 0.0,
        });
    }
    if m.contains("claude-haiku") || m.contains("haiku-3") || m.contains("haiku-4") {
        return Some(Pricing {
            input: 0.80,
            output: 4.0,
            cache_read: 0.08,
            cache_write: 1.0,
        });
    }
    if m.contains("claude-opus") || m.contains("opus-4") {
        return Some(Pricing {
            input: 15.0,
            output: 75.0,
            cache_read: 1.50,
            cache_write: 18.75,
        });
    }
    if m.contains("claude-sonnet") || m.contains("sonnet-4") {
        return Some(Pricing {
            input: 3.0,
            output: 15.0,
            cache_read: 0.30,
            cache_write: 3.75,
        });
    }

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

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "pricing_claude_tests.rs"]
mod claude_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the Claude rates must match the authoritative tcode table.
    /// Test: itself.
    #[test]
    fn claude_family_rates() {
        let haiku = pricing("anthropic/claude-haiku-4-5").expect("haiku priced");
        assert_eq!(haiku.input, 0.80);
        assert_eq!(haiku.output, 4.0);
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
        for slug in [
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-mythos-5-1",
            "anthropic/claude-fable-5-1",
            "bedrock/us.anthropic.claude-mythos-5-1",
        ] {
            let p = pricing(slug).unwrap_or_else(|| panic!("{slug} must be priced, not None"));
            assert_eq!(p.input, 10.0, "{slug} input rate");
            assert_eq!(p.output, 50.0, "{slug} output rate");
            assert_eq!(p.cache_read, 0.25, "{slug} cache-read rate");
        }
    }

    /// Why (#6972): the Fable arm is matched before opus/sonnet/haiku, so it must
    /// not swallow a slug from another tier — and adding it must not have moved
    /// any existing Claude rate. Opus 5 and Sonnet 5 already priced through the
    /// bare `claude-opus` / `claude-sonnet` substrings before this change; this
    /// pins that they still resolve to the same rates they did.
    /// Test: itself.
    #[test]
    fn claude_5_opus_and_sonnet_keep_their_existing_rates() {
        let opus = pricing("claude-opus-5").expect("opus 5 priced");
        assert_eq!(opus.input, 15.0);
        assert_eq!(opus.output, 75.0);
        let sonnet = pricing("claude-sonnet-5").expect("sonnet 5 priced");
        assert_eq!(sonnet.input, 3.0);
        assert_eq!(sonnet.output, 15.0);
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
