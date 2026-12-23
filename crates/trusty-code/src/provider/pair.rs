//! Provider + model pairs: an explicit provider beside the model, and the
//! per-pair capability table (#12518).
//!
//! Why: the slug prefix alone picked the backend, so a plain `vendor/model`
//! always went to OpenRouter and the same model could not be named on two
//! backends (Kimi K3 is served by Bedrock AND OpenRouter). What a request may
//! carry also depends on the pair, not the backend: Ergo on Bedrock rejects
//! `temperature` and a cache point after a tool result, takes one after the
//! system prompt (#12699), and needs a large completion budget.
//! What: [`RouteProvider`] is the closed set of backends tcode routes to; an
//! unknown name fails to parse. [`route_slug`] folds a provider into the
//! routing slug every layer already carries, so no wire type changes.
//! [`pair_capabilities`] answers caching, temperature, reasoning replay and
//! minimum `max_tokens` for a slug, and [`shape_request`] applies them.
//! Test: `provider::pair_tests::*`.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use trusty_common::inference::{ChatRequest, registry::ProviderId};

use super::CachePlacement;

/// A backend tcode can route a model to.
///
/// Why: a closed enum makes an unknown provider a parse error at the CLI,
/// the config and `task.run`, never a silent fallback to OpenRouter.
/// What: one variant per transport `crate::llm::DispatchingLlmClient`
/// reaches. Serialises as its lowercase name.
/// Test: `provider::pair_tests::provider_names_parse_and_unknown_is_an_error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum RouteProvider {
    /// OpenRouter (the default for a slug with no routing prefix).
    OpenRouter,
    /// AWS Bedrock Converse.
    Bedrock,
    /// Fireworks AI.
    Fireworks,
    /// Together.ai.
    Together,
    /// AtlasCloud.
    AtlasCloud,
    /// A local OpenAI-compatible server (Ollama by default).
    Local,
}

/// Every [`RouteProvider`], in the order an error message lists them.
const ALL_PROVIDERS: [RouteProvider; 6] = [
    RouteProvider::OpenRouter,
    RouteProvider::Bedrock,
    RouteProvider::Fireworks,
    RouteProvider::Together,
    RouteProvider::AtlasCloud,
    RouteProvider::Local,
];

impl RouteProvider {
    /// The canonical name, which is also the slug routing prefix.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Bedrock => "bedrock",
            Self::Fireworks => "fireworks",
            Self::Together => "together",
            Self::AtlasCloud => "atlascloud",
            Self::Local => "local",
        }
    }
}

impl fmt::Display for RouteProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A provider name tcode does not route to.
///
/// Test: `provider::pair_tests::provider_names_parse_and_unknown_is_an_error`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "unknown provider `{0}`; expected one of: openrouter, bedrock, fireworks, together, atlascloud, local (alias ollama)"
)]
pub struct UnknownProvider(pub String);

impl FromStr for RouteProvider {
    type Err = UnknownProvider;

    /// Case-insensitive; `ollama` is an alias for [`RouteProvider::Local`].
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let name = raw.trim().to_ascii_lowercase();
        if name == "ollama" {
            return Ok(Self::Local);
        }
        ALL_PROVIDERS
            .into_iter()
            .find(|p| p.as_str() == name)
            .ok_or_else(|| UnknownProvider(raw.to_string()))
    }
}

impl TryFrom<String> for RouteProvider {
    type Error = UnknownProvider;
    fn try_from(raw: String) -> Result<Self, Self::Error> {
        raw.parse()
    }
}

impl From<RouteProvider> for String {
    fn from(provider: RouteProvider) -> Self {
        provider.as_str().to_string()
    }
}

