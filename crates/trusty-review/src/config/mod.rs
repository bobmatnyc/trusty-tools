//! Global configuration for trusty-review.
//!
//! Why: centralises all config resolution (env-var + TOML file) so the
//! pipeline and providers receive a single owned `ReviewConfig` value and
//! there is no global state.  The two-layer design (global service config +
//! per-repo YAML) mirrors the Python predecessor (source-analysis §8, §10).
//!
//! What: exposes `ReviewConfig` (loaded from env + optional TOML file),
//! `Provider` enum, and re-exports the per-role model resolution types from
//! the `role_models` submodule.  The `constants` submodule holds confidence-
//! threshold constants from spec §06.
//!
//! Test: `RoleModels` precedence resolution is covered by unit tests in this
//! module; `ReviewConfig` env-loading is covered by `test_config_from_env`.

// #13701: review is off until the user configures a model connector.
pub mod connector;
#[cfg(test)]
mod connector_tests;
pub mod constants;
pub mod context;
pub mod index_resolver;
pub mod mapreduce;
pub mod reasoning; // #13849
// #8649: per-call owner/repo -> index resolution for `review_pr`.
// #8651: public, ungated — the webhook drain, the service `review` operation
// and the CLI `run` resolve through `pipeline::pr_index`, whose error type
// lives here. The resolver functions themselves stay crate-only.
pub mod repo_index;
pub mod role_models;
pub mod verification;
// Why: voice configuration loading extracted to keep config/mod.rs under the
// 500-line cap (#610) after adding voice support (#754/#756).
pub mod voice;
// Why: per-project `.trusty-review.toml` discovery (issue #2995) — separated
// so the pure/impure git-root-walk split mirrors `index_resolver`.
pub mod repo_config;
// #11899: `[[review.skills]]` entries of `.trusty-review.toml` (DOC-93).
pub(crate) mod review_skills;
// Why: `[review]` config-file section + named review-template precedence
// resolution (issue #2995) — mirrors the `voice` submodule's pattern.
pub mod review_template;

pub use index_resolver::{
    SourceRootResolution, canonical_source_root, find_git_root, repo_root_from_cwd,
    resolve_index_from_list, resolve_source_root,
};
pub use mapreduce::{DiffStats, MapMode, MapReduceConfig, ReviewPath, select_review_mode};

pub use connector::{Connector, NotConfigured};
pub use context::{ContextConfig, ContextFileConfig, InvocationSurface};
pub use repo_config::find_repo_config_path;
pub use review_template::ReviewFileConfig;
pub use role_models::{
    FileModels, ReviewerOutputCaps, ReviewerReasoning, RoleCliOverrides, RoleConfig,
    RoleConfigOverride, RoleEnv, RoleManifest, RoleModels,
};
pub use verification::{VerificationConfig, VerificationFileConfig};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::warn;

// ─── Service defaults ─────────────────────────────────────────────────────────

/// Where `--analyze` looks for the trusty-analyze daemon when
/// `PR_INTELLIGENCE_ANALYZER_SOCKET` is unset.
///
/// Why (#6287, ADR-0032): the daemon serves a Unix socket now, and the path is
/// DERIVED — it and every consumer resolve it through the same
/// `trusty_common::daemon_socket_path` call. That removes the whole class of
/// bug #6038 fixed here: a hand-written default address cannot disagree with
/// what the daemon binds when neither side writes one down.
/// What: `<data dir>/trusty-analyze/trusty-analyze.sock`, or an empty path when
/// the data directory cannot be resolved — which `--analyze` then reports as an
/// unreachable daemon rather than guessing.
/// Test: `config::tests::analyzer_socket_defaults_to_the_derived_path`.
#[must_use]
pub fn default_analyzer_socket() -> std::path::PathBuf {
    trusty_common::daemon_socket_path("trusty-analyze").unwrap_or_default()
}

// ─── Provider identifier ──────────────────────────────────────────────────────

/// LLM backend provider.
///
/// Why: captures the provider selection in a typed enum so config code and
/// the provider factory can switch cleanly without string comparisons.
/// What: `OpenRouter` targets the OpenRouter API; `Bedrock` targets AWS
/// Bedrock Converse; `Fireworks` targets the Fireworks.ai OpenAI-compatible
/// API.  Serialised as lowercase (`"openrouter"`, `"bedrock"`, `"fireworks"`).
/// Test: `provider_roundtrip_serde` verifies JSON serialisation symmetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// OpenRouter (default for Stage 1 / local dev).
    #[default]
    OpenRouter,
    /// AWS Bedrock Converse API.
    Bedrock,
    /// Fireworks.ai OpenAI-compatible API.
    Fireworks,
}

impl Provider {
    /// The `trusty-common` provider identity this backend corresponds to.
    ///
    /// Why: `ModelTier::resolve` keys off `trusty_common`'s `ProviderId`, and
    /// this crate's `Provider` is a narrower enum covering only the three
    /// backends trusty-review builds clients for. The tier lookup needs the
    /// shared identity, so the two are bridged in one place rather than at each
    /// call site (#5971).
    /// What: a total mapping — every `Provider` variant has a `ProviderId`.
    /// Test: `provider_maps_to_common_provider_id`.
    pub fn provider_id(&self) -> trusty_common::inference::ProviderId {
        use trusty_common::inference::ProviderId;
        match self {
            Provider::OpenRouter => ProviderId::OpenRouter,
            Provider::Bedrock => ProviderId::Bedrock,
            Provider::Fireworks => ProviderId::Fireworks,
        }
    }

