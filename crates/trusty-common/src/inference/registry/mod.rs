//! Provider capability registry (issue #2402, epic #2400 Wave 1).
//!
//! Why: per-model/per-provider behaviour — native tool-calling vs. prompt
//! emulation, streaming, prompt caching, structured output, vision, the real
//! context window, and pricing — must be described in ONE queryable place so
//! adapters, the configurator, and consumers all agree instead of scattering
//! `slug.starts_with(...)` checks. This is the seam that drives later per-model
//! decisions (compaction thresholds, cost estimates, tool-format fallback).
//! What: [`ProviderId`] (the five epic-#2400 providers, plus its
//! [`ProviderId::wire_model_id`] routing-prefix normaliser — #4493),
//! [`ToolDialect`],
//! [`ProviderCapabilities`], the static seed table with
//! [`capabilities`]/[`capabilities_for`]/[`all`] queries, and — from the
//! `context` and `pricing` submodules — [`context_window`] (incl. the #2330
//! haiku fix) and [`pricing`]/[`pricing_for_prompt`]/[`Pricing`].
//! Test: inline `tests` + `context`/`pricing` submodule tests; registry queries
//! in `crates/trusty-common/tests/inference_foundation.rs`.

mod claude_pricing;
mod context;
mod pricing;

pub use claude_pricing::cache_write_1h_rate;
pub use context::{DEFAULT_CONTEXT_WINDOW, context_window};
pub use pricing::{Pricing, pricing, pricing_for_prompt};

use std::fmt;

/// One of the inference providers epic #2400 targets (the original five plus the
/// extension providers added in later waves — Together via #2488, AtlasCloud
/// via #2536, and Local via #3247).
///
/// Why: a closed enum (rather than a bare string) lets the configurator and the
/// registry share one exhaustively-matched identity, so adding a provider is a
/// compile error until every match arm is handled.
/// What: the target providers. `Bedrock` authenticates via the AWS
/// credential chain (no API key), which is why [`Self::credential_name`] returns
/// `None` for it. `Local` is the same "no key" shape — a local/OpenAI-compatible
/// endpoint (Ollama by default) that runs unauthenticated on `localhost`.
/// Test: `provider_id_round_trips`, `from_slug_prefix_matches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderId {
    /// OpenRouter aggregator (the default when no explicit prefix resolves).
    OpenRouter,
    /// Fireworks AI.
    Fireworks,
    /// AWS Bedrock (Converse API; AWS credential chain, no API key).
    Bedrock,
    /// Anthropic first-party API.
    Anthropic,
    /// OpenAI first-party API.
    OpenAI,
    /// Together.ai (OpenAI-compatible inference; extension provider, #2488).
    Together,
    /// AtlasCloud (OpenAI-compatible inference; extension provider, #2536).
    AtlasCloud,
    /// Local / OpenAI-compatible endpoint — Ollama by default, or any other
    /// unauthenticated `/v1/chat/completions` server on `localhost` (#3247).
    Local,
}

