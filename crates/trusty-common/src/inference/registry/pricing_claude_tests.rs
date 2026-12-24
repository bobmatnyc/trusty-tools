//! Claude price-table tests (#13818).
//!
//! Why: the table matched on the family word, so every Opus cost 15/75 and an
//! unknown version silently took an old price.
//! What: the published prices, every id form the workspace uses, and the
//! versions that must stay unpriced.
//! Test: this file.

use super::*;
use crate::inference::registry::cache_write_1h_rate;

/// `(model, input, 5-minute cache write, cache read, output)`, USD per million
/// tokens, from <https://platform.claude.com/docs/en/about-claude/pricing>,
/// read 2026-12-24. Haiku 5.5 has two prices and is tested on its own.
const PUBLISHED: &[(&str, f64, f64, f64, f64)] = &[
    ("claude-fable-5-2", 8.0, 10.0, 0.20, 40.0),
    ("claude-mythos-5-2", 8.0, 10.0, 0.20, 40.0),
    ("claude-fable-5-1", 10.0, 12.50, 0.25, 50.0),
    ("claude-mythos-5-1", 10.0, 12.50, 0.25, 50.0),
    ("claude-fable-5", 10.0, 12.50, 1.0, 50.0),
    ("claude-mythos-5", 10.0, 12.50, 1.0, 50.0),
    ("claude-opus-5-6", 4.0, 5.0, 0.20, 20.0),
    ("claude-opus-5-5", 4.0, 5.0, 0.20, 20.0),
    ("claude-opus-5", 5.0, 6.25, 0.50, 25.0),
    ("claude-opus-4-8", 5.0, 6.25, 0.50, 25.0),
    ("claude-opus-4-7", 5.0, 6.25, 0.50, 25.0),
    ("claude-opus-4-6", 5.0, 6.25, 0.50, 25.0),
    ("claude-opus-4-5", 5.0, 6.25, 0.50, 25.0),
    ("claude-opus-4-1", 15.0, 18.75, 1.50, 75.0),
    ("claude-opus-4", 15.0, 18.75, 1.50, 75.0),
    ("claude-sonnet-5-6", 2.0, 2.50, 0.10, 10.0),
    ("claude-sonnet-5-5", 2.0, 2.50, 0.10, 10.0),
    ("claude-sonnet-5", 2.0, 2.50, 0.20, 10.0),
    ("claude-sonnet-4-6", 3.0, 3.75, 0.30, 15.0),
    ("claude-sonnet-4-5", 3.0, 3.75, 0.30, 15.0),
    ("claude-sonnet-4", 3.0, 3.75, 0.30, 15.0),
    ("claude-haiku-4-5", 1.0, 1.25, 0.10, 5.0),
];

