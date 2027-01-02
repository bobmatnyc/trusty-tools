//! User-facing configuration for the trusty-mpm framework.
//!
//! Why: trusty-mpm had no persistent configuration — every setting was either
//! hard-coded or supplied via environment variable, giving users no canonical
//! way to express preferences like "use haiku for the engineer agent". This
//! module canonicalizes `~/.trusty-mpm/config.toml` as the configuration file
//! and provides a typed loader with graceful fallback (absent file → defaults;
//! malformed file → logged warning + defaults).
//! What: [`MpmConfig`] is the top-level deserialization target for
//! `~/.trusty-mpm/config.toml`; [`MpmConfig::load`] reads and parses it.
//! [`resolve_agent_model`] implements the four-level model precedence used by
//! the session-launch path for issue #390.
//! Test: `config_absent_yields_defaults`, `config_valid_parsed`,
//! `config_malformed_falls_back`, `model_resolution_precedence`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::sm::config::SessionManagerConfig;

// ──────────────────────────────────────────────
// Top-level config sections
// ──────────────────────────────────────────────

/// `[agents]` section — agent discovery sources.
///
/// Why: the framework can pull agents from multiple locations (bundled assets,
/// a user-local directory, an optional registry); this section controls which
/// are active.
/// What: a list of source labels. Recognised values: `"bundled"`, `"user"`,
/// `"registry"`. Unknown values are ignored.
/// Test: `config_valid_parsed` checks the parsed sources list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AgentsConfig {
    /// Ordered list of agent sources to consult.
    ///
    /// Typical default: `["bundled", "user"]`.
    #[serde(default)]
    pub sources: Vec<String>,
}

/// Per-tier model aliases under `[models]`.
///
/// Why: users want to write `tier = "haiku"` in their config rather than a
/// full model id like `claude-haiku-4-5`; the tier table maps short names to
/// the canonical ids used at launch time.
/// What: an optional string for each Claude model family; `None` means "use
/// the framework default for that tier".
/// Test: `config_valid_parsed` checks alias resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TierAliases {
    /// Full model id (or alias) for the Haiku family.
    pub haiku: Option<String>,
    /// Full model id (or alias) for the Sonnet family.
    pub sonnet: Option<String>,
    /// Full model id (or alias) for the Opus family.
    pub opus: Option<String>,
    /// Full model id for the Fable family. #11353: only PM, engineer and
    /// research roles may resolve to it; see [`fable_allowed_for`].
    #[serde(default)]
    pub fable: Option<String>,
}

/// `[models]` section — model selection and tier aliases.
///
/// Why: the framework needs a place to record which model to use per agent
/// (for issue #390) and what the user considers the canonical full id for each
/// tier alias.
/// What: `agents` maps agent names to a model id or tier alias; `tiers`
/// provides the alias → id expansion table; `default` is the fallback when
/// neither the agent override nor the frontmatter supplies a model.
/// Test: `config_valid_parsed`, `model_resolution_precedence`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ModelsConfig {
    /// Per-agent model overrides.
    ///
    /// Key: agent name (e.g. `"engineer"`, `"rust-engineer"`).
    /// Value: model id or tier alias (`"haiku"`, `"sonnet"`, `"opus"`,
    /// `"claude-sonnet-5-5"`, …).
    #[serde(default)]
    pub agents: HashMap<String, String>,

    /// Tier alias → canonical model id expansion table.
    ///
    /// Allows users to pin `haiku = "claude-haiku-4-5"` so short aliases in
    /// `agents.*` resolve to a specific model version.
    #[serde(default)]
    pub tiers: TierAliases,

    /// Default model used when no per-agent override or frontmatter model applies.
    pub default: Option<String>,
}

/// `[skills]` section — skill source configuration.
///
/// Why: forward-compatible placeholder so users can add skill-related config
/// in `config.toml` without breaking the loader.
/// What: currently a no-op struct; future versions will add `sources` and
/// per-skill toggles.
/// Test: `config_valid_parsed` confirms the section deserializes cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SkillsConfig {
    /// Ordered list of skill sources (e.g. `["bundled", "user"]`).
    // #10184: a `[skills.sources.<name>]` git-source table shares this key.
    #[serde(
        default,
        deserialize_with = "crate::core::skill_sources::list_or_table"
    )]
    pub sources: Vec<String>,
}

/// `[manifest]` section — harness-manifest catalog source (HR-2 / DOC-17).
///
/// Why: HR-2 sources the catalog-layer harness manifest from a configurable
/// claude-mpm checkout. The repo/ref/TTL are already controllable via the
/// `TRUSTY_MPM_CATALOG_REPO` / `_REF` / `_TTL_HOURS` env vars
/// (`crate::content::CatalogSync`); this section gives operators a persistent,
/// file-based way to express the same choice (e.g. point at a user fork) without
/// exporting env vars on every launch. It is read by the catalog-sync
/// construction path; absent values fall back to the env vars, then the
/// compiled-in defaults.
/// What: an optional catalog repo URL, git ref, and TTL (hours). All `None` by
/// default, so an absent section changes nothing.
/// Test: `config_manifest_section_parses`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ManifestConfig {
    /// Catalog repo URL (overrides `TRUSTY_MPM_CATALOG_REPO`'s default).
    pub repo: Option<String>,
    /// Catalog git ref (overrides `TRUSTY_MPM_CATALOG_REF`'s default).
    pub git_ref: Option<String>,
    /// Catalog cache TTL in hours (overrides `TRUSTY_MPM_CATALOG_TTL_HOURS`).
    pub ttl_hours: Option<u64>,
}