impl ProviderId {
    /// Stable lowercase identifier used in logs, the credential resolver, and
    /// the `config` CLI grammar.
    ///
    /// Why: one canonical spelling per provider that never changes across
    /// releases.
    /// What: `"openrouter"`, `"fireworks"`, `"bedrock"`, `"anthropic"`,
    /// `"openai"`, `"together"`, `"atlascloud"`.
    /// Test: `provider_id_round_trips`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Fireworks => "fireworks",
            Self::Bedrock => "bedrock",
            Self::Anthropic => "anthropic",
            Self::OpenAI => "openai",
            Self::Together => "together",
            Self::AtlasCloud => "atlascloud",
            Self::Local => "local",
        }
    }

    /// The provider name to hand the credential resolver, or `None` when the
    /// provider does not use an API key.
    ///
    /// Why: [`crate::credentials::resolve_key_with`] keys off a
    /// provider name; Bedrock has no key (AWS chain) and Local has no key
    /// (unauthenticated `localhost` endpoint), so their resolution is skipped
    /// entirely by the configurator — both resolve immediately in stage 1 of
    /// [`crate::inference::configurator::provider_for`] with no credential.
    /// What: same string as [`Self::as_str`] for the keyed providers; `None`
    /// for [`Self::Bedrock`] and [`Self::Local`].
    /// Test: `credential_name_none_for_bedrock_and_local`.
    pub fn credential_name(self) -> Option<&'static str> {
        match self {
            Self::Bedrock | Self::Local => None,
            other => Some(other.as_str()),
        }
    }

    /// Resolve a provider from an explicit `<prefix>/…` model slug.
    ///
    /// Why: stage 1 of the configurator's two-stage resolver keys off the slug
    /// prefix (`bedrock/`, `fireworks/`, `anthropic/`, `openai/`, `together/`,
    /// `atlascloud/`, `local/`, `ollama/`, `openrouter/`); this is the single
    /// mapping it uses.
    /// What: matches the segment before the first `/` case-insensitively;
    /// returns `None` for a bare slug or an unrecognised prefix (the caller then
    /// falls back to the OpenRouter default). `ollama/` is accepted as an alias
    /// for [`Self::Local`] — it matches the prefix `trusty-agents`' legacy
    /// `OllamaAdapter` already routes on (see `crate::inference::providers::local`),
    /// so a slug written either way resolves to the same provider here.
    /// Test: `from_slug_prefix_matches`, `from_slug_prefix_unknown_is_none`,
    /// `local_seeded_with_openai_compat_posture`.
    pub fn from_slug_prefix(slug: &str) -> Option<Self> {
        let prefix = slug.split('/').next()?;
        match prefix.to_ascii_lowercase().as_str() {
            "openrouter" => Some(Self::OpenRouter),
            "fireworks" => Some(Self::Fireworks),
            "bedrock" => Some(Self::Bedrock),
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::OpenAI),
            "together" => Some(Self::Together),
            "atlascloud" => Some(Self::AtlasCloud),
            "local" | "ollama" => Some(Self::Local),
            _ => None,
        }
    }

    /// The model id to put on THIS provider's wire, given a dispatch slug.
    ///
    /// Why: [`Self::from_slug_prefix`] CONSUMES a `<prefix>/…` marker to pick a
    /// provider, but the slug itself is carried on unchanged into the request
    /// body — so a direct provider was being asked for a model id that includes
    /// the routing marker (issue #4493: `openai/gpt-4o-mini` reached
    /// `api.openai.com`, which knows only `gpt-4o-mini`, and answered 400). Two
    /// adapters had already hand-rolled the same one-provider strip
    /// (`bedrock::bedrock_model_id`, `providers::anthropic::request::strip_prefix`);
    /// this is that rule, generalised once, so every direct provider — present
    /// and future — gets it instead of rediscovering the bug.
    /// What: returns `slug` with ONE leading routing marker removed, and only
    /// when that marker names `self` — so a slash that is part of the model id
    /// survives (`accounts/fireworks/models/…` on Fireworks,
    /// `meta-llama/…` on Together), and a nested vendor segment survives too
    /// (`atlascloud/openai/gpt-5.6-sol` → `openai/gpt-5.6-sol`, which is
    /// AtlasCloud's real catalog id). [`Self::OpenRouter`] is exempt and always
    /// returns `slug` verbatim: it is an AGGREGATOR whose wire id IS the full
    /// `vendor/model` slug, and it additionally publishes first-party models
    /// under a genuine `openrouter/` vendor (`openrouter/auto`) that a strip
    /// would corrupt.
    /// Test: `wire_model_id_strips_own_routing_prefix`,
    /// `wire_model_id_never_strips_for_openrouter`,
    /// `wire_model_id_leaves_foreign_and_bare_slugs_alone`.
    pub fn wire_model_id(self, slug: &str) -> &str {
        // #4493: OpenRouter routes BY the full slug — never normalise it.
        if matches!(self, Self::OpenRouter) {
            return slug;
        }
        match slug.split_once('/') {
            // Strip only a marker that names THIS provider, and only once.
            Some((head, rest)) if Self::from_slug_prefix(head) == Some(self) => rest,
            _ => slug,
        }
    }
}

