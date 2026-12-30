//! Per-role model configuration and resolution.
//!
//! Why: the spec (REV-311 / REV-313) requires three independently-selectable
//! LLM roles (reviewer, verifier, summarizer) with a four-level precedence
//! chain.  Keeping this logic in its own file keeps `config/mod.rs` under the
//! 500-line cap and makes the resolution rules easy to find and test.
//! What: `RoleModels`, `RoleConfig`, `RoleCliOverrides`, `RoleEnv`,
//! `FileModels`, `RoleConfigOverride`, and the private `resolve_role` helper.
//! Test: unit tests live in `config/mod.rs` (they access `role_models` from
//! the same module tree); resolution unit tests are `role_models_precedence_*`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tracing::warn;
use trusty_common::inference::ModelTier;

use super::Provider;
pub use super::reasoning::ReviewerReasoning;

// ─── Per-role config ──────────────────────────────────────────────────────────

/// Per-role LLM configuration resolved for one role.
///
/// Why: the spec (REV-311) requires each role (reviewer / verifier /
/// summarizer) to be independently model-selectable, even across providers.
/// This struct captures the fully-resolved config for one role.
/// What: holds provider backend, model id, temperature, and max_tokens.
/// Test: resolution logic is tested in `config::tests`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleConfig {
    /// Provider backend for this role.
    pub provider: Provider,
    /// Model identifier (OpenRouter slug or Bedrock inference-profile id).
    pub model: String,
    /// Sampling temperature (spec REV-310 defaults: 0.3 reviewer, 1.0
    /// verifier, 0.0 summarizer).
    pub temperature: f32,
    /// Maximum tokens to generate.
    pub max_tokens: u32,
}

/// TOML-deserialisable config for a single role (all fields optional so
/// partial overrides work).
///
/// Why: the TOML `[models.reviewer]` table may specify any subset of fields
/// and the rest fall back to the role's built-in defaults.
/// What: an optional-field mirror of `RoleConfig` used only during
/// config-file parsing.
/// Test: covered by integration with `ReviewConfig::from_env_and_file`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoleConfigOverride {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// `[models.reviewer.max_tokens_by_model]`: output cap per exact model id
    /// (#13849). Read for the reviewer role only; empty when absent.
    #[serde(default)]
    pub max_tokens_by_model: BTreeMap<String, u32>,
    /// `[models.reviewer.reasoning_by_model]` (#13849), kept raw so a bad
    /// value fails the review, not the whole file; see [`ReviewerReasoning`].
    #[serde(default)]
    pub reasoning_by_model: Option<toml::Value>,
}

/// The reviewer's configured output caps (#13226, #13849).
///
/// Why: one model-wide `[models.reviewer].max_tokens` cannot give a model with a
/// larger output window a larger cap without raising every other model's cap.
/// What: `configured` is `[models.reviewer].max_tokens`; `by_model` is the
/// `[models.reviewer.max_tokens_by_model]` table. A zero in either reads as
/// unset. `prompt::reviewer_max_tokens` resolves the cap from both.
/// Test: `reviewer_output_caps_per_model_matches_the_exact_id`,
/// `reviewer_output_caps_read_the_config_file`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewerOutputCaps {
    /// `[models.reviewer].max_tokens` when the config file sets it.
    pub configured: Option<u32>,
    /// Exact model id → output cap.
    pub by_model: BTreeMap<String, u32>,
}

impl ReviewerOutputCaps {
    /// Caps with no per-model table; `const` so a test can hold one in a `static`.
    pub const fn new(configured: Option<u32>) -> Self {
        Self {
            configured,
            by_model: BTreeMap::new(),
        }
    }

    /// The per-model cap for exactly `model`, if the table names it with a
    /// non-zero value. No prefix stripping and no case folding.
    pub fn per_model(&self, model: &str) -> Option<u32> {
        self.by_model.get(model).copied().filter(|&n| n > 0)
    }
}