/// `[idle_auto_stop]` section — opt-in idle auto-suspend feature (#1816).
///
/// Why: long-lived idle sessions consume Claude Max rate-limit slots and cloud
/// costs without doing useful work. This section lets operators enable a
/// background reaper that automatically stops idle sessions (keeping workspaces
/// intact and resumable) and decommissions done sessions.
/// What: boolean `enabled` flag (default `false`, zero-change), a `dry_run`
/// report-only gate (default `true` — mirrors trusty-search's auto-prune
/// convention, #1782/#1783: even after you enable the loop it only LOGS the
/// stop/decommission it *would* perform until you opt in by setting
/// `dry_run = false`), poll interval, and consecutive-hit thresholds for the
/// stop and decommission decisions.
/// Test: `config_idle_auto_stop_defaults`, `config_idle_auto_stop_section_parses`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleAutoStopConfig {
    /// Whether the idle auto-stop background loop is active.
    ///
    /// `false` (default) → feature is OFF, zero behavior change.
    /// `true` → background loop polls sessions and classifies idle ones.
    #[serde(default)]
    pub enabled: bool,

    /// Report-only (dry-run) gate — the second, teardown-safe opt-in.
    ///
    /// `true` (default) → when the loop is enabled it only LOGS the
    /// `stop`/`decommission` it *would* perform; no session is ever torn down.
    /// `false` → the loop actually stops idle sessions and decommissions done
    /// ones. This mirrors trusty-search's auto-prune "report-only by default,
    /// opt-in to actually act" convention (#1782): enabling the feature and
    /// enacting destructive teardown are two separate, deliberate steps so an
    /// operator can watch the classifier's decisions for a few cycles before
    /// letting it reap real sessions (#1783).
    #[serde(default = "IdleAutoStopConfig::default_dry_run")]
    pub dry_run: bool,

    /// How often (in seconds) to poll Active sessions and classify them.
    ///
    /// Default: 300 s (5 min). At `idle_consecutive_threshold = 3` this means
    /// sessions are stopped after ~15 min of continuous idleness.
    #[serde(default = "IdleAutoStopConfig::default_poll_interval_secs")]
    pub poll_interval_secs: u64,

    /// Number of consecutive `Idle` verdicts before a session is stopped.
    ///
    /// Default: 3 (at 5-min poll interval → ~15 min of continuous idleness).
    /// Reset to 0 whenever the verdict is NOT `Idle`.
    #[serde(default = "IdleAutoStopConfig::default_idle_consecutive_threshold")]
    pub idle_consecutive_threshold: u32,

    /// Number of consecutive `Done` verdicts before a session is decommissioned.
    ///
    /// Default: 1 (decommission on the first confirmed `Done` verdict).
    #[serde(default = "IdleAutoStopConfig::default_done_consecutive_threshold")]
    pub done_consecutive_threshold: u32,
}

impl IdleAutoStopConfig {
    fn default_dry_run() -> bool {
        true
    }
    fn default_poll_interval_secs() -> u64 {
        300
    }
    fn default_idle_consecutive_threshold() -> u32 {
        3
    }
    fn default_done_consecutive_threshold() -> u32 {
        1
    }
}

impl Default for IdleAutoStopConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dry_run: Self::default_dry_run(),
            poll_interval_secs: Self::default_poll_interval_secs(),
            idle_consecutive_threshold: Self::default_idle_consecutive_threshold(),
            done_consecutive_threshold: Self::default_done_consecutive_threshold(),
        }
    }
}

/// `[catchup]` section — incremental catch-up runtime (DOC-28 / #1762).
///
/// Why: the catch-up runtime is opt-in and its behaviour (which sources to
/// query, how many items to surface) should be configurable without editing
/// code. This section provides a persistent, file-based alternative to env vars.
/// What: boolean and numeric fields controlling the three catch-up sources
/// (paused sessions, git commits, palace drawers) and the item limits for each.
/// `auto` enables automatic injection of the catch-up digest when a new
/// native `tm` session starts.
/// Test: `config_catchup_defaults_parse`, `config_catchup_section_parses`.
///
// CUTOVER BRIDGE — remove post-migration (#1762)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchupConfig {
    /// Whether to automatically inject the catch-up digest on session start.
    ///
    /// `true` → catch-up is generated and appended as seed context when a new
    /// `tm session start` is executed. `false` → only the manual
    /// `tm session catchup` command triggers a digest.
    pub auto: bool,
    /// Whether to include git commit history in the digest.
    pub include_git: bool,
    /// Whether to include palace drawer inspection in the digest.
    pub include_palace: bool,
    /// Maximum number of recent git commits to surface.
    pub git_limit: usize,
    /// Maximum number of recent palace drawers to surface.
    pub drawer_limit: usize,
}