    /// The narrow `Provider` for a shared [`ProviderId`], when one exists.
    ///
    /// Why: #6114 infers a provider from a model id's shape, and that inference
    /// speaks `ProviderId` — the shared identity covers eight providers while
    /// this crate builds clients for three. Mapping back in one place keeps a
    /// call site from having to decide what an unbuildable provider means.
    /// What: the inverse of [`Provider::provider_id`]; `None` for a
    /// `ProviderId` this crate has no client for (Anthropic, OpenAI, Together,
    /// AtlasCloud, Local).
    /// Test: `provider_id_round_trips_both_ways`,
    /// `unbuildable_provider_ids_map_to_none`.
    ///
    /// [`ProviderId`]: trusty_common::inference::ProviderId
    pub fn from_provider_id(id: trusty_common::inference::ProviderId) -> Option<Self> {
        use trusty_common::inference::ProviderId;
        match id {
            ProviderId::OpenRouter => Some(Provider::OpenRouter),
            ProviderId::Bedrock => Some(Provider::Bedrock),
            ProviderId::Fireworks => Some(Provider::Fireworks),
            ProviderId::Anthropic
            | ProviderId::OpenAI
            | ProviderId::Together
            | ProviderId::AtlasCloud
            | ProviderId::Local => None,
        }
    }
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Provider::OpenRouter => write!(f, "openrouter"),
            Provider::Bedrock => write!(f, "bedrock"),
            Provider::Fireworks => write!(f, "fireworks"),
        }
    }
}

impl std::str::FromStr for Provider {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "openrouter" => Ok(Provider::OpenRouter),
            "bedrock" => Ok(Provider::Bedrock),
            "fireworks" => Ok(Provider::Fireworks),
            other => Err(format!("unknown provider: {other}")),
        }
    }
}

// ─── --source-root outcome (#2994) ────────────────────────────────────────────

/// Outcome of `ReviewConfig::resolve_source_root`.
///
/// Why: the caller (`cmd_run`/`cmd_compare`) needs to know whether an explicit
/// `--source-root <dir>` resolved to a real index (nothing further to do) or
/// forced a diff-only fallback that also requires swapping in a
/// `NullSearchClient` AND a `NullAnalyzeClient` and surfacing the notice to
/// the operator.
/// What: `Matched` carries the resolved index id (already applied to
/// `search_index` by the time this is returned — informational only);
/// `DiffOnly` carries the human-readable notice to print/log.
/// Test: `source_root_matches_registered_index`,
/// `source_root_no_match_forces_diff_only`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceRootOutcome {
    /// `--source-root` mapped to this registered index id.
    Matched(String),
    /// No registered index matched (or the daemon was unreachable) — diff-only
    /// review with this notice.
    DiffOnly(String),
}

// ─── Global ReviewConfig ──────────────────────────────────────────────────────

/// Top-level TOML file shape.
///
/// Why: needed to deserialise the optional config file into a typed struct
/// before merging with env-var values.
/// What: mirrors the TOML tables described in spec §06 §5.
/// Test: covered indirectly by `ReviewConfig::from_env_and_file`.
#[derive(Debug, Default, Deserialize)]
struct TomlFile {
    #[serde(default)]
    models: FileModels,
    #[serde(default)]
    verification: VerificationFileConfig,
    #[serde(default)]
    context: ContextFileConfig,
    #[serde(default)]
    voice: voice::VoiceFileConfig,
    #[serde(default)]
    coverage: crate::coverage::CoverageFileConfig,
    // Why: `[review] template = "<name>"` (issue #2995) — resolved by
    // `review_template::load_review_template`.
    #[serde(default)]
    review: review_template::ReviewFileConfig,
}

/// Global service configuration for trusty-review.
///
/// Why: the pipeline and providers receive this single owned value; no global
/// state is used anywhere.  Every field has a documented env var and default.
/// What: loaded from `ReviewConfig::from_env_and_file`.  Fields mirror the
/// Python env-var list (source-analysis §10, spec §06).
/// Test: `test_config_from_env` overrides key env vars and asserts values.
#[derive(Debug, Clone)]
pub struct ReviewConfig {
    // ── Pipeline flags ─────────────────────────────────────────────────────
    /// `PR_INTELLIGENCE_DRY_RUN` (default: true). When true, no comments are
    /// posted to GitHub.
    ///
    /// #4460: the CLI `run` subcommand does NOT consult this field for its
    /// live-vs-dry decision — it always passes a forcing `TriggerDecision`
    /// derived from the explicit `--live` flag (see
    /// `commands::run::trigger_for_live_flag`), so an ambient env var alone
    /// can never make `run` post. This field still governs the webhook/service
    /// default (no per-request signal available there) and status reporting.
    pub dry_run: bool,

    // ── Repo gating ────────────────────────────────────────────────────────
    /// `PR_INTELLIGENCE_ENABLED_REPOS` (default: `*`).
    pub enabled_repos: String,
    /// `PR_INTELLIGENCE_EXCLUDED_REPOS` (default: `""`).
    pub excluded_repos: String,
    /// `PR_INTELLIGENCE_EXCLUDED_AUTHORS` (default: `""`).
    pub excluded_authors: String,

    // ── Storage paths ──────────────────────────────────────────────────────
    /// `PR_INTELLIGENCE_LOG_DIR` — directory for review logs and dedup store.
    pub log_dir: PathBuf,