/// The backend `slug` reaches with no explicit provider.
///
/// Why: one answer shared with the transports, so [`route_slug`] adds a
/// prefix only when the slug would otherwise go somewhere else.
/// What: `local/` and `ollama/` are Local (the shared registry's rule);
/// otherwise `crate::provider::provider_for`'s name, with OpenRouter for
/// every slug it does not claim.
/// Test: `provider::pair_tests::routed_provider_follows_the_slug_prefix`.
pub fn routed_provider(slug: &str) -> RouteProvider {
    if ProviderId::from_slug_prefix(slug) == Some(ProviderId::Local) {
        return RouteProvider::Local;
    }
    match super::provider_for(slug).name() {
        "bedrock" => RouteProvider::Bedrock,
        "fireworks" => RouteProvider::Fireworks,
        "together" => RouteProvider::Together,
        "atlascloud" => RouteProvider::AtlasCloud,
        _ => RouteProvider::OpenRouter,
    }
}

/// The routing slug for `model` sent to `provider`.
///
/// Why: every layer below the input boundary (agent loop, dispatcher,
/// transports, pricing) already routes on one slug string; folding the
/// provider into it keeps those layers and the shared wire types unchanged.
/// What: `None` returns `model` unchanged, so an unset provider changes
/// nothing. `Some(p)` returns `model` unchanged when it already routes to
/// `p`, else `"<p>/<model>"`. For OpenRouter the added `openrouter/` marker is
/// stripped again on the wire (`OpenAiCompatClient::wire_model`) only when
/// the rest would route elsewhere, so a real `openrouter/auto` is untouched.
/// Test: `provider::pair_tests::route_slug_unset_provider_is_unchanged`,
/// `provider::pair_tests::route_slug_forces_the_named_backend`.
pub fn route_slug(provider: Option<RouteProvider>, model: &str) -> String {
    match provider {
        Some(p) if routed_provider(model) != p => format!("{}/{model}", p.as_str()),
        _ => model.to_string(),
    }
}

/// `slug` with a forced `openrouter/` marker removed, when it has one.
///
/// What: strips `openrouter/` only when the remainder would route to a
/// backend other than OpenRouter; `openrouter/auto` is returned whole.
/// Test: `provider::pair_tests::forced_openrouter_marker_is_stripped_only_when_forced`.
pub fn strip_forced_openrouter(slug: &str) -> &str {
    match slug.strip_prefix("openrouter/") {
        Some(rest) if routed_provider(rest) != RouteProvider::OpenRouter => rest,
        _ => slug,
    }
}

/// Bedrock inference-profile region heads (`us.amazon.ergo-1.0`).
const BEDROCK_REGION_HEADS: [&str; 7] = ["us", "eu", "apac", "global", "us-gov", "jp", "au"];

/// The Bedrock base model id inside a Bedrock slug, lowercase.
///
/// What: drops the `bedrock/` prefix and any ARN path head (everything to
/// the last `/`), then one inference-profile region head. An application
/// inference profile ARN hides the model and matches no table entry.
/// Test: `provider::pair_tests::bedrock_base_id_strips_prefix_arn_and_region`.
pub fn bedrock_base_id(slug: &str) -> String {
    let id = slug.rsplit_once('/').map_or(slug, |(_, id)| id);
    let id = match id.split_once('.') {
        Some((head, rest))
            if BEDROCK_REGION_HEADS.contains(&head.to_ascii_lowercase().as_str()) =>
        {
            rest
        }
        _ => id,
    };
    id.to_ascii_lowercase()
}

/// The provider and provider-native model id a slug addresses.
///
/// Test: `provider::pair_tests::pair_of_splits_every_required_pair`.
pub fn pair_of(slug: &str) -> (RouteProvider, String) {
    let provider = routed_provider(slug);
    let native = match provider {
        RouteProvider::Bedrock => bedrock_base_id(slug),
        RouteProvider::OpenRouter => strip_forced_openrouter(slug).to_ascii_lowercase(),
        _ => slug
            .split_once('/')
            .map_or(slug, |(_, rest)| rest)
            .to_ascii_lowercase(),
    };
    (provider, native)
}