impl Default for CatchupConfig {
    fn default() -> Self {
        Self {
            auto: true,
            include_git: true,
            include_palace: true,
            git_limit: 50,
            drawer_limit: 15,
        }
    }
}

/// `[pm]` section — PM-layer toggles.
///
/// Why: the circuit-breaker and other PM-layer features need user-facing
/// on/off knobs; this section provides them without requiring env-var
/// spelunking.
/// What: boolean toggles for the PM-layer features. Defaults leave all
/// features at their compiled-in settings.
/// Test: `config_valid_parsed` checks circuit-breaker toggle parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PmConfig {
    /// Enable or disable the agent circuit breaker.
    ///
    /// `None` → use the compiled-in default (enabled). `Some(false)` disables
    /// it globally (not recommended for production).
    pub circuit_breaker: Option<bool>,

    /// Ask every composed prompt for a `## Prompt feedback` addendum (#7688).
    ///
    /// Why: this is the HOST default for a feature a project overrides. It sits
    /// beside `circuit_breaker` because both are PM-layer toggles with the same
    /// `Option<bool>` shape, and reusing the section means no new parse surface.
    /// What: `None` (the default) or `Some(false)` → nothing is injected on
    /// either side and every deployed byte is what it was before #7688.
    /// `Some(true)` → on for every project that does not set the key itself.
    /// `<project>/.trusty-mpm.toml`'s own `prompt_self_improvement` outranks
    /// this either way; see
    /// [`crate::core::prompt_self_improvement::enabled_for`].
    /// Test: `config_prompt_self_improvement_defaults_to_none`,
    /// `config_prompt_self_improvement_parses`.
    pub prompt_self_improvement: Option<bool>,

    /// #12897: what a relay or PM dispatch with no `Task: <id>` gets.
    ///
    /// `refuse` (the compiled default since #13308) refuses it; `warn`, an
    /// explicit opt-out for one release, delivers it with a warning. See [`crate::core::task_ref::TaskRefMode`]. The task-id
    /// checks read the key through `task_ref::resolve_mode`, not this field.
    #[serde(default)]
    pub task_ref_mode: crate::core::task_ref::TaskRefMode,
}

/// `[hooks]` section — per-hook opt-outs for the project-tier hook block
/// [`crate::core::session_launch`] writes at every session launch.
///
/// Why (#5034): the `UserPromptSubmit` → `trusty-memory prompt-context` hook
/// injects a measured ~1,211 tokens (median 1,252, range 693–1,438) into EVERY
/// prompt — roughly 24,000 tokens across a 20-turn session, recurring. Issue
/// #4904 measured the precision of that spend at 0 clean matches out of 17
/// curated facts across 1,114 real firings, so an operator may reasonably want
/// it off until relevance improves. Hand-editing `.claude/settings.json` cannot
/// achieve that: the launch writer re-adds its own entries on every launch.
/// This section is the supported off switch.
/// What: boolean toggles, all defaulting to `true`, so an absent `[hooks]`
/// section (and an absent key within a present section) leaves the shipped
/// hook block exactly as it was.
/// Test: `config_hooks_defaults_to_enabled`, `config_hooks_prompt_context_off`,
/// `config_absent_yields_defaults`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksConfig {
    /// Write the `UserPromptSubmit` → `trusty-memory prompt-context` hook.
    ///
    /// `true` (default) → unchanged behavior. `false` → the entry is omitted
    /// from the project-tier `.claude/settings.json`, and any entry a previous
    /// launch wrote there is stripped. Every other hook — `SessionStart`, the
    /// PM guard, and the seven-event lifecycle triad — is unaffected either way.
    pub prompt_context: bool,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            prompt_context: true,
        }
    }
}

/// `[pm_guard]` section — the off switch for the `tm hook --pm-guard` entry.
///
/// Why (#9018, owner ruling 307): the operator ruled the PM guard off
/// fleet-wide. No runtime bypass reaches it — the hard floors run before both
/// bypass env vars (#8878) — and hand-stripping the entry from
/// `.claude/settings.json` is undone by the next launch, which rewrites it.
/// What: one boolean, default `true`. `false` makes every project-hook writer
/// omit the `<tm> hook --pm-guard` `PreToolUse` entry and strip one a prior
/// launch wrote, leaving every other managed hook as it was. #14510: `false`
/// also makes `tm hook --egress-guard` refuse the kill of the shared tmux
/// server and of all its other sessions (`kill-session -a`), the one pm-guard
/// rule that stays. A missing key, a
/// missing section and an unreadable or malformed file all mean `true`, so a
/// broken config fails closed to guarded. A running Claude Code session keeps
/// the hooks it loaded at startup; the change applies at its next launch.
/// Test: `config_pm_guard_defaults_to_enabled`,
/// `config_pm_guard_can_be_disabled`,
/// `config_pm_guard_malformed_file_stays_enabled`,
/// `config_pm_guard_operator_checkout_lists` (#8524, #7905).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PmGuardConfig {
    /// Write the `hook --pm-guard` `PreToolUse` entry at every launch.
    pub enabled: bool,
    /// Cron-host runtime checkouts updated in place (#8524). In these, and
    /// only these, a lone `git reset --keep [<rev>]` is allowed when the
    /// tracked content already equals `<rev>`. Default empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runtime_checkouts: Vec<PathBuf>,
    /// Documents repositories whose main checkout may write and commit any
    /// path, source extensions included (#7905). Default empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub documents_repos: Vec<PathBuf>,
    /// #13183: `[pm_guard.rules] <key> = false` switches one rule key's checks
    /// off; keys are declared on `guard_policy` entries (`rule_keys`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub rules: std::collections::BTreeMap<String, bool>,
}