    // ── LLM / provider ─────────────────────────────────────────────────────
    /// OpenRouter API key (`OPENROUTER_API_KEY`).
    pub openrouter_api_key: String,
    /// Fireworks.ai API key (`FIREWORKS_API_KEY`).
    ///
    /// The env var name matches trusty-common's `env_var_for("fireworks")`
    /// convention, so a key exported for tcode works here unchanged.
    pub fireworks_api_key: String,

    // ── Service dependencies ───────────────────────────────────────────────
    /// trusty-search base URL (`TRUSTY_SEARCH_URL`), empty when unset.
    ///
    /// #9214: the HTTP leg only, and only when set. Empty means the socket leg,
    /// with no TCP fallback; see
    /// `integrations::search_transport::SearchTransport::resolve`.
    pub search_url: String, // #9214 phase C: delete
    /// trusty-analyze's Unix socket (`PR_INTELLIGENCE_ANALYZER_SOCKET`, default
    /// [`default_analyzer_socket`]).
    pub analyzer_socket: std::path::PathBuf,
    /// Default trusty-search index (`TRUSTY_SEARCH_INDEX`, default `main`).
    ///
    /// When `TRUSTY_SEARCH_INDEX` is not set, this starts as `"main"` and is
    /// overwritten by `ReviewConfig::resolve_index` at startup (issue #661).
    /// Empty means no index covers this checkout (#8411): the context gate
    /// reviews the diff alone, labelled DEGRADED, or skips where search is
    /// required.
    /// The MCP `review_pr` tool does not use it directly: it resolves the PR
    /// repo's own index per call (`repo_index::resolve_repo_index`, #8649).
    pub search_index: String,

    /// True when `TRUSTY_SEARCH_INDEX` was explicitly set by the operator.
    ///
    /// Why: auto-derivation must respect explicit configuration; checking
    /// whether the env var was present is cheaper than re-reading it later.
    /// What: set to `true` only when `std::env::var("TRUSTY_SEARCH_INDEX")` is
    /// `Ok(_)` at config-load time.  Used by `resolve_index` to skip derivation.
    /// Test: covered by the `resolve_index` unit tests in `config_tests.rs`.
    pub search_index_explicit: bool,

    // ── GitHub App authentication (REV-400–REV-402) ────────────────────────
    /// GitHub App ID (`GITHUB_APP_ID`).  `None` disables App auth.
    pub github_app_id: Option<String>,
    /// RSA private key PEM for the GitHub App (`GITHUB_APP_PRIVATE_KEY`).
    /// The PEM may have `\n`-escaped newlines (expanded at load time).
    pub github_app_private_key: Option<String>,
    /// PAT fallback token (`GITHUB_TOKEN`).
    pub github_token: String,
    /// Installation IDs keyed by org name (case-insensitive).
    ///
    /// Populated from `GITHUB_INSTALLATION_ID_DEFAULT_ORG` (org named by
    /// `GITHUB_INSTALLATION_DEFAULT_ORG`) and `GITHUB_INSTALLATION_ID_HOTSTATS`.
    /// A deprecated per-org variable is still read as a fallback.
    pub github_installations: Vec<(String, u64)>,

    // ── Trigger classification (Phase 1, #582 / REV-703) ───────────────────
    /// Bot username whose `review_requested` triggers a live (posted) review.
    ///
    /// `PR_REVIEW_BOT_USERNAME` (default: `"trusty-review[bot]"`).  When this
    /// login is the requested reviewer, the review is forced live.
    pub bot_username: String,
    /// Additional reviewer logins (case-insensitive) that force a live review.
    ///
    /// `PR_INTELLIGENCE_LIVE_REVIEW_REQUESTERS` — comma-separated list.  When
    /// any of these logins requests the review, it is forced live; all other
    /// reviewers force a dry-run (REV-703).
    pub live_review_requesters: Vec<String>,

    // ── Role models (fully resolved) ───────────────────────────────────────
    /// Resolved per-role model configurations.
    pub role_models: RoleModels,

    // ── Verification round (Phase 2, #583) ─────────────────────────────────
    /// Resolved verification-round settings (`enabled`, `liveness_check`).
    pub verification: VerificationConfig,

    // ── Required-context gate (#590) ───────────────────────────────────────
    /// Resolved required-context settings (`require_search`, `require_analyze`).
    /// `require_analyze` defaults to `true`: a missing trusty-analyze skips the
    /// review rather than degrading to a context-free verdict. `require_search`
    /// defaults to `None` (no explicit operator override) and is instead
    /// resolved PER CALL by `ContextConfig::effective_require_search` from the
    /// caller's `InvocationSurface` (search-unreachable semantics fix, #3030):
    /// `Hosted` surfaces (the webhook bot, CLI GitHub-PR `run`) stay strict
    /// (effectively `true`); `Interactive` surfaces (MCP tool calls, CLI
    /// `--local-diff`/`--base`/`--source-root` local reviews) default to
    /// `false` and degrade instead of hard-skipping. An explicit
    /// `require_search` override (env or TOML) always wins regardless of
    /// surface.
    pub context: ContextConfig,

    // ── External context sources (Phase 6, #550) ───────────────────────────
    /// Resolved per-source settings for the external enrichment sources
    /// (JIRA / Confluence / GitHub Issues).  Each source defaults
    /// to disabled unless its credentials are present (auto-enable) — so the
    /// crate works out of the box with no Atlassian/GitHub-context config.  These
    /// sources are best-effort / fail-open, distinct from the REQUIRED gate above.
    pub context_sources: crate::integrations::context::ContextSourcesConfig,

