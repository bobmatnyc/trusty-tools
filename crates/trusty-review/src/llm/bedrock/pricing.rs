//! Bedrock pricing table and cost estimation.
//!
//! Why: extracted from `bedrock/mod.rs` to keep file sizes under the 500-line
//! cap while keeping pricing logic independently testable.
//! What: `bedrock_rates`, `normalize_model_family`, and
//! `estimate_bedrock_cost_usd` — the full pricing lookup chain. An id with no
//! price entry is unpriced (`None`), never a `0.0` that reads as measured
//! (#13849). Cache-token pricing lives in the sibling `usage` module.
//! Test: `bedrock_cost_estimate_*` and `bedrock_normalize_model_family_*`
//! tests live in `bedrock/tests.rs`.

use tracing::warn;

use super::usage::ConverseUsage;
use super::{INFERENCE_PROFILE_PREFIXES, arn};

/// The inference-profile prefix billed at the global on-demand rate.
const GLOBAL_PROFILE_PREFIX: &str = "global.";

/// Prompt-cache rates for one profile kind, in USD per million tokens.
///
/// `write` is the default-TTL (5-minute) cache-write rate; a write at any other
/// TTL has no known rate and leaves the call unpriced (#13849).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheRates {
    /// Rate for `usage.cacheReadInputTokens`.
    pub read: f64,
    /// Rate for `usage.cacheWriteInputTokens` at the default 5-minute TTL.
    pub write: f64,
}

/// On-demand rates for one model under one profile kind, in USD per million
/// tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    /// Rate for `usage.inputTokens`.
    pub input: f64,
    /// Rate for `usage.outputTokens`.
    pub output: f64,
    /// #13849: prompt-cache rates; `None` when AWS publishes none for the model.
    pub cache: Option<CacheRates>,
}

impl Rates {
    /// Input and output rates with no published cache rate.
    const fn new(input: f64, output: f64) -> Self {
        Self {
            input,
            output,
            cache: None,
        }
    }

    /// The same rates with the given cache-read and default-TTL cache-write rates.
    const fn cached(self, read: f64, write: f64) -> Self {
        Self {
            cache: Some(CacheRates { read, write }),
            ..self
        }
    }
}

/// Rates for one model family under each profile kind.
struct FamilyRates {
    /// Rate for a `global.` cross-region inference profile.
    global: Rates,
    /// Rate for a geographic profile (`us.`, `eu.`, `ap.`, `jp.`) or a bare id.
    geo: Rates,
}

impl FamilyRates {
    /// One rate for both profile kinds (models with no global premium).
    const fn flat(rates: Rates) -> Self {
        Self {
            global: rates,
            geo: rates,
        }
    }
}

/// Bedrock on-demand rates for `model`, or `None` when it is unpriced.
///
/// Why: surfaces cost estimates in [`LlmResponse`](crate::llm::LlmResponse)
/// for `run` and `compare`. AWS bills a geographic inference profile (`us.`
/// and the other geo prefixes) at the "Regional" rate, 10% above the `global.`
/// rate for Claude 4.5 and later and for Ergo, so the prefix must pick the
/// rate before it is stripped. #13849: an unknown id used to price at
/// `(0.0, 0.0)`, a cost that looked measured; it is now `None`.
/// What: a Bedrock model ARN is first replaced by the model id it embeds
/// (#9200); an application-inference-profile ARN embeds none, so it is
/// unpriced, with a warn log. Then reads whether the id carries the `global.`
/// prefix, strips any inference-profile prefix, normalises date/version
/// suffixes via [`normalize_model_family`], and returns the matching family's
/// global or geo rate. Unknown ids → `None` with a warn log.
/// Test: `bedrock_cost_estimate_matches_price_list_per_profile`,
/// `bedrock_cost_estimate_haiku_date_versioned`,
/// `bedrock_cost_estimate_unknown_model_is_unpriced`,
/// `arn_pricing_resolves_the_embedded_model_or_reports_unpriced`.
pub fn bedrock_rates(model: &str) -> Option<Rates> {
    // #9200: price an ARN as the model it names; never guess a hidden one.
    let model = match arn::parse(model) {
        None => model,
        Some(parsed) => match parsed.priced_model() {
            Some(embedded) => embedded,
            None => {
                warn!(
                    model = %arn::mask_account_ids(model),
                    "Bedrock application inference profile is unpriced: its ARN does not \
                     name the model it runs, so its cost is reported as null"
                );
                return None;
            }
        },
    };
    let is_global = model.starts_with(GLOBAL_PROFILE_PREFIX);
    let after_geo = INFERENCE_PROFILE_PREFIXES
        .iter()
        .find_map(|pfx| model.strip_prefix(pfx))
        .unwrap_or(model);

    match family_rates(normalize_model_family(after_geo)) {
        Some(rates) if is_global => Some(rates.global),
        Some(rates) => Some(rates.geo),
        None => {
            // #13849: unpriced, never a $0 that reads as measured.
            warn!(
                model = %model,
                "BedrockProvider: no pricing entry for model id — cost is unpriced (null)"
            );
            None
        }
    }
}