/// All three per-role model configurations, fully resolved.
///
/// Why: the pipeline and summarizer receive a single `RoleModels` value that
/// already encodes provider+model+temperature for each role, eliminating any
/// runtime config lookup during a review pass.
/// What: holds resolved `RoleConfig` for each of the three roles.
/// Test: `role_models_precedence_cli_wins`, `role_models_precedence_env_wins`,
/// `role_models_precedence_config_file_wins`, `role_models_precedence_defaults`.
#[derive(Debug, Clone)]
pub struct RoleModels {
    /// Reviewer: the main LLM pass that produces the review body.
    pub reviewer: RoleConfig,
    /// Verifier: per-finding verification round (must be foundation-lifecycle
    /// ACTIVE per spec REV-340).
    pub verifier: RoleConfig,
    /// Summarizer: diff Stage-C classification.
    pub summarizer: RoleConfig,
    /// True when the verifier model came from the built-in default, with no
    /// CLI, manifest, env, or config-file model named (#11527). Only then may
    /// the startup liveness gate fall back to `FALLBACK_VERIFIER_MODEL`.
    pub verifier_from_builtin_default: bool,
    /// `[models.reviewer].max_tokens` and `[models.reviewer.max_tokens_by_model]`
    /// as the config file sets them (#13226, #13849). Empty leaves the reviewer
    /// call on its built-in ceiling (`prompt::reviewer_max_tokens`);
    /// `reviewer.max_tokens` always holds a value.
    pub reviewer_output_caps: ReviewerOutputCaps,
    /// `[models.reviewer.reasoning_by_model]` as the config file sets it
    /// (#13849); validated per call by `pipeline::reasoning`.
    pub reviewer_reasoning: ReviewerReasoning,
    /// Model slugs the operator's account is authorized to invoke (#10757).
    /// Empty when neither `TRUSTY_REVIEW_AUTHORIZED_MODELS` nor
    /// `[models] authorized` names any; see [`resolve_authorized_models`].
    pub authorized_models: Vec<String>,
    /// #10757: set when the config file declares `[models] authorized` but it
    /// cannot be parsed and no env list overrides it; `compare` must refuse.
    pub authorized_models_error: Option<AuthorizedModelsError>,
    /// The first parseable provider an explicit layer named — `--provider`,
    /// manifest, `TRUSTY_REVIEW_PROVIDER`, or any `[models.*].provider`.
    /// `None` when every role took the built-in default. #13701: only an
    /// explicit `bedrock` here turns the Bedrock connector on.
    pub explicit_provider: Option<Provider>,
}

/// A `[models] authorized` key that is present but unparseable (#10757).
///
/// Why: falling back to the built-in compare set would invoke models the
/// operator never authorized.
/// What: carries the config file path and the parse error text.
/// Test: `config_tests::compare_refuses_malformed_authorized_key`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot parse `[models] authorized` in {path}: {reason}")]
pub struct AuthorizedModelsError {
    /// The config file that declared the key.
    pub path: String,
    /// Why the value could not be read as a list of model slugs.
    pub reason: String,
}

impl RoleModels {
    /// Resolve `RoleModels` from the four-level precedence chain.
    ///
    /// Why: spec REV-313 defines: CLI flag → per-role env var → config file
    /// → built-in default.  This constructor implements that chain for all
    /// three roles simultaneously.
    /// What: each role's fields are resolved independently.  `cli_overrides`
    /// carries any values the caller parsed from `--reviewer-model` etc.
    /// `file_models` carries parsed TOML table values.  Both may be `None` to
    /// skip that layer.  The built-in default is a `ModelTier` (#5971): the
    /// reviewer asks for `Analysis`, the summarizer for `Classification`, and
    /// the tier resolves against whichever provider won its own chain. The
    /// verifier's built-in layer is a non-Claude model instead (#11527, see
    /// `cross_family_verifier_default`); a same-model pair logs a warning.
    ///
    /// The verifier and summarizer take `Classification` for its COST, not
    /// because verifying or summarising IS classification (#5987).  The owner
    /// ruling is that the model doing the judging is opus while not every
    /// inference in the chain needs to be, and `Classification` is the cheapest
    /// tier — the two roles land there for that reason alone.  Classification
    /// as a workload is a separate concern that happens to resolve the same
    /// model today; if the tiers diverge, revisit which one these roles want
    /// rather than assuming this mapping still follows.
    /// Test: unit tests in `config::tests` cover all four precedence levels;
    /// the tier layer by `role_models_openrouter_*` / `role_models_bedrock_*`.
    pub fn resolve(
        cli_overrides: Option<&RoleCliOverrides>,
        env: &RoleEnv,
        file_models: Option<&FileModels>,
    ) -> Self {
        Self::resolve_with_manifest(cli_overrides, None, env, file_models)
    }