    // ── Voice package (Phase 3, #754 / #756) ──────────────────────────────
    /// Name of the voice package to load for the 3-layer prompt composition
    /// (stock → principles → voice).
    ///
    /// `TRUSTY_REVIEW_VOICE_PACKAGE` env var or `[voice] package = "house"` in
    /// the TOML config.  Empty/absent = no voice package (opt-in).
    pub voice_package: Option<String>,

    /// Whether the universal best-practices principles layer (#756) is enabled.
    ///
    /// `TRUSTY_REVIEW_PRINCIPLES=false` disables it; defaults to `true`
    /// (default-on per issue #756 spec: "universal/safe").
    /// The config file key is `[voice] principles = false`.
    pub voice_principles: bool,

    // ── Named review template (issue #2995) ────────────────────────────────
    /// Name of the review template appended as a prompt addendum, composing
    /// with (never replacing) the stock rubric and the voice/principles
    /// layers above — see `pipeline::voice_config::build_voice_config` for the
    /// full layering order (stock → principles → voice → review template).
    ///
    /// Resolved via `--review-template <name>` (highest), a repo-scoped
    /// `.trusty-review.toml` `[review] template` key, `TRUSTY_REVIEW_TEMPLATE`,
    /// then the caller-selected config file's `[review] template` key.
    /// `None` = no review template (opt-in, stock rubric unchanged).
    pub review_template: Option<String>,

    // ── Coverage gating (issue #1014) ─────────────────────────────────────
    /// Resolved coverage-gating policy.
    ///
    /// `TRUSTY_REVIEW_COVERAGE_ENABLED=true` enables coverage gating (off by
    /// default).  All fields configurable via env vars or `[coverage]` TOML table.
    /// When `enabled = false`, the coverage pipeline is a complete no-op.
    pub coverage: crate::coverage::CoveragePolicy,
}

impl ReviewConfig {
    /// Load config from env vars merged over an optional TOML file, plus an
    /// auto-discovered repo-scoped `.trusty-review.toml` (issue #2995).
    ///
    /// Why: provides the single, authoritative config-loading path; callers
    /// do not need to know the env-var names or file location.
    /// What: when `config_path` is `None` (no explicit `--config` flag), looks
    /// for `.trusty-review.toml` at the git root of the current working
    /// directory via `repo_config::find_repo_config_path` — an explicit
    /// `config_path` always wins and skips repo discovery entirely (CLI
    /// `--config` > repo file).  Delegates to `from_env_and_file_inner`, the
    /// injectable core used directly by tests to avoid mutating the real
    /// process CWD.
    /// Test: `test_config_from_env` exercises env-var loading; a TOML file
    /// path can be injected for config-file testing; repo-file precedence is
    /// covered in `config_tests.rs` via `from_env_and_file_inner`.
    pub fn from_env_and_file(
        config_path: Option<&std::path::Path>,
        cli_overrides: Option<&RoleCliOverrides>,
    ) -> Self {
        Self::from_env_and_manifest(config_path, cli_overrides, None)
    }

    /// [`Self::from_env_and_file`] with a report manifest's declared inference
    /// identity as a precedence layer (#6135).
    ///
    /// Why: `trusty-review report --manifest <m>` is handed a file that states
    /// which provider and models produced the run. That statement must outrank
    /// the host's own `~/.config/trusty-review/config.toml`, which knows nothing
    /// about the engagement — a stale local `provider = "bedrock"` is what
    /// hijacked a render on 2026-08-21.
    /// What: threads `manifest` into [`RoleModels::resolve_with_manifest`];
    /// everything else is unchanged. `None` is exactly today's behaviour.
    /// Test: `config_tests::config_manifest_layer_beats_a_local_config_file`.
    pub fn from_env_and_manifest(
        config_path: Option<&std::path::Path>,
        cli_overrides: Option<&RoleCliOverrides>,
        manifest: Option<&RoleManifest>,
    ) -> Self {
        let repo_config_path = resolve_repo_config_path(config_path);
        Self::from_env_and_file_inner(
            config_path,
            cli_overrides,
            repo_config_path.as_deref(),
            manifest,
        )
    }