/// Price table keyed by normalised model family (no profile prefix, no
/// date/version suffix).
///
/// Source for every Claude entry: AWS Price List API, service code
/// `AmazonBedrockFoundationModels`, region `us-east-1`, retrieved 2026-10-05
/// (input/output), and the offer file
/// <https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonBedrockFoundationModels/current/us-east-1/index.csv>
/// (cache read and default-TTL cache write, #13849).
/// Global rates are the `*_Global` / `*_global_standard` usage types; geo rates
/// are the regional `InputTokenCount` / `input_tokens_standard` usage types.
/// SKUs are listed as input-global, output-global / input-geo, output-geo.
/// Cache rates are written `.cached(read, write)`.
fn family_rates(family: &str) -> Option<FamilyRates> {
    let rates = match family {
        // Claude Sonnet 5.5 — default reviewer (Bob 2026-10-05). Effective
        // 2026-09-01. SKUs PXMCKMF8EGSRB3GB, HP32J6RXJZ3XYFUM /
        // 6TG78WT6WYJUVS72, ZNY2E4B6MTPHYXVH.
        "anthropic.claude-sonnet-5-5" => FamilyRates {
            global: Rates::new(2.00, 10.00).cached(0.10, 2.50),
            geo: Rates::new(2.20, 11.00).cached(0.11, 2.75),
        },
        // Claude Opus 5.5 — compare set. Effective 2026-09-01. SKUs
        // KVG5FBPDJPKF5TJY, MWH4TD2A4D5CEBAP / J9QFZT8WAQABG9ZX, FCRGDQ596BG7EQKH.
        "anthropic.claude-opus-5-5" => FamilyRates {
            global: Rates::new(4.00, 20.00).cached(0.20, 5.00),
            geo: Rates::new(4.40, 22.00).cached(0.22, 5.50),
        },
        // #10757: Claude Haiku 5.5 — compare set. Effective 2026-11-01
        // (Price List retrieved 2026-11-22). SKUs CT2JY6DA5N94ZAXN,
        // 9C6E7ATQE23Q4W66 / GWDHRAKM6RFD2XYJ, KYPW3D8EBWFD83XS.
        "anthropic.claude-haiku-5-5" => FamilyRates {
            global: Rates::new(0.10, 0.50).cached(0.01, 0.125),
            geo: Rates::new(0.11, 0.55).cached(0.011, 0.1375),
        },
        // Claude Sonnet 4.6 — compare set. Effective 2026-09-01. SKUs
        // 4BCSX42248MW35W4, CMWTKXQCAJ2T8A4U / KPFGPZJ8VWMREGAV, GMB9AQ5DYNAGYZEC.
        "anthropic.claude-sonnet-4-6" => FamilyRates {
            global: Rates::new(3.00, 15.00).cached(0.30, 3.75),
            geo: Rates::new(3.30, 16.50).cached(0.33, 4.125),
        },
        // Claude Sonnet 4.5. Effective 2026-09-01. SKUs GJ7NHAXUYKGEHMVV,
        // W4BVSJCZM5M9FZYT / SSK4DT4JBRUQJYP5, 3YN5KGC2HJU9VC5A.
        "anthropic.claude-sonnet-4-5" => FamilyRates {
            global: Rates::new(3.00, 15.00).cached(0.30, 3.75),
            geo: Rates::new(3.30, 16.50).cached(0.33, 4.125),
        },
        // Claude Haiku 4.5 — default verifier/summarizer; matches the
        // date-versioned id after normalisation. Effective 2026-09-01. SKUs
        // DY4B4Q3TRTAY8V6G, XADKFYXVGBFBJSU7 / JQDUC8Q4K8C6GSGH, X629GDA2GXAP6R54.
        "anthropic.claude-haiku-4-5" => FamilyRates {
            global: Rates::new(1.00, 5.00).cached(0.10, 1.25),
            geo: Rates::new(1.10, 5.50).cached(0.11, 1.375),
        },
        // Claude Opus 4.8. Effective 2026-09-01. SKUs UF2KA578YZK6T9UE,
        // DWUA6RYSEUDBTPA4 / 4AVHTD2NXFKSU6HU, YKJ5FPMCZAQF5BHF.
        "anthropic.claude-opus-4-8" => FamilyRates {
            global: Rates::new(5.00, 25.00).cached(0.50, 6.25),
            geo: Rates::new(5.50, 27.50).cached(0.55, 6.875),
        },
        // Legacy Claude 3.5 Sonnet v2 (one rate, no global profile, no
        // published cache rate). Effective 2026-07-01. SKUs G9H8GZD6JNDG8SYS,
        // XGQXAJ2EEBAXERX5.
        "anthropic.claude-3-5-sonnet" => FamilyRates::flat(Rates::new(3.00, 15.00)),
        // Legacy Claude 3 Haiku (one rate, no global profile, no published
        // cache rate). Effective 2026-07-01. SKUs XQ9Q5XG2HVDMTF2S, NNM89KRFHHY9RWAT.
        "anthropic.claude-3-haiku" => FamilyRates::flat(Rates::new(0.25, 1.25)),
        // #11527: Amazon Nova Pro — default verifier. Service code
        // `AmazonBedrock`, effective 2026-11-01. SKUs 8X836UXRHN5Q5T2H,
        // ARFVY95XGU794VBG (on-demand; no separate global rate). #13849: cache
        // read 0.20, cache write 0.00 (one rate).
        "amazon.nova-pro" => FamilyRates::flat(Rates::new(0.80, 3.20).cached(0.20, 0.00)),
        // #13849: Amazon Ergo 1.0 — geo and global profiles only; a bare id
        // prices at geo. Service code `AmazonBedrock`, region `us-east-1`,
        // effective 2026-12-01, offer file
        // <https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonBedrock/current/us-east-1/index.csv>;
        // model card
        // <https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-amazon-ergo-1-0.html>.
        // SKUs global / geo: input 3QTBVVN44MZYK4NS / 3CS6G5MY9MU7T45M, output
        // M666GNW44SN7XB4N / 2CH48SYFP54AX4EJ, cache read 4W3QXBQ8TE36XHNC /
        // BB43MC5JJUVZQHVW, cache write FXDT9RXT4TQ5B6TC / YFENDABT7TPZT7CT.
        "amazon.ergo-1.0" => FamilyRates {
            global: Rates::new(1.00, 3.00).cached(0.03, 1.25),
            geo: Rates::new(1.10, 3.30).cached(0.033, 1.375),
        },
        _ => return None,
    };
    Some(rates)
}