impl fmt::Display for ProviderId {
    /// Render the canonical identifier (see [`Self::as_str`]).
    ///
    /// Why: error messages ([`crate::inference::InferenceError`]) embed the
    /// provider; a `Display` impl keeps those `#[error(...)]` templates terse.
    /// What: writes [`Self::as_str`].
    /// Test: `provider_id_round_trips`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a provider expects tool definitions and tool-choice on the wire.
///
/// Why: adapters translate the neutral tool surface into the provider's dialect;
/// naming the dialect in the registry (rather than per-adapter booleans) lets a
/// consumer reason about tool compatibility before an adapter is even built.
/// What: `OpenAiFunctions` (OpenRouter/Fireworks/OpenAI), `AnthropicMessages`
/// (Bedrock/Anthropic-direct), and `PromptEmulated` (models without native tool
/// support — the loop injects tool guidance into the prompt).
/// Test: exercised via the seed-table assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDialect {
    /// OpenAI-style `tools` array + `tool_choice` string/object.
    OpenAiFunctions,
    /// Anthropic Messages-style `tools` + `tool_choice`.
    AnthropicMessages,
    /// No native tool support; tools are emulated via prompt injection.
    PromptEmulated,
}

/// The capability descriptor for one provider.
///
/// Why: a single struct consumers can query for every per-provider behaviour,
/// so a new capability is one field here rather than a new lookup scattered
/// across crates.
/// What: identity, native-tool + dialect, streaming, prompt caching, structured
/// output, vision, the OpenRouter detailed-usage opt-in, the provider's default
/// (max) context window, its default model slug, and its credential env var
/// name (`None` for Bedrock). Per-MODEL context windows come from
/// [`context_window`]; per-model pricing from [`pricing`].
/// Test: `all_five_providers_seeded`, and the `context`/`pricing` submodules.
#[derive(Debug, Clone, Copy)]
pub struct ProviderCapabilities {
    /// The provider this describes.
    pub id: ProviderId,
    /// Whether the provider supports native function-calling.
    pub native_tool_calling: bool,
    /// The wire dialect for tool definitions + tool-choice.
    pub tool_dialect: ToolDialect,
    /// Whether streaming responses are supported.
    pub streaming: bool,
    /// Whether Anthropic-style prompt caching is honoured.
    pub prompt_caching: bool,
    /// Whether the adapter renders [`ChatRequest::response_schema`] into this
    /// provider's own schema-constrained request (#5588).
    ///
    /// Why: before #5588 this flag was advisory — no request could carry a schema,
    /// so nothing could contradict it. It now has one testable meaning, and it is
    /// the SINGLE source: an adapter reads it through
    /// [`InferenceAdapter::supports_structured_output`] and never answers from a
    /// local constant, so the flag cannot drift from what `chat` sends.
    /// What: `true` for the OpenAI-dialect family (which take
    /// `response_format: {type: json_schema, …}`) and for Anthropic-direct (which
    /// takes `output_config.format`). `false` for Bedrock — the Converse API has
    /// no equivalent parameter — and for Local, whose served models rarely honour
    /// one. A `false` provider REJECTS a schema-carrying request with
    /// [`InferenceError::UnsupportedCapability`] rather than dropping the schema.
    ///
    /// [`ChatRequest::response_schema`]: crate::inference::types::ChatRequest::response_schema
    /// [`InferenceAdapter::supports_structured_output`]: crate::inference::adapter::InferenceAdapter::supports_structured_output
    /// [`InferenceError::UnsupportedCapability`]: crate::inference::error::InferenceError::UnsupportedCapability
    pub structured_output: bool,
    /// Whether image/vision inputs are supported.
    pub vision: bool,
    /// Whether the provider should be asked for detailed usage accounting
    /// (OpenRouter's `usage: {"include": true}` directive).
    pub detailed_usage_accounting: bool,
    /// The provider's default/maximum context window in tokens — the fallback
    /// for a model [`context_window`] does not recognise by substring.
    pub max_context_window: usize,
    /// The provider's default model slug when the caller does not specify one.
    pub default_model: &'static str,
    /// The API-key env var name, or `None` when the provider uses a non-key
    /// credential chain (Bedrock → AWS).
    pub credential_env: Option<&'static str>,
}