/// What one provider + model pair accepts.
///
/// Why: the request builders need per-pair facts, not per-backend ones.
/// What: `cache` is the placement a `DailyDriver` run sends and the markers
/// shaping keeps; `temperature` false means the
/// pair rejects the field; `reasoning_replay` false means prior reasoning
/// blocks are not sent back; `min_max_tokens` is the smallest completion cap
/// the pair is sent; `max_output_tokens` the largest it accepts, when known.
/// Test: `provider::pair_tests::pair_capabilities_cover_every_required_pair`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairCapabilities {
    /// Which cache markers may be sent ([`CachePlacement::NONE`]: none).
    pub cache: CachePlacement,
    /// Whether the pair accepts a `temperature`.
    pub temperature: bool,
    /// Whether reasoning blocks from earlier turns are replayed.
    pub reasoning_replay: bool,
    /// The smallest `max_tokens` the pair is sent, when it has one.
    pub min_max_tokens: Option<u32>,
    /// The largest `max_tokens` the pair accepts, when verified (#12738).
    /// `None` for every row today: no maximum is recorded from a live answer.
    pub max_output_tokens: Option<u32>,
}

/// One row of [`PAIRS`]: provider, native-id prefix, capabilities.
type PairRow = (RouteProvider, &'static str, PairCapabilities);

/// The pairs with known capabilities. A native id matches a row when it
/// starts with the row's prefix, so dated or versioned ids match too.
// #12518: Ergo facts are from MB1786 (#12453); #12699: Ergo takes one system
// cache point (Stage 1, ~1,000 requests, 0 errors). #12703: GLM 5.3 on Bedrock
// takes the same one system cache point (live: read after a tool call, 0
// errors). Kimi K3/K3.1 and Qwen3 Coder Next on Bedrock reject it live, so they
// send none; Kimi still reads from cache (Bedrock caches it without a marker).
// The OpenRouter rows keep none. The rejected-field retry covers a wrong
// `temperature` guess.
const PAIRS: &[PairRow] = &[
    (
        RouteProvider::Bedrock,
        "amazon.ergo-",
        PairCapabilities {
            // #12699: system only; message and tool-result points stay off (#12453).
            cache: CachePlacement::SYSTEM,
            temperature: false,
            reasoning_replay: true,
            min_max_tokens: Some(8192),
            max_output_tokens: None,
        },
    ),
    (
        RouteProvider::Bedrock,
        "moonshotai.kimi-k3",
        PairCapabilities {
            // #12703: Bedrock rejects Kimi's cachePoint and temperature fields.
            cache: CachePlacement::NONE,
            temperature: false,
            reasoning_replay: true,
            min_max_tokens: None,
            max_output_tokens: None,
        },
    ),
    (
        RouteProvider::OpenRouter,
        "moonshotai/kimi-k3",
        PairCapabilities {
            cache: CachePlacement::NONE,
            temperature: true,
            reasoning_replay: true,
            min_max_tokens: None,
            max_output_tokens: None,
        },
    ),
    (
        RouteProvider::Bedrock,
        "qwen.qwen3-coder-next",
        PairCapabilities {
            // #12703: Bedrock answers a system cachePoint with AccessDenied.
            cache: CachePlacement::NONE,
            temperature: true,
            reasoning_replay: false,
            min_max_tokens: None,
            max_output_tokens: None,
        },
    ),
    (
        RouteProvider::Bedrock,
        "zai.glm-5.3",
        PairCapabilities {
            // #12703: GLM had no Bedrock row; one system cache point, as Ergo.
            cache: CachePlacement::SYSTEM,
            temperature: true,
            reasoning_replay: true,
            min_max_tokens: None,
            max_output_tokens: None,
        },
    ),
    (
        RouteProvider::OpenRouter,
        "z-ai/glm-5.3",
        PairCapabilities {
            cache: CachePlacement::NONE,
            temperature: true,
            reasoning_replay: true,
            min_max_tokens: None,
            max_output_tokens: None,
        },
    ),
];

/// Capabilities of the pair `slug` addresses.
///
/// What: the first [`PAIRS`] row for the slug's provider whose prefix the
/// native id starts with; otherwise the backend's defaults — every marker
/// ([`CachePlacement::DEFAULT_ON`]) when
/// `crate::provider::Provider::supports_prompt_caching` says so, else none; temperature
/// and reasoning replay accepted, no minimum `max_tokens`.
/// Test: `provider::pair_tests::pair_capabilities_cover_every_required_pair`,
/// `provider::pair_tests::unlisted_pairs_keep_backend_defaults`.
pub fn pair_capabilities(slug: &str) -> PairCapabilities {
    let (provider, native) = pair_of(slug);
    PAIRS
        .iter()
        .find(|(p, prefix, _)| *p == provider && native.starts_with(prefix))
        .map_or_else(
            || PairCapabilities {
                cache: if super::provider_for(slug).supports_prompt_caching() {
                    CachePlacement::DEFAULT_ON
                } else {
                    CachePlacement::NONE
                },
                temperature: true,
                reasoning_replay: true,
                min_max_tokens: None,
                max_output_tokens: None,
            },
            |(_, _, caps)| *caps,
        )
}

/// `request` shaped for what its pair accepts.
///
/// Why: every transport call goes through `DispatchingLlmClient`, so shaping
/// once there keeps the agent loop, `run_task` and the executor correct
/// without each knowing the table.
/// What: per [`pair_capabilities`] of `request.model`: clears the cache
/// markers its `cache` placement does not allow (see [`marker_allowed`]), clears `temperature` when rejected, clears replayed
/// reasoning when replay is off, and raises `max_tokens` (or sets it when
/// absent) to the pair's minimum. Borrowed and unchanged when nothing
/// applies.
/// (#12518) A forced cache placement
/// (`super::request_overrides::CACHE_PLACEMENT_ENV`) keeps the cache markers.
/// Test: `provider::pair_tests::shape_request_applies_ergo_caps`,
/// `provider::pair_tests::shape_request_leaves_unlisted_pairs_borrowed`,
/// `provider::request_overrides_tests::forced_placement_survives_pair_shaping`.
pub fn shape_request(request: &ChatRequest) -> Cow<'_, ChatRequest> {
    shape_request_with(request, super::RequestOverrides::current())
}