    /// Injectable core of `from_env_and_file` — takes the repo-scoped config
    /// path explicitly instead of discovering it from the real process CWD.
    ///
    /// Why: process CWD is a global OS-level resource; mutating it from a test
    /// is unsafe under Rust's default parallel test execution (other,
    /// unrelated tests may run concurrently in the same binary).  Splitting
    /// out this core lets tests pass a tempdir-rooted `.trusty-review.toml`
    /// path directly, exercising the full repo-file precedence chain with zero
    /// CWD mutation — mirrors the pure/impure split in `repo_config`.
    /// What: identical to the pre-#2995 `from_env_and_file` body, except every
    /// field that supports repo-file precedence (`voice_package`,
    /// `voice_principles`, `review_template`) also consults `repo_toml_file`
    /// ahead of the env var.  When `repo_config_path` is `None` (the common
    /// case — no repo file discovered, or an explicit `--config` was given),
    /// behaviour is byte-for-byte identical to pre-#2995 (zero regression).
    /// Test: `config_tests.rs::{repo_config_voice_overrides_env,
    /// repo_config_review_template_overrides_env,
    /// explicit_config_path_skips_repo_discovery}`.
    fn from_env_and_file_inner(
        config_path: Option<&std::path::Path>,
        cli_overrides: Option<&RoleCliOverrides>,
        repo_config_path: Option<&std::path::Path>,
        manifest: Option<&RoleManifest>,
    ) -> Self {
        // Try to load the config file; silently fall back to defaults.  Parse
        // it once so both the `[models]` and `[verification]` tables come from
        // the same read.
        let toml_file = load_toml_file(config_path);
        let repo_toml_file = repo_config_path.and_then(|p| load_toml_file(Some(p)));
        let file_models = toml_file.as_ref().map(|f| f.models.clone());
        let file_verification = toml_file.as_ref().map(|f| f.verification.clone());
        let file_context = toml_file.as_ref().map(|f| f.context.clone());
        let file_voice: Option<&voice::VoiceFileConfig> = toml_file.as_ref().map(|f| &f.voice);
        let repo_voice: Option<&voice::VoiceFileConfig> = repo_toml_file.as_ref().map(|f| &f.voice);
        let file_review: Option<&review_template::ReviewFileConfig> =
            toml_file.as_ref().map(|f| &f.review);
        let repo_review: Option<&review_template::ReviewFileConfig> =
            repo_toml_file.as_ref().map(|f| &f.review);
        let file_coverage: Option<&crate::coverage::CoverageFileConfig> =
            toml_file.as_ref().map(|f| &f.coverage);

        let env = RoleEnv::from_env();
        let mut role_models =
            RoleModels::resolve_with_manifest(cli_overrides, manifest, &env, file_models.as_ref());
        // #10757: a whole-file parse failure must not hide a bad `authorized`
        // key from `compare`; a non-blank env list still wins.
        if toml_file.is_none() && role_models.authorized_models.is_empty() {
            role_models.authorized_models_error = config_path.and_then(authorized_key_error);
        }
        let verification = VerificationConfig::from_env_and_file(file_verification.as_ref());
        let context = ContextConfig::from_env_and_file(file_context.as_ref());
        let context_sources = crate::integrations::context::ContextSourcesConfig::from_env_and_file(
            file_context.as_ref().map(|c| &c.sources),
        );

        let dry_run = std::env::var("PR_INTELLIGENCE_DRY_RUN")
            .map(|v| v.to_lowercase() != "false")
            .unwrap_or(true);

        let log_dir = std::env::var("PR_INTELLIGENCE_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::data_dir()
                    .unwrap_or_else(|| PathBuf::from("/tmp"))
                    .join("trusty-review")
                    .join("pr-reviews")
            });