/// Seed capability table for the target providers.
///
/// Why: a single static source of truth. Values are a documented BEST-EFFORT
/// seed sufficient for the foundation; the concrete adapters in #2403 refine
/// any that drift from the provider's live capabilities. Sources: tcode's
/// `provider::openrouter`/`bedrock` (native-tool + caching posture) and
/// trusty-review's model notes (structured output).
/// What: one entry per [`ProviderId`], indexed by [`capabilities`].
/// Test: `all_providers_seeded`.
const SEED: [ProviderCapabilities; 8] = [
    ProviderCapabilities {
        id: ProviderId::OpenRouter,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: true,
        structured_output: true,
        vision: true,
        detailed_usage_accounting: true,
        max_context_window: 200_000,
        default_model: "openai/gpt-4o-mini",
        credential_env: Some("OPENROUTER_API_KEY"),
    },
    ProviderCapabilities {
        id: ProviderId::Fireworks,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: false,
        structured_output: true,
        vision: false,
        detailed_usage_accounting: false,
        max_context_window: 128_000,
        default_model: "accounts/fireworks/models/llama-v3p1-70b-instruct",
        credential_env: Some("FIREWORKS_API_KEY"),
    },
    // #5588: `structured_output` flipped true → false. The Converse API this
    // adapter drives (`inference::bedrock`) has no schema-constrained-output
    // parameter — no `response_format`, no `output_config` — so it cannot honour
    // `ChatRequest.response_schema`, and the flag now means exactly that. Forcing
    // a single tool via `toolConfig` would return the answer as a tool call
    // instead of message content, which is a different response shape than the
    // caller asked for; that is a separate change, not this one.
    ProviderCapabilities {
        id: ProviderId::Bedrock,
        native_tool_calling: true,
        tool_dialect: ToolDialect::AnthropicMessages,
        streaming: true,
        prompt_caching: false,
        structured_output: false,
        vision: true,
        detailed_usage_accounting: false,
        max_context_window: 200_000,
        default_model: "bedrock/us.anthropic.claude-sonnet-4-5",
        credential_env: None,
    },
    ProviderCapabilities {
        id: ProviderId::Anthropic,
        native_tool_calling: true,
        tool_dialect: ToolDialect::AnthropicMessages,
        streaming: true,
        prompt_caching: true,
        structured_output: true,
        vision: true,
        detailed_usage_accounting: false,
        max_context_window: 200_000,
        default_model: "claude-sonnet-4-5",
        credential_env: Some("ANTHROPIC_API_KEY"),
    },
    ProviderCapabilities {
        id: ProviderId::OpenAI,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: true,
        structured_output: true,
        vision: true,
        detailed_usage_accounting: false,
        max_context_window: 128_000,
        default_model: "gpt-4o-mini",
        credential_env: Some("OPENAI_API_KEY"),
    },
    // Together.ai (#2488) — OpenAI-compatible `/chat/completions`, Bearer auth,
    // native OpenAI-style tool calling. Caching is AUTOMATIC/implicit on
    // Together's side (no explicit `cache_control` breakpoint markers), so this
    // is modeled exactly like OpenAI-direct: `prompt_caching = true` (caching
    // happens, the caller simply cannot place breakpoints) and
    // `detailed_usage_accounting = false` (the OpenRouter usage directive is
    // OpenRouter-specific). #2483 is tightening what `prompt_caching` means; when
    // it lands, revisit this flag alongside OpenAI-direct's. Default model is a
    // current, tool-calling, 128K-context Llama slug from Together's catalog.
    ProviderCapabilities {
        id: ProviderId::Together,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: true,
        structured_output: true,
        vision: false,
        detailed_usage_accounting: false,
        max_context_window: 128_000,
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        credential_env: Some("TOGETHER_API_KEY"),
    },
    // AtlasCloud (#2536) — OpenAI-compatible `/chat/completions`, Bearer auth,
    // native OpenAI-style tool calling. Modeled exactly like Together/OpenAI-direct:
    // `prompt_caching = true` (caching happens provider-side; the caller cannot
    // place `cache_control` breakpoints) and `detailed_usage_accounting = false`
    // (the `usage:{include:true}` directive is OpenRouter-specific — a live probe
    // is confirming AtlasCloud's `usage` shape; flip this only if it reports
    // cost/cache fields).
    //
    // #3765: `default_model` was `openai/gpt-5.6-sol`, taken from AtlasCloud's
    // published catalog. A live probe found that AtlasCloud gates its catalog
    // by ACCOUNT PLAN, not only by key validity: a Coding-Plan key answers
    // `403 {"msg":"invalid token for coding plan, this model not support
    // coding plan"}` for `openai/gpt-5.6-sol` and for most of the catalog,
    // even though `GET /v1/models` lists them all. So the published default
    // was not callable and made "just pick AtlasCloud" fail on a valid key.
    // `deepseek-ai/deepseek-v4-flash` was verified live on such a key: a real
    // completion plus a real OpenAI-style `tool_calls` response, 1,048,576-token
    // context, and the cheapest prompt/completion rates of the callable set —
    // the same cheap-but-capable posture as OpenRouter's `gpt-4o-mini` default
    // above. Read this as Coding-Plan-oriented: it is informed by one account's
    // plan because that is the only evidence available, and a different plan
    // may well be able to call a stronger model. `max_context_window` stays
    // 1_050_000 — it is the PROVIDER-level fallback for a model `context_window`
    // does not recognise, not this model's own window.
    ProviderCapabilities {
        id: ProviderId::AtlasCloud,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: true,
        structured_output: true,
        vision: false,
        detailed_usage_accounting: false,
        max_context_window: 1_050_000,
        default_model: "deepseek-ai/deepseek-v4-flash",
        credential_env: Some("ATLASCLOUD_API_KEY"),
    },
    // Local / OpenAI-compatible (#3247) — a thin config over the shared
    // OpenAI-compatible core pointed at `http://localhost:11434/v1` (Ollama's
    // native OpenAI-compat shim) by default, overridable via `OLLAMA_HOST`
    // (same env var `trusty-agents`' legacy `OllamaAdapter` already reads —
    // see `crate::inference::providers::local`). No external credentials are
    // needed (Bedrock precedent: `credential_env = None`); most local servers
    // ignore the `Authorization` header entirely. Modeled conservatively —
    // `native_tool_calling = true` / `OpenAiFunctions` because the endpoint
    // IS OpenAI-compatible and accepts a `tools` array, but `structured_output`
    // and `vision` stay `false` since most locally-served models don't
    // reliably support either. `default_model` is a common current Ollama
    // pull; callers running a different model override the slug per request.
    ProviderCapabilities {
        id: ProviderId::Local,
        native_tool_calling: true,
        tool_dialect: ToolDialect::OpenAiFunctions,
        streaming: true,
        prompt_caching: false,
        structured_output: false,
        vision: false,
        detailed_usage_accounting: false,
        max_context_window: 128_000,
        default_model: "llama3.1",
        credential_env: None,
    },
];