/// Why (#13818): each version has its own published price.
/// What: collects every mismatch, so one run names all wrong rows.
/// Test: itself.
#[test]
fn every_claude_version_has_its_published_price() {
    let wrong: Vec<String> = PUBLISHED
        .iter()
        .filter_map(|&(model, input, cache_write, cache_read, output)| {
            let want = Some(Pricing {
                input,
                output,
                cache_read,
                cache_write,
            });
            let got = pricing(model);
            (got != want).then(|| format!("{model}: got {got:?}, want {want:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "wrong prices:\n{}", wrong.join("\n"));
}

/// Why (#13818): the workspace writes one model in many forms, and each must
/// find the row of its own version.
/// What: `(id, listed model it names)` pairs must price alike.
/// Test: itself.
#[test]
fn every_id_form_prices_as_the_version_it_names() {
    for (id, model, input) in [
        // Dated, 1M-context and mixed-case ids.
        ("claude-opus-4-5-20260101", "claude-opus-4-5", 5.0),
        ("claude-opus-4-20250514", "claude-opus-4", 15.0),
        ("claude-opus-5-6[1m]", "claude-opus-5-6", 4.0),
        ("claude-sonnet-4-5-20250929[1m]", "claude-sonnet-4-5", 3.0),
        ("Anthropic/Claude-Opus-4", "claude-opus-4", 15.0),
        // Routing prefixes, with dashed and dotted versions.
        ("anthropic/claude-opus-4.8", "claude-opus-4-8", 5.0),
        ("anthropic/claude-sonnet-5.5", "claude-sonnet-5-5", 2.0),
        (
            "openrouter/anthropic/claude-haiku-4.5",
            "claude-haiku-4-5",
            1.0,
        ),
        ("bedrock/anthropic/claude-opus-4.8", "claude-opus-4-8", 5.0),
        ("bedrock/claude-sonnet-4-6", "claude-sonnet-4-6", 3.0),
        // Bedrock ids, inference profiles and ARNs.
        ("anthropic.claude-opus-5-5", "claude-opus-5-5", 4.0),
        ("us.anthropic.claude-sonnet-5-5", "claude-sonnet-5-5", 2.0),
        ("us-gov.anthropic.claude-opus-5-5", "claude-opus-5-5", 4.0),
        (
            "bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0",
            "claude-haiku-4-5",
            1.0,
        ),
        (
            "bedrock/global.anthropic.claude-opus-4-6-v1",
            "claude-opus-4-6",
            5.0,
        ),
        (
            "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-sonnet-5-5-20260901-v1:0",
            "claude-sonnet-5-5",
            2.0,
        ),
        (
            "bedrock/arn:aws:bedrock:us-east-2:111122223333:inference-profile/us.anthropic.claude-opus-5-5",
            "claude-opus-5-5",
            4.0,
        ),
        // Names without the `claude-` head.
        ("opus-4-7", "claude-opus-4-7", 5.0),
        ("haiku-4-5", "claude-haiku-4-5", 1.0),
    ] {
        let price = pricing(id);
        assert_eq!(price.map(|p| p.input), Some(input), "{id}");
        assert_eq!(price, pricing(model), "{id} must price as {model}");
    }
}

/// Why (#13818): an unlisted version took its family's old price, and a longer
/// version must never be read as a shorter one.
/// Test: itself.
#[test]
fn an_unlisted_claude_version_has_no_price() {
    for model in [
        "claude-opus-5-7",
        "claude-opus-5-50",
        "claude-opus-5-5-preview",
        "claude-opus-6",
        "claude-sonnet-4-7",
        "claude-fable-5-3",
        "claude-haiku-4",
        "claude-3-5-haiku-20241022",
        "claude-haiku-3-5",
        "anthropic/claude-opus-9.9",
        "anthropic/claude-opus-4.6-fast",
        "anthropic/claude-haiku",
        "my-claude-opus-5-5",
        "arn:aws:bedrock:us-east-1:111122223333:agent/claude-opus-5-5",
    ] {
        assert_eq!(pricing(model), None, "{model} must be unknown");
    }
}

/// Why (#13818): the Haiku 5.5 price depends on the prompt size of one
/// request, which `pricing` is not told.
/// Test: itself.
#[test]
fn haiku_5_5_has_no_price_without_a_prompt_size() {
    for model in [
        "claude-haiku-5-5",
        "bedrock/us.anthropic.claude-haiku-5-5",
        "apac.anthropic.claude-haiku-5-5-20260901-v1:0",
    ] {
        assert_eq!(pricing(model), None, "{model}");
    }
}

/// Why (#13818): each Haiku 5.5 request is priced alone, by its whole prompt.
/// What: 100,000 tokens is the last prompt at the lower price; a model with one
/// price ignores the size, and an unlisted version stays unknown.
/// Test: itself.
#[test]
fn haiku_5_5_is_priced_by_the_prompt_size_of_one_request() {
    let short = Pricing {
        input: 0.10,
        output: 0.50,
        cache_read: 0.01,
        cache_write: 0.125,
    };
    let long = Pricing {
        input: 0.50,
        output: 2.50,
        cache_read: 0.05,
        cache_write: 0.625,
    };
    for (prompt, want) in [(0, short), (100_000, short), (100_001, long)] {
        let got = pricing_for_prompt("claude-haiku-5-5", prompt);
        assert_eq!(got, Some(want), "prompt of {prompt} tokens");
    }
    for model in ["claude-opus-5-6", "openai/gpt-5.5"] {
        assert_eq!(pricing_for_prompt(model, 500_000), pricing(model));
    }
    assert_eq!(pricing_for_prompt("claude-haiku-5-6", 1), None);
}

/// Why (#13818): a 1-hour cache write costs more than the 5-minute one.
/// Test: itself.
#[test]
fn one_hour_cache_writes_have_their_published_price() {
    for (model, prompt, want) in [
        ("claude-fable-5-2", 1, 16.0),
        ("claude-mythos-5-1", 1, 20.0),
        ("claude-fable-5", 1, 20.0),
        ("claude-opus-5-6", 1, 8.0),
        ("claude-opus-4-8", 1, 10.0),
        ("claude-opus-4-1", 1, 30.0),
        ("claude-sonnet-5-6", 1, 4.0),
        ("claude-sonnet-5", 1, 4.0),
        ("claude-sonnet-4-6", 1, 6.0),
        ("claude-haiku-5-5", 100_000, 0.20),
        ("claude-haiku-5-5", 100_001, 1.0),
        ("claude-haiku-4-5", 1, 2.0),
    ] {
        assert_eq!(cache_write_1h_rate(model, prompt), Some(want), "{model}");
    }
    assert_eq!(cache_write_1h_rate("claude-opus-5-7", 1), None);
    assert_eq!(cache_write_1h_rate("openai/gpt-5.5", 1), None);
}

/// Why (#13818): the Claude change must not move another vendor's price. This
/// guard passes before and after the fix.
/// Test: itself.
#[test]
fn non_claude_prices_are_unchanged() {
    for (model, input, output) in [
        ("openai/gpt-5.5-pro-20260423", 30.0, 180.0),
        ("openai/gpt-5.5", 5.0, 30.0),
        ("openai/gpt-5.4-nano-20260317", 0.20, 1.25),
        ("openai/gpt-5.4-mini-20260317", 0.75, 4.50),
        ("openai/gpt-5.4-20260305", 2.50, 15.0),
        ("google/gemini-2.5-flash-lite", 0.10, 0.40),
        ("google/gemini-2.5-flash", 0.30, 2.50),
        ("google/gemini-2.5-pro", 1.25, 10.0),
    ] {
        let want = Pricing {
            input,
            output,
            cache_read: 0.0,
            cache_write: 0.0,
        };
        assert_eq!(pricing(model), Some(want), "{model}");
    }
    assert_eq!(pricing("openai/gpt-4o-mini"), None);
}