        Self {
            dry_run,
            enabled_repos: std::env::var("PR_INTELLIGENCE_ENABLED_REPOS")
                .unwrap_or_else(|_| "*".to_string()),
            excluded_repos: std::env::var("PR_INTELLIGENCE_EXCLUDED_REPOS").unwrap_or_default(),
            excluded_authors: std::env::var("PR_INTELLIGENCE_EXCLUDED_AUTHORS").unwrap_or_default(),
            log_dir,
            openrouter_api_key: std::env::var(trusty_common::env_vars::ENV_OPENROUTER_API_KEY)
                .unwrap_or_default(),
            fireworks_api_key: std::env::var("FIREWORKS_API_KEY").unwrap_or_default(),
            // #9214 phase C: delete — the HTTP leg's URL; no localhost default.
            search_url: std::env::var(crate::integrations::search_transport::TRUSTY_SEARCH_URL_ENV)
                .unwrap_or_default(),
            analyzer_socket: std::env::var("PR_INTELLIGENCE_ANALYZER_SOCKET")
                .ok()
                .filter(|s| !s.is_empty())
                .map_or_else(default_analyzer_socket, std::path::PathBuf::from),
            search_index: std::env::var("TRUSTY_SEARCH_INDEX")
                .unwrap_or_else(|_| "main".to_string()),
            search_index_explicit: std::env::var("TRUSTY_SEARCH_INDEX").is_ok(),
            role_models,
            // ── GitHub App auth ────────────────────────────────────────────
            github_app_id: std::env::var("GITHUB_APP_ID")
                .ok()
                .filter(|s| !s.is_empty()),
            github_app_private_key: std::env::var("GITHUB_APP_PRIVATE_KEY")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| s.replace("\\n", "\n")), // expand \n-escaped newlines.
            github_token: std::env::var(trusty_common::env_vars::ENV_GITHUB_TOKEN)
                .unwrap_or_default(),
            github_installations: load_github_installations(),
            bot_username: std::env::var("PR_REVIEW_BOT_USERNAME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "trusty-review[bot]".to_string()),
            live_review_requesters: load_live_review_requesters(),
            verification,
            context,
            context_sources,
            voice_package: voice::load_voice_package(repo_voice, file_voice),
            voice_principles: voice::load_voice_principles(repo_voice, file_voice),
            review_template: review_template::load_review_template(
                cli_overrides.and_then(|c| c.review_template.as_deref()),
                repo_review,
                file_review,
            ),
            coverage: crate::coverage::CoveragePolicy::from_env_and_file(file_coverage),
        }
    }

    /// Load config using the default XDG config path.
    ///
    /// Why: the most common call-site pattern; the caller does not need to
    /// resolve the config file path themselves.
    /// What: calls `from_env_and_file` with the default path
    /// `$XDG_CONFIG_HOME/trusty-review/config.toml` (via the `dirs` crate).
    /// Test: `test_config_defaults_no_env` asserts defaults when no env vars
    /// are set.
    pub fn load(cli_overrides: Option<&RoleCliOverrides>) -> Self {
        let default_path = dirs::config_dir().map(|d| d.join("trusty-review").join("config.toml"));
        Self::from_env_and_file(default_path.as_deref(), cli_overrides)
    }

    /// Resolve and cache the best trusty-search index for the current project.
    ///
    /// Why: user-level MCP wiring omits `TRUSTY_SEARCH_INDEX`; the default
    /// `"main"` is wrong for most projects.  This method queries the daemon and
    /// picks the index whose `root_path` best matches the current repo root
    /// (issue #661).  When `TRUSTY_SEARCH_INDEX` is explicitly set, this is a
    /// no-op so explicit configuration always wins.
    /// What: calls `SearchClient::list_indexes` on the configured daemon, runs
    /// `index_resolver::resolve_index_from_list`, and writes the result into
    /// `self.search_index`. #8411: a linked worktree with no index of its own
    /// uses its main checkout's index; with no match at all, and no registered
    /// index named by the current value, `search_index` becomes empty ("no
    /// index"), which the context gate reviews diff-only rather than skipping.
    /// A daemon error leaves `search_index` unchanged. #11545: with no live
    /// match, a parked index covering the checkout is picked; the gate wakes it.
    /// Test: `resolve_index_noop_when_explicit`, `resolve_index_updates_when_unset`,
    /// `checkout_resolver_counts_a_parked_index_as_present`,
    /// `fresh_worktree_reuses_the_main_checkout_index_instead_of_skipping`.
    pub async fn resolve_index(
        &mut self,
        client: &dyn crate::integrations::search_client::SearchClient,
    ) {
        if self.search_index_explicit {
            // Operator set TRUSTY_SEARCH_INDEX explicitly — honour it verbatim.
            return;
        }
        let repo_root = index_resolver::repo_root_from_cwd();
        match client.list_indexes().await {
            Ok(mut indexes) => {
                let mut matched = Self::match_checkout(&indexes, &repo_root);
                if matched.is_none() {
                    // #11545: a parked index is registered, only not resident;
                    // count it as present. The context gate wakes it.
                    let parked = client.list_parked_indexes().await.unwrap_or_else(|e| {
                        warn!("trusty-review: parked index list unreadable: {e}");
                        Vec::new()
                    });
                    matched = Self::match_checkout(&parked, &repo_root);
                    if let Some(id) = &matched {
                        tracing::info!(index = %id, "trusty-review: matched a parked index");
                    }
                    indexes.extend(parked);
                }
                if let Some(id) = matched {
                    tracing::info!(
                        index = %id,
                        repo_root = %repo_root.display(),
                        "trusty-review: auto-derived search index from repo root"
                    );
                    self.search_index = id;
                } else if !indexes.iter().any(|i| i.id == self.search_index) {
                    // #8411: the unregistered "main" default hard-skipped every review.
                    warn!(
                        repo_root = %repo_root.display(),
                        "trusty-review: no search index covers this checkout; reviews run \
                         diff-only. Set TRUSTY_SEARCH_INDEX to pick one."
                    );
                    self.search_index = String::new();
                }
            }
            Err(e) => {
                warn!(
                    "trusty-review: index auto-derive failed (daemon unreachable?): {e}; \
                     using fallback \"main\""
                );
            }
        }
    }

    /// The index covering `repo_root` in `indexes`, else its main checkout's.
    ///
    /// #8411: a fresh worktree has no index; its main checkout's does.
    /// #11545: run on the live list, then on the parked list.
    fn match_checkout(
        indexes: &[crate::integrations::search_client::IndexInfo],
        repo_root: &std::path::Path,
    ) -> Option<String> {
        index_resolver::resolve_index_from_list(indexes, repo_root).or_else(|| {
            let main = index_resolver::main_checkout_root(repo_root)?;
            let id = index_resolver::best_matching_index(indexes, &main)?;
            warn!(
                index = %id,
                main_checkout = %main.display(),
                "trusty-review: worktree has no search index; using its main \
                 checkout's index (#8411)"
            );
            Some(id)
        })
    }

    /// Relax the required-context flags for a `--source-root` diff-only run.
    ///
    /// Why: diff-only should degrade rather than skip, but never against an
    /// operator's explicit `require_search = true` (env or TOML).
    /// What: marks the index explicit, clears `require_analyze`, and sets
    /// `require_search = Some(false)` unless it is already `Some(true)`.
    /// Test: `source_root_diff_only_keeps_explicit_require_search_and_skips`.
    fn relax_required_context_for_diff_only(&mut self) {
        self.search_index_explicit = true;
        self.context.require_analyze = false;
        // #10226: an explicit require_search=true survives, so the gate skips.
        if self.context.require_search != Some(true) {
            self.context.require_search = Some(false);
        }
    }

    /// Resolve the trusty-search index for an explicit `--source-root <dir>`
    /// (issue #2994).
    ///
    /// Why: `resolve_index` (env / CWD auto-derive) cannot point a review at an
    /// arbitrary checkout without first running `trusty-search index <dir>`
    /// out of band. `--source-root` gives an ergonomic, explicit one-off path:
    /// if `dir` already maps to a registered index, use it (same
    /// longest-root-path matching as `resolve_index`, just against an
    /// explicit dir instead of the CWD). If it does not, this method chooses
    /// the SAFE fallback — diff-only review with a clear, actionable notice —
    /// rather than triggering an ephemeral index. An ephemeral/ad-hoc index
    /// was considered (per the #2994 proposal) but rejected for this pass:
    /// it interacts with the #2914 ephemeral-index-leak investigation, and
    /// reliable cleanup is not trivially safe from this crate alone, so
    /// diff-only-with-notice is the shipped default; ephemeral indexing
    /// remains a documented follow-up.
    /// What: canonicalises `dir`, lists indexes on `client`, and matches via
    /// `index_resolver::resolve_source_root`. On a match: sets `search_index`
    /// to the matched id and `search_index_explicit = true` (so `resolve_index`
    /// becomes a no-op and this choice is never clobbered by CWD auto-derive),
    /// returning `SourceRootOutcome::Matched`. On no match, or when the daemon
    /// is unreachable: sets `search_index_explicit = true` AND clears
    /// `context.require_analyze` and an unset/false `context.require_search`
    /// so the required-context gate (`pipeline::context_gate::preflight_context`)
    /// degrades instead of skipping; an explicit `require_search = Some(true)`
    /// is kept, so that run ends `Skip` (#10226). Returns
    /// `SourceRootOutcome::DiffOnly` with a notice the caller must surface
    /// (stderr/log) and use to swap BOTH `deps.search` for a `NullSearchClient`
    /// AND `deps.analyze` for a `NullAnalyzeClient` — relaxing the `require_*`
    /// flags alone is not sufficient because a healthy daemon would otherwise
    /// silently be queried against whatever index `search_index` still holds.
    /// Test: `source_root_matches_registered_index`,
    /// `source_root_no_match_forces_diff_only`,
    /// `source_root_daemon_unreachable_forces_diff_only`,
    /// `source_root_no_match_also_disables_require_analyze`,
    /// `source_root_daemon_unreachable_also_disables_require_analyze`,
    /// `source_root_diff_only_keeps_explicit_require_search_and_skips`.
    pub async fn resolve_source_root(
        &mut self,
        client: &dyn crate::integrations::search_client::SearchClient,
        dir: &std::path::Path,
    ) -> SourceRootOutcome {
        let canonical = index_resolver::canonical_source_root(dir);
        let indexes = match client.list_indexes().await {
            Ok(indexes) => indexes,
            Err(e) => {
                self.relax_required_context_for_diff_only();
                let notice = format!(
                    "--source-root {}: trusty-search unreachable while resolving an index \
                     ({e}) — proceeding in diff-only mode (no code-context retrieval)",
                    canonical.display()
                );
                warn!("{notice}");
                return SourceRootOutcome::DiffOnly(notice);
            }
        };

        match index_resolver::resolve_source_root(&indexes, &canonical) {
            SourceRootResolution::Matched(id) => {
                tracing::info!(
                    index = %id,
                    source_root = %canonical.display(),
                    "trusty-review: --source-root resolved to a registered index"
                );
                self.search_index = id.clone();
                self.search_index_explicit = true;
                SourceRootOutcome::Matched(id)
            }
            SourceRootResolution::NoIndex => {
                self.relax_required_context_for_diff_only();
                let notice = format!(
                    "--source-root {} has no registered trusty-search index — proceeding in \
                     diff-only mode (no code-context retrieval). Run `trusty-search index {}` \
                     to enable full context, or omit --source-root to use the \
                     auto-derived/TRUSTY_SEARCH_INDEX index.",
                    canonical.display(),
                    canonical.display()
                );
                warn!("{notice}");
                SourceRootOutcome::DiffOnly(notice)
            }
        }
    }
}