/// Look up the capability descriptor for a provider.
///
/// Why: the primary registry query — adapters and the configurator resolve a
/// [`ProviderId`] to its capabilities here.
/// What: returns the static [`ProviderCapabilities`] for `id`; total (never
/// panics) because [`SEED`] has one entry per variant.
/// Test: `all_five_providers_seeded`.
pub fn capabilities(id: ProviderId) -> &'static ProviderCapabilities {
    // SEED is exhaustive over ProviderId, so the find always succeeds; the
    // `unwrap_or(&SEED[0])` is an unreachable, panic-free floor kept only to
    // avoid `expect` on a runtime-reachable path per the crate conventions.
    SEED.iter().find(|c| c.id == id).unwrap_or(&SEED[0])
}

/// Look up a provider's capabilities by its string name.
///
/// Why: the `config` CLI grammar and log lines carry a provider NAME, not a
/// typed id; this is the by-name query the acceptance criteria call for.
/// What: matches `name` case-insensitively against [`ProviderId::as_str`];
/// `None` for an unknown name.
/// Test: `capabilities_for_by_name`, `capabilities_for_unknown_is_none`.
pub fn capabilities_for(name: &str) -> Option<&'static ProviderCapabilities> {
    let lower = name.to_ascii_lowercase();
    SEED.iter().find(|c| c.id.as_str() == lower)
}