/// [`shape_request`] under explicit `overrides`.
pub fn shape_request_with<'a>(
    request: &'a ChatRequest,
    overrides: &super::RequestOverrides,
) -> Cow<'a, ChatRequest> {
    let caps = pair_capabilities(&request.model);
    let tools_allowed = caps.cache.tools;
    let disallowed = request
        .messages
        .iter()
        .any(|m| m.cache_control.is_some() && !marker_allowed(caps.cache, &m.role))
        || (!tools_allowed
            && request
                .tools
                .iter()
                .flatten()
                .any(|t| t.function.cache_control.is_some()));
    // #12518: a forced placement is the probe; its markers are sent as placed.
    let strip_cache = disallowed && !overrides.cache_forced();
    let strip_temperature = !caps.temperature && request.temperature.is_some();
    let strip_reasoning =
        !caps.reasoning_replay && request.messages.iter().any(|m| !m.reasoning.is_empty());
    let raise_to = caps
        .min_max_tokens
        .filter(|min| request.max_tokens.is_none_or(|n| n < *min));
    if !(strip_cache || strip_temperature || strip_reasoning || raise_to.is_some()) {
        return Cow::Borrowed(request);
    }
    let mut shaped = request.clone();
    for message in &mut shaped.messages {
        // #12699: Ergo keeps its system marker; every other one is cleared.
        if strip_cache && !marker_allowed(caps.cache, &message.role) {
            message.cache_control = None;
        }
        if strip_reasoning {
            message.reasoning.clear();
        }
    }
    if strip_cache && !tools_allowed {
        for tool in shaped.tools.iter_mut().flatten() {
            tool.function.cache_control = None;
        }
    }
    if strip_temperature {
        shaped.temperature = None;
    }
    if raise_to.is_some() {
        shaped.max_tokens = raise_to;
    }
    Cow::Owned(shaped)
}

/// Whether `placement` lets a message of `role` keep its cache marker.
///
/// What: a `system` message when the placement marks the system prompt; any
/// other message when it marks history (`messages`) or the last user turn.
/// Test: `provider::pair_tests::shape_request_applies_ergo_caps`.
fn marker_allowed(placement: CachePlacement, role: &str) -> bool {
    if role == "system" {
        placement.system
    } else {
        placement.messages || placement.user
    }
}