/// Normalise a model id by stripping date/version suffixes of the form
/// `-YYYYMMDD-vN:N` (e.g. `-20251001-v1:0`) so date-stamped Bedrock ids
/// match the short family-prefix entry in the pricing table.
///
/// Why: Bedrock uses date-versioned inference-profile ids (e.g.
/// `anthropic.claude-haiku-4-5-20251001-v1:0`) that would not match a
/// short key like `anthropic.claude-haiku-4-5` without normalization,
/// causing the pricing lookup to miss.
/// What: scans from the end of the string for a `-vN:N` version tag
/// (optionally preceded by `-YYYYMMDD`) and strips everything from the
/// first date segment onwards.  Returns the input unchanged if no suffix
/// is found.
/// Test: `bedrock_normalize_model_family_strips_suffix`,
/// `bedrock_cost_estimate_haiku_date_versioned`.
pub fn normalize_model_family(model: &str) -> &str {
    // Look for a `-vN:N` or `-vN` suffix, optionally preceded by a date segment
    // `-YYYYMMDD`.  Walk backwards through '-'-delimited segments.
    // Strategy: find the first '-'-separated segment that looks like a date
    // (8 digits) and strip from there.  If no date segment, look for a version
    // segment (`v` followed by digits/colons) and strip from there.
    let mut end = model.len();

    // Walk segments from the right.
    while let Some(dash_pos) = model[..end].rfind('-') {
        let segment = &model[dash_pos + 1..end];

        let is_date_segment = segment.len() == 8 && segment.bytes().all(|b| b.is_ascii_digit());
        let is_version_segment = segment.starts_with('v')
            && segment[1..]
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b':');

        if is_date_segment || is_version_segment {
            end = dash_pos;
            // Keep stripping — a date segment may be followed by a version segment.
        } else {
            break;
        }
    }

    &model[..end]
}

/// Compute USD cost estimate from input/output token counts and model id.
///
/// Why: surfaces per-call cost in `compare` mode so operators can rank models
/// by cost-efficiency.
/// What: prices a call with no cache tokens through
/// [`ConverseUsage::cost_usd`]; `None` for an unpriced model (#13849).
/// Test: `bedrock_cost_estimate_sonnet`,
/// `bedrock_cost_estimate_unknown_model_is_unpriced`.
pub fn estimate_bedrock_cost_usd(
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
) -> Option<f64> {
    ConverseUsage {
        input_tokens,
        output_tokens,
        ..ConverseUsage::default()
    }
    .cost_usd(model)
}