impl Default for PmGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            runtime_checkouts: Vec::new(),
            documents_repos: Vec::new(),
            rules: Default::default(),
        }
    }
}

/// `[session_refs]` section — the ADR-0062 session-history ref publisher.
///
/// Why (#7830): a pause now appends to
/// `refs/tm/sessions/<user-id>/<session-key>` and lease-pushes it to `origin`.
/// That is a network write on the PM's pause path, against a remote an operator
/// may not want machine data on, so it needs one supported off switch — the
/// same shape [`HooksConfig`] uses. Defaulting to `true` is what makes the ADR's
/// ruling the behaviour without every host editing a config file.
/// What: one boolean. `false` makes both the pause publisher and the catch-up
/// hydrator no-ops, including the `remote.origin.fetch` refspec registration, so
/// the on-disk and on-config state is byte-identical to pre-ADR-0062 behaviour.
/// Test: `config_session_refs_defaults_to_enabled`,
/// `config_session_refs_can_be_disabled`,
/// `core::session_ref_publish::tests::a_disabled_section_publishes_nothing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionRefsConfig {
    /// Publish each pause to its session ref and hydrate from refs on catch-up.
    pub enabled: bool,
}

impl Default for SessionRefsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Default `[manager] digest_prompt_budget_tokens` (#13624).
pub const DEFAULT_DIGEST_PROMPT_BUDGET_TOKENS: usize = 32_000;

/// `[manager]` — portfolio manager (`tm manager`) knobs (#13624).
///
/// Why: the digest sent the whole portfolio snapshot to the model with no size
/// cap, so a large portfolio could exceed the model's context.
/// What: `digest_prompt_budget_tokens` caps the digest prompt, estimated at
/// 2.85 bytes per token; absent → [`DEFAULT_DIGEST_PROMPT_BUDGET_TOKENS`]. At
/// call time it is clamped, with a warning, to the digest model's context
/// window minus the reply's `max_tokens` (#13738).
/// Test: `config_manager_digest_budget_defaults_and_parses`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManagerConfig {
    /// Token budget for the digest prompt (system + user message).
    pub digest_prompt_budget_tokens: usize,
}

impl Default for ManagerConfig {
    fn default() -> Self {
        Self {
            digest_prompt_budget_tokens: DEFAULT_DIGEST_PROMPT_BUDGET_TOKENS,
        }
    }
}

// ──────────────────────────────────────────────
// Root config
// ──────────────────────────────────────────────

/// The full contents of `~/.trusty-mpm/config.toml`.
///
/// Why: a single top-level struct makes `toml::from_str` the only parsing
/// call; every section has a `Default` impl so absent sections yield
/// sensible values without errors.
/// What: five optional sections (`[agents]`, `[models]`, `[skills]`,
/// `[pm]`, `[session_manager]`); absent sections produce their `Default`.
/// The `[session_manager]` section (DOC-14 spec §10) defaults to disabled, so
/// its mere presence in the struct never changes runtime behavior.
/// Test: `config_absent_yields_defaults`, `config_valid_parsed`,
/// `config_malformed_falls_back`, `config_session_manager_*`.
///
/// Note: `Eq` is intentionally NOT derived — [`SessionManagerConfig`] carries a
/// floating-point `temperature`, and `f32` is not `Eq`. `PartialEq` is retained
/// for the equality assertions in tests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
// #4837: one container-level `default` replaces the twelve identical
// per-field attributes this struct used to carry — same semantics (the
// derived `Default` is field-wise), and it keeps `config.rs` under the
// 500-SLOC production cap as new sections are added.
#[serde(default)]
pub struct MpmConfig {
    /// `[agents]` — agent discovery sources.
    pub agents: AgentsConfig,

    /// `[models]` — per-agent and tier model configuration.
    pub models: ModelsConfig,

    /// `[skills]` — skill source configuration.
    pub skills: SkillsConfig,

    /// `[manifest]` — harness-manifest catalog source (HR-2 / DOC-17).
    pub manifest: ManifestConfig,

    /// `[pm]` — PM-layer feature toggles.
    pub pm: PmConfig,

    /// `[hooks]` — per-hook opt-outs for the project-tier hook block (#5034).
    ///
    /// Absent section → every hook enabled, byte-identical to the pre-#5034
    /// write. Set `prompt_context = false` to suppress the per-prompt
    /// `trusty-memory prompt-context` injection.
    pub hooks: HooksConfig,

    /// `[pm_guard]` — the off switch for the `tm hook --pm-guard` entry (#9018).
    ///
    /// Absent section → `enabled = true`, the entry is written as before.
    pub pm_guard: PmGuardConfig,

    /// `[presence]` — device-approval request TTL (#8878 PR2b-1a).
    pub presence: crate::core::presence_config::PresenceConfig,