    /// [`Self::resolve`] with the manifest layer #6135 added above the env one.
    ///
    /// Why: a report manifest carries the inference identity of the run that
    /// produced it, and that identity must survive travelling to another machine
    /// — which the environment and the host's config file do not. Owner ruling
    /// 2026-08-21: "In audit mode, trusty review should use the same provider as
    /// audit to make it portable. From the manifest."
    /// What: the chain becomes CLI flag → manifest → env var → config file →
    /// built-in default, per field. `manifest = None` (or a manifest with no
    /// `[inference]` section) leaves resolution byte-identical to before, which
    /// is what keeps an old package rendering as it always did.
    ///
    /// The manifest sits ABOVE the environment deliberately: `trusty-audit` sets
    /// both to the same values, so the order only matters for a re-render on a
    /// host whose own environment disagrees — and there the manifest is the one
    /// that knows what produced the report.
    /// Test: `config_tests::role_models_manifest_beats_env_and_config_file`,
    /// `config_tests::role_models_without_a_manifest_layer_are_unchanged`.
    pub fn resolve_with_manifest(
        cli_overrides: Option<&RoleCliOverrides>,
        manifest: Option<&RoleManifest>,
        env: &RoleEnv,
        file_models: Option<&FileModels>,
    ) -> Self {
        let manifest_provider = manifest.and_then(|m| m.provider.as_deref());
        let explicit_provider = [
            cli_overrides.and_then(|c| c.provider.as_deref()),
            manifest_provider,
            env.provider.as_deref(),
            file_models
                .and_then(|f| f.reviewer.as_ref())
                .and_then(|r| r.provider.as_deref()),
            file_models
                .and_then(|f| f.verifier.as_ref())
                .and_then(|r| r.provider.as_deref()),
            file_models
                .and_then(|f| f.summarizer.as_ref())
                .and_then(|r| r.provider.as_deref()),
        ]
        .into_iter()
        .flatten()
        .find_map(|s| s.parse::<Provider>().ok());
        // #13701: every role's built-in provider is the connector's provider, so
        // a role reaches Bedrock only when Bedrock is the connector or that role
        // names it. With no connector, Bedrock is a placeholder never built.
        let default_provider = super::connector::connector_from(
            explicit_provider.as_ref(),
            env.openrouter_key_present,
            env.fireworks_key_present,
        )
        .map_or(Provider::Bedrock, super::connector::Connector::provider);
        let reviewer = resolve_role(
            cli_overrides.and_then(|c| c.reviewer_model.as_deref()),
            cli_overrides.and_then(|c| c.provider.as_deref()),
            manifest.and_then(|m| m.reviewer_model.as_deref()),
            manifest_provider,
            env.reviewer_model.as_deref(),
            env.provider.as_deref(),
            file_models.and_then(|f| f.reviewer.as_ref()),
            |p| ModelTier::Analysis.resolve(p.provider_id()),
            crate::llm::models::DEFAULT_REVIEWER_MODEL,
            default_provider.clone(),
            0.3,
            4096,
        );
        // #11527: record whether any explicit layer named a verifier model.
        let verifier_from_builtin_default = cli_overrides
            .and_then(|c| c.verifier_model.as_deref())
            .or(manifest.and_then(|m| m.verifier_model.as_deref()))
            .or(env.verifier_model.as_deref())
            .or(file_models
                .and_then(|f| f.verifier.as_ref())
                .and_then(|v| v.model.as_deref()))
            .is_none();
        let verifier = resolve_role(
            cli_overrides.and_then(|c| c.verifier_model.as_deref()),
            cli_overrides.and_then(|c| c.provider.as_deref()),
            manifest.and_then(|m| m.verifier_model.as_deref()),
            manifest_provider,
            env.verifier_model.as_deref(),
            env.provider.as_deref(),
            file_models.and_then(|f| f.verifier.as_ref()),
            // #11527: a different model family from the reviewer, not the tier.
            cross_family_verifier_default,
            crate::llm::models::DEFAULT_VERIFIER_MODEL,
            default_provider.clone(),
            1.0,
            128,
        );
        let summarizer = resolve_role(
            cli_overrides.and_then(|c| c.summarizer_model.as_deref()),
            cli_overrides.and_then(|c| c.provider.as_deref()),
            manifest.and_then(|m| m.summarizer_model.as_deref()),
            manifest_provider,
            env.summarizer_model.as_deref(),
            env.provider.as_deref(),
            file_models.and_then(|f| f.summarizer.as_ref()),
            |p| ModelTier::Classification.resolve(p.provider_id()),
            crate::llm::models::DEFAULT_SUMMARIZER_MODEL,
            default_provider,
            0.0,
            4096,
        );
        let roles = Self {
            reviewer,
            verifier,
            summarizer,
            verifier_from_builtin_default,
            // #13226, #13849: the reviewer call honors explicit ceilings only.
            reviewer_output_caps: file_models
                .and_then(|f| f.reviewer.as_ref())
                .map(|r| ReviewerOutputCaps {
                    configured: r.max_tokens,
                    by_model: r.max_tokens_by_model.clone(),
                })
                .unwrap_or_default(),
            reviewer_reasoning: ReviewerReasoning::from_raw(
                file_models
                    .and_then(|f| f.reviewer.as_ref())
                    .and_then(|r| r.reasoning_by_model.clone()),
            ),
            // #10757: model access comes from config, not a hard-coded list.
            authorized_models: resolve_authorized_models(
                env.authorized_models.as_deref(),
                file_models,
            ),
            authorized_models_error: None,
            explicit_provider,
        };
        // #11527: surface a reviewer/verifier pair that shares one model.
        if let Some(message) = roles.same_model_warning() {
            warn!("{message}");
        }
        roles
    }