/// Neutral env var carrying the installation id of the default org.
const DEFAULT_ORG_ID_ENV: &str = "GITHUB_INSTALLATION_ID_DEFAULT_ORG";
/// Env var naming the org (repo owner) that `DEFAULT_ORG_ID_ENV` belongs to.
const DEFAULT_ORG_NAME_ENV: &str = "GITHUB_INSTALLATION_DEFAULT_ORG";
/// Deprecated env var and the org name it implied, kept so an operator who
/// still sets it resolves the same installation id.
const DEPRECATED_DEFAULT_ORG: (&str, &str) =
    ("GITHUB_INSTALLATION_ID_DUETTORESEARCH", "duettoresearch");

/// Load GitHub installation IDs from env vars.
///
/// Why: the bot may be installed in multiple GitHub orgs; each org has its own
/// installation ID.  This helper collects all known installation env vars into
/// a uniform `Vec<(org_name, installation_id)>` list.
/// What: delegates to [`installations_from`] with the process environment.
/// Test: `installations_new_default_org_vars`,
/// `installations_deprecated_var_still_resolves`; env wiring is covered by
/// `load_github_installations_parses_known_orgs`.
fn load_github_installations() -> Vec<(String, u64)> {
    installations_from(|name| std::env::var(name).ok())
}