    /// `[session_manager]` — Session Manager agent config (DOC-14 §10).
    ///
    /// Defaults to `enabled = false`; absent or partial sections parse to spec
    /// defaults and leave the legacy overseer path untouched.
    pub session_manager: SessionManagerConfig,

    /// `[control_plane]` — SESSCTL auth + cost guardrails (SPEC-SESSCTL-01 §9,
    /// WI-5 #1596).
    ///
    /// Absent or partial section → spec defaults (concurrency cap 5, launch
    /// stagger 2000 ms, auth timeout 30 s, LLM classifier off). The daemon
    /// injects this into the control-plane `SessionRegistry`.
    pub control_plane: crate::control::config::ControlPlaneConfig,

    /// `[style]` — active output-style selection (HR-4 / DOC-17).
    ///
    /// Absent section → professional default (`trusty-mpm`). See
    /// [`crate::core::output_style::StyleConfig`].
    pub style: crate::core::output_style::StyleConfig,

    /// `[catchup]` — incremental catch-up runtime (DOC-28 / #1762).
    ///
    /// Absent section → all defaults (auto-inject on, all sources enabled,
    /// git_limit=50, drawer_limit=15). Present only during the migration
    /// window.
    // CUTOVER BRIDGE — remove post-migration (#1762)
    pub catchup: CatchupConfig,

    /// `[idle_auto_stop]` — opt-in idle auto-suspend feature (#1816).
    ///
    /// Absent section → `enabled = false` (feature OFF, zero behavior change).
    /// Set `enabled = true` to activate the background idle-reaper loop.
    pub idle_auto_stop: IdleAutoStopConfig,

    /// `[idle_nudge]` — opt-in auto-nudge for idle-parked sessions (#2621).
    ///
    /// Absent section → `enabled = false` (feature OFF, zero behavior change).
    /// Set `enabled = true` to let the daemon nudge parked managed sessions. The
    /// section type lives in [`crate::core::idle_nudge`] alongside the pure
    /// decision logic and ledger it configures.
    pub idle_nudge: crate::core::idle_nudge::IdleNudgeConfig,

    /// `[agent_cost]` — per-subagent context ceiling (#4837).
    ///
    /// Absent section → WARN-ONLY: warn at 250k, no hard stop (`max_tokens =
    /// 0`). The stop is opt-in because the measured transcript distribution
    /// (p50 136k / p90 268k / p95 323k, 3.0% at or above 400k) puts a 400k
    /// ceiling only ~1.24x above p95 — it would deny roughly one dispatch in
    /// 33. Set `max_tokens` to enable it; set `enabled = false` to silence the
    /// warning too. The section type lives in [`crate::core::agent_cost`]
    /// alongside the pure policy it configures.
    pub agent_cost: crate::core::agent_cost::AgentCostConfig,

    /// `[builders]` — machine-wide concurrent-builder cap (#6892).
    ///
    /// Absent section → the cap derived from this host's `MemoryTier`
    /// (Degraded 1, Medium 2, Large 3, XLarge 4). Set `max_concurrent` to
    /// override it. The section type and the ONE host-root resolution site live
    /// in [`crate::core::builders`]; this is deliberately reachable only through
    /// [`Self::load_default`] — see that module's doc for why no project layer
    /// may raise a cap that protects the machine every project shares.
    pub builders: crate::core::builders::BuildersConfig,

    /// `[session_refs]` — ADR-0062 session-history refs (#7830).
    ///
    /// Absent section → `enabled = true`: every pause appends to its own
    /// `refs/tm/sessions/**` ref and lease-pushes it. Set `enabled = false` to
    /// restore the pre-ADR-0062 behaviour exactly.
    pub session_refs: SessionRefsConfig,

    /// `[manager]` — portfolio manager knobs (#13624). Absent → defaults.
    pub manager: ManagerConfig,

    /// `[architect]` — projects allowed to run the Architect profile (#8453).
    ///
    /// Absent section → no project may. Read it through
    /// [`Self::architect_grant`], never directly: the grant may still sit in
    /// the legacy `[supervisor]` table (D07, #9755).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architect: Option<crate::core::session_profile::ArchitectConfig>,

    /// `[supervisor]` — the pre-D07 name of `[architect]` (#9755, Q7).
    ///
    /// A separate field, not a serde alias: an alias makes a file with both
    /// tables a duplicate-field error, and [`Self::load`] answers that by
    /// resetting the whole config to defaults.
    // DEPRECATED(D07): see `core::architect_compat`.
    #[serde(rename = "supervisor", skip_serializing_if = "Option::is_none")]
    pub legacy_supervisor: Option<crate::core::session_profile::ArchitectConfig>,

    /// `[notification_hook]` — opt-in `Notification` hook and push target (#8392).
    ///
    /// Absent section → off, no target. See
    /// [`crate::core::standalone::hooks::notification::NotificationHookConfig`].
    pub notification_hook: crate::core::standalone::hooks::notification::NotificationHookConfig,
}

// ──────────────────────────────────────────────
// Loader
// ──────────────────────────────────────────────