    /// Warning text when the reviewer and verifier resolve to the same model.
    ///
    /// Why: a verifier on the reviewer's own model repeats the reviewer's
    /// errors instead of catching them (#11527). An operator may still choose
    /// that pair, so it is a warning, never a refusal.
    /// What: compares the two model ids after stripping any `bedrock/` /
    /// `openrouter/` / `fireworks/` routing prefix; `Some` names the shared id.
    /// Test: `config_tests::same_model_warning_fires_when_reviewer_and_verifier_match`,
    /// `config_tests::default_verifier_is_a_different_family_from_the_reviewer`.
    pub fn same_model_warning(&self) -> Option<String> {
        let reviewer = crate::llm::strip_provider_prefix(&self.reviewer.model);
        let verifier = crate::llm::strip_provider_prefix(&self.verifier.model);
        (reviewer == verifier).then(|| {
            format!(
                "reviewer and verifier both resolve to model {reviewer:?}; the verifier \
                 cannot catch errors its own model makes — set a different verifier \
                 model (TRUSTY_REVIEW_VERIFIER_MODEL / --verifier-model) unless this is \
                 intended"
            )
        })
    }

    /// Convenience: resolve with only env vars (no CLI, no config file).
    ///
    /// Why: tests and simple callers don't always want to construct all layers.
    /// What: calls `resolve` with `cli_overrides = None` and `file_models = None`.
    /// Test: used by unit tests in `config::tests`.
    pub fn from_env(env: &RoleEnv) -> Self {
        Self::resolve(None, env, None)
    }
}