/// All seeded provider capabilities.
///
/// Why: the `config <feature> list` verb and diagnostics enumerate every known
/// provider.
/// What: the full static seed slice.
/// Test: `all_five_providers_seeded`.
pub fn all() -> &'static [ProviderCapabilities] {
    &SEED
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the canonical identifier and slug-prefix mapping must round-trip.
    /// Test: itself.
    #[test]
    fn provider_id_round_trips() {
        for id in [
            ProviderId::OpenRouter,
            ProviderId::Fireworks,
            ProviderId::Bedrock,
            ProviderId::Anthropic,
            ProviderId::OpenAI,
            ProviderId::Together,
            ProviderId::AtlasCloud,
            ProviderId::Local,
        ] {
            assert_eq!(id.to_string(), id.as_str());
            assert_eq!(ProviderId::from_slug_prefix(&format!("{id}/x")), Some(id));
        }
    }

    /// Why: stage 1 of the resolver depends on prefix matching being exact.
    /// Test: itself.
    #[test]
    fn from_slug_prefix_matches() {
        assert_eq!(
            ProviderId::from_slug_prefix("anthropic/claude-sonnet-4-5"),
            Some(ProviderId::Anthropic)
        );
        assert_eq!(
            ProviderId::from_slug_prefix("BEDROCK/us.anthropic.claude"),
            Some(ProviderId::Bedrock)
        );
    }

    /// Why: a bare or unknown-prefix slug must not resolve a family (it falls
    /// back to the OpenRouter default in the configurator).
    /// Test: itself.
    #[test]
    fn from_slug_prefix_unknown_is_none() {
        assert_eq!(ProviderId::from_slug_prefix("claude-sonnet-4-5"), None);
        assert_eq!(ProviderId::from_slug_prefix("cohere/command"), None);
    }

    /// Why: #4493 — a routing prefix consumed by `provider_for` must not survive
    /// into a DIRECT provider's wire payload; `openai/gpt-4o-mini` is not a model
    /// id `api.openai.com` knows. Every keyed direct provider (not just OpenAI)
    /// and both `Local` spellings must normalise.
    /// Test: itself.
    #[test]
    fn wire_model_id_strips_own_routing_prefix() {
        assert_eq!(
            ProviderId::OpenAI.wire_model_id("openai/gpt-4o-mini"),
            "gpt-4o-mini"
        );
        assert_eq!(
            ProviderId::Anthropic.wire_model_id("anthropic/claude-sonnet-4-5"),
            "claude-sonnet-4-5"
        );
        assert_eq!(
            ProviderId::Bedrock.wire_model_id("bedrock/us.anthropic.claude-sonnet-4-5"),
            "us.anthropic.claude-sonnet-4-5"
        );
        assert_eq!(
            ProviderId::Together.wire_model_id("together/meta-llama/Llama-3.3-70B-Instruct-Turbo"),
            "meta-llama/Llama-3.3-70B-Instruct-Turbo"
        );
        assert_eq!(
            ProviderId::Fireworks
                .wire_model_id("fireworks/accounts/fireworks/models/llama-v3p1-70b-instruct"),
            "accounts/fireworks/models/llama-v3p1-70b-instruct"
        );
        assert_eq!(
            ProviderId::Local.wire_model_id("local/llama3.1"),
            "llama3.1"
        );
        assert_eq!(
            ProviderId::Local.wire_model_id("ollama/qwen3:30b"),
            "qwen3:30b"
        );
        // Case-insensitive, matching `from_slug_prefix`.
        assert_eq!(
            ProviderId::OpenAI.wire_model_id("OpenAI/gpt-4o-mini"),
            "gpt-4o-mini"
        );
        // Exactly ONE marker comes off — a nested vendor segment is part of the
        // provider's own catalog id (AtlasCloud's `openai/gpt-5.6-sol`).
        assert_eq!(
            ProviderId::AtlasCloud.wire_model_id("atlascloud/openai/gpt-5.6-sol"),
            "openai/gpt-5.6-sol"
        );
    }

    /// Why: #4493 regression guard — OpenRouter is an AGGREGATOR: the full
    /// `vendor/model` slug IS its wire id, and it publishes first-party models
    /// under a genuine `openrouter/` vendor. Stripping for it would break the
    /// workspace's primary provider, so it must be exempt in BOTH directions.
    /// Test: itself.
    #[test]
    fn wire_model_id_never_strips_for_openrouter() {
        for slug in [
            "openai/gpt-4o-mini",
            "anthropic/claude-sonnet-4-5",
            "openrouter/auto",
            "openrouter/horizon-beta",
            "meta-llama/llama-3.3-70b-instruct",
        ] {
            assert_eq!(
                ProviderId::OpenRouter.wire_model_id(slug),
                slug,
                "OpenRouter must transmit {slug} verbatim"
            );
        }
    }

    /// Why: the strip must be surgical — a slash that belongs to the MODEL ID
    /// (Fireworks' `accounts/…`, Together's `meta-llama/…`), a foreign vendor
    /// prefix, and a bare slug must all pass through untouched.
    /// Test: itself.
    #[test]
    fn wire_model_id_leaves_foreign_and_bare_slugs_alone() {
        assert_eq!(
            ProviderId::OpenAI.wire_model_id("gpt-4o-mini"),
            "gpt-4o-mini"
        );
        assert_eq!(
            ProviderId::Fireworks
                .wire_model_id("accounts/fireworks/models/llama-v3p1-70b-instruct"),
            "accounts/fireworks/models/llama-v3p1-70b-instruct"
        );
        assert_eq!(
            ProviderId::Together.wire_model_id("meta-llama/Llama-3.3-70B-Instruct-Turbo"),
            "meta-llama/Llama-3.3-70B-Instruct-Turbo"
        );
        assert_eq!(
            ProviderId::AtlasCloud.wire_model_id("openai/gpt-5.6-sol"),
            "openai/gpt-5.6-sol"
        );
        // A marker naming a DIFFERENT provider is not ours to remove.
        assert_eq!(
            ProviderId::OpenAI.wire_model_id("anthropic/claude-sonnet-4-5"),
            "anthropic/claude-sonnet-4-5"
        );
    }

    /// Why: Bedrock (AWS chain) and Local (unauthenticated localhost) are the
    /// only two providers with a non-key credential posture.
    /// Test: itself.
    #[test]
    fn credential_name_none_for_bedrock_and_local() {
        assert_eq!(ProviderId::Bedrock.credential_name(), None);
        assert_eq!(ProviderId::Local.credential_name(), None);
        assert_eq!(ProviderId::OpenRouter.credential_name(), Some("openrouter"));
        assert_eq!(ProviderId::Anthropic.credential_name(), Some("anthropic"));
    }

    /// Why: every provider must be seeded and queryable by id and by name.
    /// Test: itself.
    #[test]
    fn all_providers_seeded() {
        assert_eq!(all().len(), 8);
        for id in [
            ProviderId::OpenRouter,
            ProviderId::Fireworks,
            ProviderId::Bedrock,
            ProviderId::Anthropic,
            ProviderId::OpenAI,
            ProviderId::Together,
            ProviderId::AtlasCloud,
            ProviderId::Local,
        ] {
            let caps = capabilities(id);
            assert_eq!(caps.id, id);
            assert!(caps.max_context_window >= 128_000);
        }
    }

    /// Why: Local (#3247) must resolve by id, by name, and by both accepted
    /// slug-prefix spellings (`local/`, `ollama/`), carry a no-key credential
    /// posture (Bedrock precedent), and expose an OpenAI-compat capability
    /// shape suitable for the shared `OpenAiCompatAdapter` core.
    /// Test: itself.
    #[test]
    fn local_seeded_with_openai_compat_posture() {
        assert_eq!(
            ProviderId::from_slug_prefix("local/llama3.1"),
            Some(ProviderId::Local)
        );
        assert_eq!(
            ProviderId::from_slug_prefix("ollama/qwen3:30b"),
            Some(ProviderId::Local)
        );
        assert_eq!(
            ProviderId::from_slug_prefix("OLLAMA/llama3.1"),
            Some(ProviderId::Local)
        );
        let caps = capabilities(ProviderId::Local);
        assert_eq!(caps.id, ProviderId::Local);
        assert!(caps.native_tool_calling);
        assert_eq!(caps.tool_dialect, ToolDialect::OpenAiFunctions);
        assert_eq!(caps.credential_env, None);
        assert_eq!(
            capabilities_for("Local").map(|c| c.id),
            Some(ProviderId::Local)
        );
        assert_eq!(ProviderId::Local.credential_name(), None);
    }

    /// Why: Together (#2488) must resolve by id, by name, and by slug prefix, and
    /// carry its OpenAI-compat capability posture (native tools, OpenAI dialect,
    /// `TOGETHER_API_KEY` credential env).
    /// Test: itself.
    #[test]
    fn together_seeded_with_openai_compat_posture() {
        assert_eq!(
            ProviderId::from_slug_prefix("together/meta-llama/Llama-3.3-70B-Instruct-Turbo"),
            Some(ProviderId::Together)
        );
        let caps = capabilities(ProviderId::Together);
        assert_eq!(caps.id, ProviderId::Together);
        assert!(caps.native_tool_calling);
        assert_eq!(caps.tool_dialect, ToolDialect::OpenAiFunctions);
        assert_eq!(caps.credential_env, Some("TOGETHER_API_KEY"));
        assert_eq!(
            capabilities_for("Together").map(|c| c.id),
            Some(ProviderId::Together)
        );
        assert_eq!(ProviderId::Together.credential_name(), Some("together"));
    }

    /// Why: AtlasCloud (#2536) must resolve by id, by name, and by slug prefix,
    /// carry its OpenAI-compat capability posture (native tools, OpenAI dialect,
    /// `ATLASCLOUD_API_KEY` credential env), and expose its catalog defaults
    /// (`deepseek-ai/deepseek-v4-flash` since #3765 — see the seed entry for why
    /// the published `openai/gpt-5.6-sol` was not callable — and the 1.05M-token
    /// provider-level window). The nested `vendor/model`-shaped default must NOT
    /// trip the prefix resolver — the routing prefix is `atlascloud/`, not the
    /// model id, and `openai/gpt-5.6-sol` is retained in the slug assertions
    /// below precisely because its `openai/` head is the adversarial case.
    /// Test: itself.
    #[test]
    fn atlascloud_seeded_with_openai_compat_posture() {
        assert_eq!(
            ProviderId::from_slug_prefix("atlascloud/openai/gpt-5.6-sol"),
            Some(ProviderId::AtlasCloud)
        );
        assert_eq!(
            ProviderId::from_slug_prefix("atlascloud/deepseek-v3"),
            Some(ProviderId::AtlasCloud)
        );
        let caps = capabilities(ProviderId::AtlasCloud);
        assert_eq!(caps.id, ProviderId::AtlasCloud);
        assert!(caps.native_tool_calling);
        assert_eq!(caps.tool_dialect, ToolDialect::OpenAiFunctions);
        assert!(!caps.detailed_usage_accounting);
        assert_eq!(caps.credential_env, Some("ATLASCLOUD_API_KEY"));
        assert_eq!(caps.default_model, "deepseek-ai/deepseek-v4-flash");
        // #3765: the default is itself `vendor/model`, so it must survive the
        // one-marker strip intact — the same property `openai/gpt-5.6-sol`
        // guarded before it.
        assert_eq!(
            ProviderId::AtlasCloud.wire_model_id("atlascloud/deepseek-ai/deepseek-v4-flash"),
            "deepseek-ai/deepseek-v4-flash"
        );
        assert_eq!(caps.max_context_window, 1_050_000);
        assert_eq!(
            capabilities_for("AtlasCloud").map(|c| c.id),
            Some(ProviderId::AtlasCloud)
        );
        assert_eq!(ProviderId::AtlasCloud.credential_name(), Some("atlascloud"));
    }

    /// Why: the by-name query must be case-insensitive and total for knowns.
    /// Test: itself.
    #[test]
    fn capabilities_for_by_name() {
        assert_eq!(
            capabilities_for("OpenRouter").map(|c| c.id),
            Some(ProviderId::OpenRouter)
        );
        assert_eq!(
            capabilities_for("bedrock").map(|c| c.id),
            Some(ProviderId::Bedrock)
        );
    }

    /// Why: an unknown provider name must be `None`, not a panic or a guess.
    /// Test: itself.
    #[test]
    fn capabilities_for_unknown_is_none() {
        assert!(capabilities_for("cohere").is_none());
    }
}