impl MpmConfig {
    /// The operator's Architect grant: `[architect]`, else the legacy
    /// `[supervisor]`, else the empty grant.
    ///
    /// Why: the one reader every grant check goes through, so no reader can
    /// miss the legacy table and silently demote the Architect to PM (D07,
    /// #9755). `[architect]` wins whole when both exist (Q7); doctor warns.
    /// Test: `legacy_supervisor_table_still_grants_architect`,
    /// `both_architect_tables_keep_architect_and_the_rest_of_the_config`.
    pub fn architect_grant(&self) -> &crate::core::session_profile::ArchitectConfig {
        static EMPTY: std::sync::LazyLock<crate::core::session_profile::ArchitectConfig> =
            std::sync::LazyLock::new(Default::default);
        // DEPRECATED(D07): the legacy arm.
        self.architect
            .as_ref()
            .or(self.legacy_supervisor.as_ref())
            .unwrap_or(&EMPTY)
    }

    /// Whether the file carries both `[architect]` and the legacy
    /// `[supervisor]`; the legacy table is then ignored.
    ///
    /// Test: `both_architect_tables_warn`.
    pub fn has_both_architect_tables(&self) -> bool {
        self.architect.is_some() && self.legacy_supervisor.is_some()
    }

    /// Load the user config from `~/.trusty-mpm/config.toml`.
    ///
    /// Why: every daemon and CLI path that cares about user preferences calls
    /// this exactly once at startup so configuration is always available via
    /// [`DaemonState`](crate::daemon::state::DaemonState) or a passed-in
    /// reference.
    /// What: reads `<root>/config.toml`; a missing file silently returns
    /// [`MpmConfig::default`]; a malformed file logs a warning at `tracing::warn`
    /// level and returns [`MpmConfig::default`] so startup is never aborted by
    /// a bad config.
    /// Test: `config_absent_yields_defaults`, `config_valid_parsed`,
    /// `config_malformed_falls_back`.
    pub fn load(root: &Path) -> Self {
        let path = root.join("config.toml");
        match std::fs::read_to_string(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Absent config is the expected state on a fresh install.
                tracing::debug!("no config.toml found at {}; using defaults", path.display());
                Self::default()
            }
            Err(err) => {
                tracing::warn!(
                    "could not read config.toml at {}: {err}; using defaults",
                    path.display()
                );
                Self::default()
            }
            Ok(raw) => match toml::from_str::<Self>(&raw) {
                Ok(cfg) => {
                    tracing::debug!("loaded config from {}", path.display());
                    // #5207: this parse is deliberately LENIENT (see
                    // `core::config_keys` for why `deny_unknown_fields` here
                    // would be a regression), so a typo'd key is dropped. Report
                    // it instead of dropping it in silence.
                    if let Some(doc) = crate::core::config_keys::toml_document(&raw) {
                        crate::core::config_keys::report_unknown_keys(
                            &path.display().to_string(),
                            &doc,
                            &cfg,
                        );
                    }
                    cfg
                }
                Err(err) => {
                    tracing::warn!(
                        "config.toml at {} is malformed: {err}; using defaults",
                        path.display()
                    );
                    Self::default()
                }
            },
        }
    }

    /// Load the user config from the canonical `~/.trusty-mpm/` root.
    ///
    /// Why: most callers want the real user config, not a test-time override;
    /// this convenience method resolves the home directory and delegates to
    /// [`load`](Self::load).
    /// What: calls `dirs::home_dir()` to find `~/.trusty-mpm/`; if home is
    /// unavailable (stripped CI), returns [`MpmConfig::default`].
    /// Test: covered indirectly by `config_absent_yields_defaults` (which passes
    /// a temp dir to [`load`](crate::core::standalone::load)).
    pub fn load_default() -> Self {
        match dirs::home_dir() {
            // #11821 P3: under the configured config dir.
            Some(home) => Self::load(&crate::core::config_base::framework_root_under(&home)),
            None => {
                tracing::warn!("home directory unavailable; using default config");
                Self::default()
            }
        }
    }

    /// Load the config and fold in every OTHER default-model layer (#5207).
    ///
    /// Why: `TrustyToolsConfig::default_model` was orphaned — the trusty-console
    /// Config tab and the `config_write` MCP tool both wrote it, under a field
    /// whose own placeholder reads "(unset — uses ~/.trusty-mpm/config.toml)",
    /// and nothing ever read it back. Setting it did nothing. Rather than delete
    /// an operator-facing field three surfaces already expose, this folds it into
    /// the ONE model chain [`resolve_agent_model`] already terminates in, which
    /// is what the owner ruling means by unitary: if it is configurable, every
    /// system uses it. Folding at LOAD time rather than adding a parameter to
    /// [`resolve_agent_model`] is what makes it reach every launch path — the PM
    /// launch, agent delegation, and the daemon — without touching their
    /// signatures.
    /// What: precedence for the effective `models.default`, highest first — the
    /// project's committed `.trusty-mpm.toml`, then
    /// `~/.trusty-tools/trusty-mpm/config.yaml`'s `default_model`, then this
    /// file's own `[models] default`. The YAML sits ABOVE the TOML because that
    /// is the contract its editor already advertises. More SPECIFIC settings — an
    /// explicit `--model`, a per-agent override, agent frontmatter — still win
    /// over any of these, since they are all defaults.
    /// `project_dir` is `None` for a launch with no resolved project.
    /// Test: `load_effective_applies_the_project_layer`,
    /// `project_default_model_tops_the_chain`,
    /// `yaml_default_model_beats_toml_default`,
    /// `default_model_layers_are_a_no_op_when_unset`.
    pub fn load_effective(root: &Path, project_dir: Option<&Path>) -> Self {
        Self::load(root).with_outer_default_model_layers(project_dir)
    }

    /// [`load_effective`](Self::load_effective) against the canonical
    /// `~/.trusty-mpm/` root.
    ///
    /// Why: `launch()` needs the effective config but must not name
    /// `FrameworkPaths::default()` itself — the #4203 source-text guard
    /// (`launch_paths_prepare_through_the_isolated_seam`) forbids that symbol in
    /// the CLI launch paths, because a self-resolved framework root there is how
    /// the deploy-tier bug got reintroduced twice. Resolving the root inside the
    /// config module keeps the guard meaningful instead of merely satisfied.
    /// What: delegates to [`load_default`](Self::load_default) — same
    /// home-directory handling, including the stripped-CI fallback — then folds
    /// on the project and host layers.
    /// Test: `load_effective_applies_the_project_layer` covers the layering;
    /// the root resolution is `load_default`'s.
    pub fn load_effective_default(project_dir: Option<&Path>) -> Self {
        Self::load_default().with_outer_default_model_layers(project_dir)
    }

    /// Fold the project and host `default_model` layers onto an already-loaded
    /// config.
    ///
    /// Why: shared by [`load_effective`](Self::load_effective) and
    /// [`load_effective_default`](Self::load_effective_default) so the two entry
    /// points cannot drift in precedence — only in how they find the root.
    /// What: reads the project's `.trusty-mpm.toml` and the host YAML, then
    /// applies [`with_default_model_layers`](Self::with_default_model_layers).
    /// Test: `load_effective_applies_the_project_layer`.
    #[must_use]
    fn with_outer_default_model_layers(self, project_dir: Option<&Path>) -> Self {
        let project_default = project_dir
            .and_then(crate::core::project_config::load_or_report)
            .and_then(|c| c.default_model);
        let host_default =
            crate::core::trusty_tools_config::TrustyToolsConfig::load().default_model;
        self.with_default_model_layers(project_default.as_deref(), host_default.as_deref())
    }

    /// Overlay the project and host default-model layers onto `[models] default`.
    ///
    /// Why: split from `load_effective` so the precedence is assertable without
    /// a home directory or a real config file.
    /// What: `project` wins over `host`, which wins over whatever `[models]
    /// default` already held. Both absent → unchanged. An empty or
    /// whitespace-only layer counts as absent.
    /// Test: `project_default_model_tops_the_chain`,
    /// `yaml_default_model_beats_toml_default`,
    /// `default_model_layers_are_a_no_op_when_unset`,
    /// `blank_default_model_layers_fall_through_like_unset_13144`.
    #[must_use]
    pub fn with_default_model_layers(mut self, project: Option<&str>, host: Option<&str>) -> Self {
        // #13144: a blank layer is unset, so it neither shadows nor sets `--model ""`.
        fn non_blank(layer: Option<&str>) -> Option<&str> {
            layer.filter(|m| !m.trim().is_empty())
        }
        if let Some(m) = non_blank(project).or(non_blank(host)) {
            self.models.default = Some(m.to_string());
        }
        self
    }

    /// Expand a tier alias or pass through a full model id.
    ///
    /// Why: users write short aliases (`"haiku"`, `"sonnet"`, `"opus"`) in
    /// `config.toml`; callers need the canonical model id before passing
    /// `--model` to `claude`.
    /// What: checks `[models.tiers]` for `"haiku"`, `"sonnet"`, `"opus"` and
    /// substitutes the configured id; otherwise returns the input unchanged.
    /// Test: `tier_alias_expansion`.
    pub fn expand_model_alias<'a>(&'a self, alias: &'a str) -> &'a str {
        match alias {
            "haiku" => self
                .models
                .tiers
                .haiku
                .as_deref()
                .unwrap_or("claude-haiku-4-5"),
            "sonnet" => self
                .models
                .tiers
                .sonnet
                .as_deref()
                .unwrap_or(SONNET_DEFAULT_MODEL_ID), // #12425
            "opus" => self
                .models
                .tiers
                .opus
                .as_deref()
                .unwrap_or(OPUS_DEFAULT_MODEL_ID),
            // #11353: the Fable tier alias.
            "fable" => self
                .models
                .tiers
                .fable
                .as_deref()
                .unwrap_or(FABLE_DEFAULT_MODEL_ID),
            "auto" => SONNET_DEFAULT_MODEL_ID, // #12425
            other => other,
        }
    }
}

