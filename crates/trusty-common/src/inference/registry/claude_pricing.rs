//! Published Claude prices, one row per model version (#13818).
//!
//! Why: a match on the family word gave every Opus one price and an unknown
//! version an old one. A wrong price reads as a measurement; no price does not.
//! What: the first-party list prices from
//! <https://platform.claude.com/docs/en/about-claude/pricing>, read 2026-12-24,
//! keyed by the exact version. A version that is not listed has no price.
//!
//! Not covered: fast mode, the batch discount, and regional multipliers (which
//! include the premium on Bedrock's geographic inference profiles). A Bedrock id
//! gets the standard first-party price of the model it names.
//! Test: `pricing_claude_tests.rs`.

use super::pricing::Pricing;

/// The largest prompt, in tokens, billed at Haiku 5.5's lower price.
const HAIKU_5_5_SHORT_PROMPT_MAX: u64 = 100_000;

/// One published price row, USD per million tokens.
#[derive(Clone, Copy)]
struct Rates {
    input: f64,
    cache_write_5m: f64,
    cache_write_1h: f64,
    cache_read: f64,
    output: f64,
}

impl Rates {
    /// A row in the column order of the published table.
    const fn new(
        input: f64,
        cache_write_5m: f64,
        cache_write_1h: f64,
        cache_read: f64,
        output: f64,
    ) -> Self {
        Self {
            input,
            cache_write_5m,
            cache_write_1h,
            cache_read,
            output,
        }
    }

    /// The shared type; its one cache-write field holds the 5-minute rate.
    fn pricing(self) -> Pricing {
        Pricing {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write_5m,
        }
    }
}

/// How one model version is priced.
#[derive(Clone, Copy)]
enum Price {
    /// One price for every request.
    Flat(Rates),
    /// The price of a whole request depends on its prompt size.
    ByPrompt {
        /// Largest prompt billed at `short`, in tokens.
        short_max: u64,
        short: Rates,
        long: Rates,
    },
}

impl Price {
    /// The row that bills one request with a prompt of `prompt_tokens`.
    fn at(self, prompt_tokens: u64) -> Rates {
        match self {
            Self::Flat(rates) => rates,
            Self::ByPrompt {
                short_max, short, ..
            } if prompt_tokens <= short_max => short,
            Self::ByPrompt { long, .. } => long,
        }
    }
}

/// Whether `model` names a Claude model, listed or not.
pub(super) fn is_claude(model: &str) -> bool {
    model.to_ascii_lowercase().contains("claude") || price(model).is_some()
}

/// The price of `model` when it does not depend on the prompt size.
///
/// Test: `every_claude_version_has_its_published_price`,
/// `haiku_5_5_has_no_price_without_a_prompt_size`.
pub(super) fn flat(model: &str) -> Option<Pricing> {
    match price(model)? {
        Price::Flat(rates) => Some(rates.pricing()),
        Price::ByPrompt { .. } => None,
    }
}

/// The price of one request to `model` with a prompt of `prompt_tokens`.
///
/// Test: `haiku_5_5_is_priced_by_the_prompt_size_of_one_request`.
pub(super) fn for_prompt(model: &str, prompt_tokens: u64) -> Option<Pricing> {
    Some(price(model)?.at(prompt_tokens).pricing())
}

/// USD per million tokens written to Claude's 1-hour cache by one request.
///
/// Why: [`Pricing::cache_write`] is the 5-minute rate, and a new field there
/// would break every caller that builds the struct.
/// What: `prompt_tokens` counts all input tokens of the request, cache reads and
/// writes included. `None` for an unlisted or a non-Claude model.
/// Test: `one_hour_cache_writes_have_their_published_price`.
pub fn cache_write_1h_rate(model: &str, prompt_tokens: u64) -> Option<f64> {
    Some(price(model)?.at(prompt_tokens).cache_write_1h)
}

/// The published price of the version `model` names; `None` when not listed.
///
/// Test: `every_id_form_prices_as_the_version_it_names`,
/// `an_unlisted_claude_version_has_no_price`.
fn price(model: &str) -> Option<Price> {
    // Columns: input, 5m cache write, 1h cache write, cache read, output.
    let rates = match version(model)?.as_str() {
        "claude-fable-5-2" | "claude-mythos-5-2" => Rates::new(8.0, 10.0, 16.0, 0.20, 40.0),
        "claude-fable-5-1" | "claude-mythos-5-1" => Rates::new(10.0, 12.50, 20.0, 0.25, 50.0),
        "claude-fable-5" | "claude-mythos-5" => Rates::new(10.0, 12.50, 20.0, 1.0, 50.0),
        "claude-opus-5-6" | "claude-opus-5-5" => Rates::new(4.0, 5.0, 8.0, 0.20, 20.0),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6"
        | "claude-opus-4-5" => Rates::new(5.0, 6.25, 10.0, 0.50, 25.0),
        "claude-opus-4-1" | "claude-opus-4" => Rates::new(15.0, 18.75, 30.0, 1.50, 75.0),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => Rates::new(2.0, 2.50, 4.0, 0.10, 10.0),
        "claude-sonnet-5" => Rates::new(2.0, 2.50, 4.0, 0.20, 10.0),
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" => {
            Rates::new(3.0, 3.75, 6.0, 0.30, 15.0)
        }
        "claude-haiku-5-5" => {
            return Some(Price::ByPrompt {
                short_max: HAIKU_5_5_SHORT_PROMPT_MAX,
                short: Rates::new(0.10, 0.125, 0.20, 0.01, 0.50),
                long: Rates::new(0.50, 0.625, 1.0, 0.05, 2.50),
            });
        }
        "claude-haiku-4-5" => Rates::new(1.0, 1.25, 2.0, 0.10, 5.0),
        _ => return None,
    };
    Some(Price::Flat(rates))
}

/// `model` reduced to `claude-<family>-<version>`, dashes only.
///
/// What: lowercases; drops a `[1m]` suffix and any `/`-separated routing prefix
/// (an ARN keeps its own `/`); drops the Bedrock vendor head, date and `-v<N>`
/// through [`model_family`](crate::claude_temperature::model_family); writes
/// `4.8` as `4-8`; and adds a missing `claude-` head. Any other extra text stays,
/// so the exact match in [`price`] fails. `None` for an ARN that names no model.
/// Test: `every_id_form_prices_as_the_version_it_names`.
fn version(model: &str) -> Option<String> {
    let lower = model.trim().to_ascii_lowercase();
    let id = lower.strip_suffix("[1m]").unwrap_or(&lower);
    let id = match id.find("arn:") {
        Some(start) => &id[start..],
        None => id.rsplit('/').next().unwrap_or(id),
    };
    let family = crate::claude_temperature::model_family(id)?.replace('.', "-");
    if family.starts_with("claude-") {
        Some(family)
    } else {
        Some(format!("claude-{family}"))
    }
}