/// CLI-provided per-invocation overrides (all optional).
///
/// Why: spec REV-312 requires CLI flags to be the highest-precedence override
/// for model selection; this same bag is reused as the general CLI-overrides
/// carrier for any other `run`/`compare` flag that must outrank every config
/// layer (e.g. `--review-template`, issue #2995) rather than inventing a
/// second plumbing path from `commands/` into `ReviewConfig::from_env_and_file`.
/// What: a plain struct carried from the CLI argument parser into
/// `RoleModels::resolve` (model fields) and `ReviewConfig::from_env_and_file`
/// (`review_template`).
/// Test: covered by `role_models_precedence_cli_wins`.
#[derive(Debug, Default, Clone)]
pub struct RoleCliOverrides {
    /// `--reviewer-model <id>`.
    pub reviewer_model: Option<String>,
    /// `--verifier-model <id>`.
    pub verifier_model: Option<String>,
    /// `--summarizer-model <id>`.
    pub summarizer_model: Option<String>,
    /// `--provider openrouter|bedrock`.
    pub provider: Option<String>,
    /// `--review-template <name>` (issue #2995) — highest-precedence override
    /// for the named review-template addendum; see `ReviewConfig::review_template`.
    pub review_template: Option<String>,
}

/// Per-role model ids read from environment variables.
///
/// Why: spec REV-313 / doc 06 §LLM defines `TRUSTY_REVIEW_REVIEWER_MODEL`,
/// `TRUSTY_REVIEW_VERIFIER_MODEL`, `TRUSTY_REVIEW_SUMMARIZER_MODEL`, and
/// `TRUSTY_REVIEW_PROVIDER` as the second precedence layer.
/// What: struct populated from `std::env` inside `ReviewConfig::from_env_and_file`.
/// Test: `role_models_precedence_env_wins`.
#[derive(Debug, Default, Clone)]
pub struct RoleEnv {
    pub reviewer_model: Option<String>,
    pub verifier_model: Option<String>,
    pub summarizer_model: Option<String>,
    pub provider: Option<String>,
    /// `TRUSTY_REVIEW_AUTHORIZED_MODELS` — comma-separated slugs (#10757).
    pub authorized_models: Option<String>,
    /// #13701: `OPENROUTER_API_KEY` is set and non-blank. Makes OpenRouter the
    /// built-in provider; the key itself is never held here.
    pub openrouter_key_present: bool,
    /// #13701: `FIREWORKS_API_KEY` is set and non-blank; with an explicit
    /// `fireworks` it makes Fireworks every role's built-in provider.
    pub fireworks_key_present: bool,
}

/// Per-role model ids a report manifest declares (#6135).
///
/// Why: the manifest is the durable carrier of a run's inference identity — it
/// travels with the package, so a re-render on another machine reproduces the
/// provider and models the original run used instead of inheriting the host's
/// config. See [`RoleModels::resolve_with_manifest`] for where it sits.
/// What: the same four fields as [`RoleEnv`], deliberately: they are the same
/// selection, arriving through a different channel. A key is NEVER among them.
/// Test: `config_tests::role_models_manifest_beats_env_and_config_file`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RoleManifest {
    /// Reviewer model id declared by the manifest.
    pub reviewer_model: Option<String>,
    /// Verifier model id declared by the manifest.
    pub verifier_model: Option<String>,
    /// Summarizer model id declared by the manifest.
    pub summarizer_model: Option<String>,
    /// Provider id declared by the manifest.
    pub provider: Option<String>,
}

impl RoleEnv {
    /// Load role-model env vars.
    ///
    /// Why: encapsulates all env-var reads for role models so callers don't
    /// need to spell out variable names.
    /// What: reads `TRUSTY_REVIEW_REVIEWER_MODEL`, `TRUSTY_REVIEW_VERIFIER_MODEL`,
    /// `TRUSTY_REVIEW_SUMMARIZER_MODEL`, `TRUSTY_REVIEW_PROVIDER` from the
    /// process environment.
    /// Test: `role_models_precedence_env_wins` sets these vars and asserts.
    pub fn from_env() -> Self {
        Self {
            reviewer_model: std::env::var("TRUSTY_REVIEW_REVIEWER_MODEL").ok(),
            verifier_model: std::env::var("TRUSTY_REVIEW_VERIFIER_MODEL").ok(),
            summarizer_model: std::env::var("TRUSTY_REVIEW_SUMMARIZER_MODEL").ok(),
            provider: std::env::var("TRUSTY_REVIEW_PROVIDER").ok(),
            authorized_models: std::env::var("TRUSTY_REVIEW_AUTHORIZED_MODELS").ok(),
            openrouter_key_present: std::env::var(trusty_common::env_vars::ENV_OPENROUTER_API_KEY)
                .is_ok_and(|k| !k.trim().is_empty()),
            fireworks_key_present: std::env::var("FIREWORKS_API_KEY")
                .is_ok_and(|k| !k.trim().is_empty()),
        }
    }
}