/// Pure core of [`load_github_installations`], reading through `get`.
///
/// Why: a lookup closure keeps the logic testable without mutating process env.
/// What: reads `GITHUB_INSTALLATION_ID_HOTSTATS` (org `hotstats`) and the
/// default org: `GITHUB_INSTALLATION_ID_DEFAULT_ORG` with the org named by
/// `GITHUB_INSTALLATION_DEFAULT_ORG` (lowercased).  When the neutral id is
/// unset, the deprecated per-org variable is read instead, with a
/// `tracing::warn!` naming the replacement.  Invalid or empty values are
/// skipped.
/// Test: `installations_new_default_org_vars`,
/// `installations_deprecated_var_still_resolves`,
/// `installations_new_var_wins_over_deprecated`.
fn installations_from(get: impl Fn(&str) -> Option<String>) -> Vec<(String, u64)> {
    let parse = |name: &str| get(name).and_then(|v| v.trim().parse::<u64>().ok());
    let mut installations = Vec::new();

    if let Some(id) = parse(DEFAULT_ORG_ID_ENV) {
        match get(DEFAULT_ORG_NAME_ENV)
            .map(|n| n.trim().to_lowercase())
            .filter(|n| !n.is_empty())
        {
            Some(org) => installations.push((org, id)),
            None => {
                warn!("{DEFAULT_ORG_ID_ENV} is set but {DEFAULT_ORG_NAME_ENV} is not; ignoring")
            }
        }
    } else {
        let (old_var, old_org) = DEPRECATED_DEFAULT_ORG;
        if let Some(id) = parse(old_var) {
            warn!(
                "{old_var} is deprecated; set {DEFAULT_ORG_ID_ENV} and {DEFAULT_ORG_NAME_ENV} instead"
            );
            installations.push((old_org.to_string(), id));
        }
    }

    if let Some(id) = parse("GITHUB_INSTALLATION_ID_HOTSTATS") {
        installations.push(("hotstats".to_string(), id));
    }
    installations
}

/// Load the live-review-requester allowlist from the environment.
///
/// Why: REV-703 lets specific reviewer logins (beyond the bot itself) force a
/// live review; this parses that allowlist from a comma-separated env var.
/// What: reads `PR_INTELLIGENCE_LIVE_REVIEW_REQUESTERS`, splits on commas,
/// trims, lowercases (logins are compared case-insensitively), and drops empty
/// entries.  Absent var → empty list.
/// Test: covered by `live_review_requesters_parses_csv`.
fn load_live_review_requesters() -> Vec<String> {
    std::env::var("PR_INTELLIGENCE_LIVE_REVIEW_REQUESTERS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Try to parse the whole TOML config file; return `None` on any error
/// (fail-open per spec REV-511).
///
/// Why: config-file absence or parse errors must never block a review.  Parsing
/// once and returning the whole `TomlFile` lets the caller pull both the
/// `[models]` and `[verification]` tables from a single read instead of opening
/// the file twice.
/// What: reads the file as a string and deserialises as `TomlFile`.  Any I/O or
/// TOML error logs a warning and returns `None`.
/// Test: covered indirectly by `ReviewConfig` unit tests.
fn load_toml_file(path: Option<&std::path::Path>) -> Option<TomlFile> {
    let path = path?;
    match std::fs::read_to_string(path) {
        Err(_) => None,
        Ok(s) => match toml::from_str::<TomlFile>(&s) {
            Ok(f) => Some(f),
            Err(e) => {
                warn!(?path, "failed to parse config file: {e}");
                None
            }
        },
    }
}

/// Report a present-but-unparseable `[models] authorized` key (#10757).
///
/// Why: `load_toml_file` fails open on any parse error, which left
/// `authorized_models` empty and let `compare` run the built-in set.
/// What: re-reads `path`. When it parses as TOML, returns an error only if
/// `models.authorized` exists and is not a list of strings, or is a valid list
/// in a file the typed `TomlFile` parse rejects. When the file is
/// not valid TOML at all, returns an error if any line declares `authorized`.
/// Otherwise `None` (absent key, unreadable file).
/// Test: `config_tests::compare_refuses_malformed_authorized_key`,
/// `config_tests::compare_refuses_valid_authorized_in_unparseable_file`.
fn authorized_key_error(path: &std::path::Path) -> Option<role_models::AuthorizedModelsError> {
    let text = std::fs::read_to_string(path).ok()?;
    let error = |reason: String| role_models::AuthorizedModelsError {
        path: path.display().to_string(),
        reason,
    };
    match toml::from_str::<toml::Table>(&text) {
        Ok(table) => {
            let value = table.get("models")?.get("authorized")?.clone();
            match value.try_into::<Vec<String>>() {
                Err(e) => Some(error(e.to_string())),
                // #10757: a valid list the typed whole-file parse rejected is unread.
                Ok(_) => toml::from_str::<TomlFile>(&text)
                    .err()
                    .map(|e| error(e.to_string())),
            }
        }
        Err(e) => text
            .lines()
            .any(|l| l.trim_start().starts_with("authorized"))
            .then(|| error(e.to_string())),
    }
}

/// Decide whether repo-scoped `.trusty-review.toml` discovery should run.
///
/// Why: split out as a pure, CWD-independent gate so "an explicit `--config`
/// path always skips repo discovery" (issue #2995's stated precedence, CLI
/// `--config` > repo file) is unit-testable without touching the real process
/// CWD — `config_path.is_some()` short-circuits before any filesystem I/O.
/// What: returns `None` immediately when `config_path` is `Some` (explicit
/// config always wins); otherwise delegates to
/// `repo_config::find_repo_config_path` (real CWD discovery).
/// Test: `explicit_config_path_skips_repo_discovery` in `config_tests.rs`.
fn resolve_repo_config_path(config_path: Option<&std::path::Path>) -> Option<PathBuf> {
    if config_path.is_some() {
        return None;
    }
    repo_config::find_repo_config_path()
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "config_resolve_index_tests.rs"]
mod resolve_index_tests;