// ──────────────────────────────────────────────
// Model resolution (issue #390)
// ──────────────────────────────────────────────

/// Resolve the Claude model id to use when launching an agent session.
///
/// Why: Claude Code silently ignores the `model:` field in agent frontmatter,
/// so trusty-mpm must inject the correct model via `--model` at launch time.
/// This function implements the four-level precedence so every call site
/// (CLI launch, daemon session-start, MCP agent_delegate) uses the same
/// resolution logic.
/// What: evaluates four sources in descending priority order:
///
/// 1. `explicit` — a model string explicitly specified by the caller (e.g.,
///    from the `tm session start --model` flag). If `Some`, wins immediately.
/// 2. `config.models.agents.<agent_name>` — the per-agent override in
///    `~/.trusty-mpm/config.toml`.
/// 3. `frontmatter_model` — the `model:` field from the agent's frontmatter
///    (as read from the composed agent `.md` file).
/// 4. `config.models.default` or the built-in tier default (`"sonnet"`).
///
/// All resolved values are expanded through [`MpmConfig::expand_model_alias`]
/// so short aliases (`"haiku"`, `"sonnet"`, `"opus"`) become the canonical
/// model id strings Claude Code accepts.
/// Test: `model_resolution_precedence`.
pub fn resolve_agent_model(
    config: &MpmConfig,
    agent_name: &str,
    frontmatter_model: Option<&str>,
    explicit: Option<&str>,
) -> String {
    resolve_agent_model_for_role(config, agent_name, None, frontmatter_model, explicit)
}