/// TOML `[models]` table.
///
/// Why: config-file parsing needs a struct to accept partial override tables.
/// What: each field is an optional `RoleConfigOverride`.
/// Test: covered by `ReviewConfig::from_env_and_file`.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct FileModels {
    pub reviewer: Option<RoleConfigOverride>,
    pub verifier: Option<RoleConfigOverride>,
    pub summarizer: Option<RoleConfigOverride>,
    /// `[models] authorized = ["bedrock/<id>", ...]` — the models the
    /// operator's account is authorized to invoke (#10757).
    #[serde(default)]
    pub authorized: Vec<String>,
}

/// Resolve the operator-declared authorized model list (#10757).
///
/// Why: whether an account may invoke a model is a fact about that account,
/// so it must come from the operator, never from a list compiled into the
/// binary (a stale one hid Opus 4.8 after the account was granted it).
/// What: a non-blank `TRUSTY_REVIEW_AUTHORIZED_MODELS` (comma-separated)
/// wins; otherwise `[models] authorized`. Entries are trimmed, blanks dropped.
/// Empty means "none declared".
/// Test: `config_tests::authorized_models_env_beats_config_file`,
/// `config_tests::compare_set_uses_config_authorized_model`.
pub fn resolve_authorized_models(env: Option<&str>, file: Option<&FileModels>) -> Vec<String> {
    let clean = |ids: &mut dyn Iterator<Item = &str>| -> Vec<String> {
        ids.map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let from_env = env.map(|v| clean(&mut v.split(','))).unwrap_or_default();
    if !from_env.is_empty() {
        return from_env;
    }
    file.map(|f| clean(&mut f.authorized.iter().map(String::as_str)))
        .unwrap_or_default()
}

impl RoleModels {
    /// The model set `compare` runs when `--models` is not given (#10757).
    ///
    /// Why: a malformed `[models] authorized` must not fail open to the
    /// built-in set, which may name models the account cannot invoke.
    /// What: returns `authorized_models_error` when set; otherwise
    /// `compare_models(&authorized_models)`.
    /// Test: `config_tests::compare_refuses_malformed_authorized_key`,
    /// `config_tests::compare_set_uses_config_authorized_model`.
    pub fn compare_default_models(&self) -> Result<Vec<String>, AuthorizedModelsError> {
        match &self.authorized_models_error {
            Some(err) => Err(err.clone()),
            None => Ok(crate::llm::models::compare_models(&self.authorized_models)),
        }
    }
}

// ─── Resolution helper (private) ─────────────────────────────────────────────

/// Built-in verifier model for `provider`: a non-Claude family (#11527).
///
/// Why: every reviewer default is Claude, and a verifier from the same family
/// shares its blind spots (owner ruling D52). The verifier's built-in layer
/// therefore names a different family, not the `Classification` tier.
/// What: Bedrock → Amazon Nova Pro, OpenRouter → Gemini 2.5 Flash; any other
/// provider falls back to the `Classification` tier.
/// Test: `config_tests::default_verifier_is_a_different_family_from_the_reviewer`.
fn cross_family_verifier_default(provider: &Provider) -> Option<&'static str> {
    match provider {
        Provider::Bedrock => Some(crate::llm::models::DEFAULT_VERIFIER_MODEL),
        Provider::OpenRouter => Some(crate::llm::models::OPENROUTER_VERIFIER_MODEL),
        Provider::Fireworks => ModelTier::Classification.resolve(provider.provider_id()),
    }
}

/// Parse one precedence layer's provider string, warning on a value that fails.
///
/// Why: `resolve_role` used to collapse the CLI and env layers with
/// `cli_provider.or(env_provider)` before parsing.  `Option::or` falls through
/// on absence only, so an unparsable `--provider` value still won that slot and
/// `TRUSTY_REVIEW_PROVIDER` was never consulted — resolution dropped straight
/// to the config file or the built-in default, collapsing two of the four
/// documented layers into one (#5679).
/// What: returns `Some` only when `raw` is present AND parses.  An absent value
/// and an unparsable one both return `None`, so the caller advances to the next
/// layer either way; the unparsable case logs a warning naming `source` so a
/// typo is visible rather than silently downgraded.
/// Test: `role_models_unparsable_cli_provider_falls_through_to_env`,
/// `role_models_unparsable_cli_and_env_provider_fall_through_to_config_file`,
/// `role_models_unparsable_provider_at_every_layer_falls_back_to_default`,
/// `role_models_valid_cli_provider_still_beats_env`.
fn parse_provider_layer(raw: Option<&str>, source: &str) -> Option<Provider> {
    raw.and_then(|s| {
        s.parse::<Provider>()
            .map_err(|e| {
                warn!("ignoring unparsable provider {s:?} from {source}: {e}");
            })
            .ok()
    })
}

/// Resolve a single role's full config from the four-level precedence chain.
///
/// Why: avoids copy-pasting the same precedence logic three times.
/// What: each parameter is one precedence level; the first `Some` wins.  For
/// `provider`, a layer that is present but does not parse as a `Provider`
/// counts as absent and yields to the next layer (#5679) — it never consumes
/// the chain.  The provider is resolved BEFORE the model so the built-in model
/// default can be a tier lookup against the resolved provider (#5971); the
/// three explicit layers above it are unaffected, because the tier is only
/// consulted once CLI, env, and config file have all declined.
/// Test: covered indirectly by `RoleModels` unit tests; the provider
/// parse-failure arm is covered by the `role_models_unparsable_*` tests; the
/// tier arm by `role_models_openrouter_reviewer_resolves_opus_tier` and
/// `role_models_bedrock_reviewer_keeps_sonnet_default`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_role(
    cli_model: Option<&str>,
    cli_provider: Option<&str>,
    manifest_model: Option<&str>,
    manifest_provider: Option<&str>,
    env_model: Option<&str>,
    env_provider: Option<&str>,
    file: Option<&RoleConfigOverride>,
    builtin_default: fn(&Provider) -> Option<&'static str>,
    default_model: &str,
    default_provider: Provider,
    default_temp: f32,
    default_max_tokens: u32,
) -> RoleConfig {
    // Provider: CLI → manifest (#6135) → env → config file → built-in default.
    // #5679: each layer parses on its own so a bad value yields the next layer, not the default.
    let provider = parse_provider_layer(cli_provider, "--provider")
        .or_else(|| parse_provider_layer(manifest_provider, "manifest [inference].provider"))
        .or_else(|| parse_provider_layer(env_provider, "TRUSTY_REVIEW_PROVIDER"))
        .or_else(|| {
            parse_provider_layer(
                file.and_then(|f| f.provider.as_deref()),
                "config file [models.*].provider",
            )
        })
        .unwrap_or(default_provider);

    // Model: CLI → manifest → env → config file → tier default → pinned built-in
    // default.
    // #5971: the tier is the built-in layer, so an explicitly-named id at any of
    // the layers above still wins. `default_model` remains the fallback
    // for a (tier, provider) pair with no verified id — notably Bedrock's opus
    // tiers, which are deliberately unmapped.
    let model = cli_model
        .or(manifest_model)
        .or(env_model)
        .or(file.and_then(|f| f.model.as_deref()))
        .or_else(|| builtin_default(&provider))
        .unwrap_or(default_model)
        .to_string();

    // Temperature: config file → built-in default.
    let temperature = file.and_then(|f| f.temperature).unwrap_or(default_temp);

    // max_tokens: config file → built-in default.
    let max_tokens = file
        .and_then(|f| f.max_tokens)
        .unwrap_or(default_max_tokens);

    RoleConfig {
        provider,
        model,
        temperature,
        max_tokens,
    }
}