/// The Opus model id used when `[models.tiers] opus` is unset, and the Fable
/// cap's fallback when that tier is itself set to a Fable id (#11353, Dq7).
pub const OPUS_DEFAULT_MODEL_ID: &str = "claude-opus-5-5";

/// The Sonnet model id used when `[models.tiers] sonnet` is unset, for the
/// `auto` alias and for the final resolution fallback (#12425: the 4.5 id is
/// retired and Claude Code refuses it).
pub const SONNET_DEFAULT_MODEL_ID: &str = "claude-sonnet-5-5";

/// The Fable model id used when `[models.tiers] fable` is unset (#11353).
pub const FABLE_DEFAULT_MODEL_ID: &str = "claude-fable-5-2";

/// Whether a resolved model id belongs to the Fable family (#11353).
pub fn is_fable_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("fable")
}

/// May an agent of this role run on the Fable tier?
///
/// Why: owner ruling on #11353 — Fable is reserved for complex work: PM
/// sessions, code/engineer agents and research agents.
/// What: reads `role` (frontmatter `role:`), or the agent name when no role is
/// known. Allowed: `pm`, `engineer`, `research`, and any `*-engineer` role or
/// name (the language engineers). Everything else, including an unknown role,
/// is refused (fail closed).
/// Test: `fable_gate_allows_pm_engineer_research`,
/// `fable_gate_caps_other_roles_to_opus`.
pub fn fable_allowed_for(agent_name: &str, role: Option<&str>) -> bool {
    let key = role.unwrap_or(agent_name).trim().to_ascii_lowercase();
    matches!(key.as_str(), "pm" | "engineer" | "research") || key.ends_with("-engineer")
}

/// [`resolve_agent_model`] with the agent's role, applying the Fable gate.
///
/// Why: #11353 — a config entry, frontmatter or explicit `--model` asking for
/// Fable must not put a non-complex agent on Fable.
/// What: runs the four-level precedence, then, when the result is a Fable id
/// and [`fable_allowed_for`] refuses the role, substitutes the Opus tier and
/// logs the agent, requested and resolved models at `info`.
/// Test: `fable_gate_allows_pm_engineer_research`,
/// `fable_gate_caps_other_roles_to_opus`.
pub fn resolve_agent_model_for_role(
    config: &MpmConfig,
    agent_name: &str,
    role: Option<&str>,
    frontmatter_model: Option<&str>,
    explicit: Option<&str>,
) -> String {
    let requested = resolve_requested_model(config, agent_name, frontmatter_model, explicit);
    // #11353: cap Fable to Opus for every role outside PM/engineer/research.
    if !is_fable_model(&requested) || fable_allowed_for(agent_name, role) {
        return requested;
    }
    let opus = config.expand_model_alias("opus");
    let capped = if is_fable_model(opus) {
        OPUS_DEFAULT_MODEL_ID
    } else {
        opus
    };
    tracing::info!(
        agent = agent_name,
        role = role.unwrap_or(agent_name),
        requested = %requested,
        resolved = capped,
        "fable tier is reserved for pm/engineer/research; capped to opus (#11353)"
    );
    capped.to_string()
}

/// The ungated four-level precedence behind [`resolve_agent_model_for_role`].
fn resolve_requested_model(
    config: &MpmConfig,
    agent_name: &str,
    frontmatter_model: Option<&str>,
    explicit: Option<&str>,
) -> String {
    // 1. Explicit override always wins.
    if let Some(m) = explicit {
        return config.expand_model_alias(m).to_string();
    }

    // 2. Per-agent config entry.
    if let Some(m) = config.models.agents.get(agent_name) {
        return config.expand_model_alias(m).to_string();
    }

    // 3. Frontmatter model hint.
    if let Some(m) = frontmatter_model {
        return config.expand_model_alias(m).to_string();
    }

    // 4. Config default or built-in fallback.
    let fallback = config
        .models
        .default
        .as_deref()
        .unwrap_or(SONNET_DEFAULT_MODEL_ID); // #12425
    config.expand_model_alias(fallback).to_string()
}

// ──────────────────────────────────────────────
// Tests
// ──────────────────────────────────────────────

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
