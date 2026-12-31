//! The `[ask]` table of an instance's `config.toml` (#11650).
//!
//! Why: the turn cap, the wall-clock budget and the model are per instance;
//! a missing table must still give a working ask.
//! What: [`AskSettings`] (the raw table, every key optional) and
//! [`AskLimits`] (resolved values). A blank `model` resolves to
//! [`crate::agents::FALLBACK_MODEL`]; it is never sent as an empty string.
//! A brief ([`AskKind::Brief`]) uses `brief_model` first, e.g.
//! `brief_model = "bedrock/us.anthropic.claude-opus-5-5"` (#12453).
//! A `lemonade/<id>` model needs `base_url`, checked here (#12453 M1.4).
//! `local_only = true` holds both models and `base_url` to this machine
//! ([`super::local_only::check`], #14751).
//! Test: `super::tests::config_tests` — the whole module.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::error::AskError;
use super::lemonade::{check_base_url, is_lemonade};
use crate::agents::FALLBACK_MODEL;

/// Turn cap when `[ask] max_turns` is absent.
pub const DEFAULT_MAX_TURNS: u32 = 8;

/// Wall-clock budget in seconds when `[ask] timeout_secs` is absent.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Logged turns replayed into one ask when `[ask] max_replay_turns` is absent.
// #11650: replay is bounded so a long-lived instance's requests stay inside
// the model's context window.
pub const DEFAULT_MAX_REPLAY_TURNS: usize = 20;

/// Characters of replayed questions and answers allowed into one ask when
/// `[ask] max_replay_chars` is absent (about 12k tokens at 4 chars a token).
pub const DEFAULT_MAX_REPLAY_CHARS: usize = 48_000;

/// What one ask is for; it picks the model (#12453).
///
/// Why: the owner runs briefs on a stronger model than everyday asks.
/// What: `ask` (the default) uses `[ask] model`; `brief` uses
/// `[ask] brief_model` when set. #13525: `digest` uses `[ask] model` and
/// cuts the send, draft-creating and handoff tools from the turn
/// (`tools::build_registry_bound`). Lower-case on the wire and in logs.
/// Test: `super::tests::config_tests::a_brief_uses_brief_model_and_falls_back_to_model`,
/// `super::tests::digest_kind_tests::a_digest_runs_on_the_everyday_model`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    /// An everyday question.
    #[default]
    Ask,
    /// A brief.
    Brief,
    /// #13525: a thread digest that may draft replies: the everyday model,
    /// and no send, draft-creating or handoff tool for any origin.
    Digest,
    /// #14459: the turn that reports a shortcut's result. Its text is the
    /// shortcut's output, so the daemon runs it off the owner's channel
    /// (`daemon::AskRequest::channel_origin`), whatever origin it names.
    #[serde(rename = "shortcut_result")]
    ShortcutResult,
}

impl AskKind {
    /// The lower-case name, as on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Brief => "brief",
            Self::Digest => "digest",
            Self::ShortcutResult => "shortcut_result",
        }
    }
}

impl std::fmt::Display for AskKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `[ask]` table as written; every key is optional.
/// Test: `super::tests::config_tests::an_absent_table_resolves_to_the_defaults`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct AskSettings {
    /// Model slug; blank means the crate default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Model slug for a brief ([`AskKind::Brief`]); blank means `model`.
    // See #12453
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_model: Option<String>,
    /// Most LLM round-trips one ask may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Wall-clock budget for one ask, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Most logged turns replayed into one ask; 0 replays none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_replay_turns: Option<usize>,
    /// Most characters of replayed turns; 0 replays none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_replay_chars: Option<usize>,
    /// API root of the Lemonade server a `lemonade/` model answers through.
    // #12453 M1.4: per assistant; never read from a process-wide variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Answer only from a model runtime on this machine; absent is off.
    // #14751: opt-in; see `super::local_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_only: Option<bool>,
}

/// The resolved settings one ask runs with.
/// Test: `super::tests::config_tests::set_values_are_used`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskLimits {
    /// Model slug sent on every request; never empty.
    pub model: String,
    /// Turn cap, at least 1.
    pub max_turns: u32,
    /// Wall-clock budget in seconds, at least 1.
    pub timeout_secs: u64,
    /// Most logged turns replayed into one ask.
    pub max_replay_turns: usize,
    /// Most characters of question plus answer text replayed into one ask.
    pub max_replay_chars: usize,
    /// The validated `[ask] base_url`, without a trailing slash; `Some` only
    /// when `model` is a `lemonade/` model (#12453 M1.4).
    pub base_url: Option<String>,
    /// #14751: `[ask] local_only` is on and passed [`super::local_only::check`].
    pub local_only: bool,
}

impl AskSettings {
    /// Resolve against the defaults; `config_path` names the file in errors.
    ///
    /// What: a blank or absent `model` becomes [`FALLBACK_MODEL`]; absent
    /// limits take [`DEFAULT_MAX_TURNS`] / [`DEFAULT_TIMEOUT_SECS`] /
    /// [`DEFAULT_MAX_REPLAY_TURNS`] / [`DEFAULT_MAX_REPLAY_CHARS`]; a zero
    /// `max_turns` or `timeout_secs` is [`AskError::InvalidSetting`], since it
    /// would end every ask before the first turn. A zero replay limit is valid
    /// and replays nothing.
    /// Test: `super::tests::config_tests::an_empty_model_resolves_to_the_default`,
    /// `super::tests::config_tests::zero_limits_are_typed_errors`.
    pub fn resolve(&self, config_path: &Path) -> Result<AskLimits, AskError> {
        self.resolve_for(config_path, AskKind::Ask)
    }

    /// [`Self::resolve`] for an ask of `kind`.
    ///
    /// What: a brief takes `brief_model`, then `model`, then
    /// [`FALLBACK_MODEL`]; a plain ask never reads `brief_model`.
    /// `base_url` is checked by [`super::lemonade::check_base_url`] against
    /// both model keys, and carried only for a `lemonade/` model. #14751:
    /// [`super::local_only::check`] runs first, before any default is chosen.
    /// Test: `super::tests::config_tests::a_brief_uses_brief_model_and_falls_back_to_model`,
    /// `super::tests::config_tests::a_plain_ask_ignores_brief_model`,
    /// `super::tests::lemonade_tests::base_url_is_carried_only_for_a_lemonade_model`.
    pub fn resolve_for(&self, config_path: &Path, kind: AskKind) -> Result<AskLimits, AskError> {
        // #14751: refused before the cloud default below can be chosen.
        let local_only = super::local_only::check(self, config_path)?;
        let set = |m: &Option<String>| {
            m.as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
        };
        // See #12453: the brief model applies to briefs only.
        let brief = match kind {
            AskKind::Brief => set(&self.brief_model),
            // #13525: a digest runs on the everyday model.
            AskKind::Ask | AskKind::Digest | AskKind::ShortcutResult => None,
        };
        let model = brief
            .or_else(|| set(&self.model))
            .unwrap_or_else(|| FALLBACK_MODEL.to_string());
        let max_turns = self.max_turns.unwrap_or(DEFAULT_MAX_TURNS);
        let timeout_secs = self.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        let zero = |key| AskError::InvalidSetting {
            path: config_path.to_path_buf(),
            key,
            reason: "it must be at least 1".into(),
        };
        if max_turns == 0 {
            return Err(zero("max_turns"));
        }
        if timeout_secs == 0 {
            return Err(zero("timeout_secs"));
        }
        // #12453 M1.4: refused here, before any request is built.
        let base_url = check_base_url(self, config_path)?;
        let base_url = base_url.filter(|_| is_lemonade(&model));
        Ok(AskLimits {
            model,
            max_turns,
            timeout_secs,
            max_replay_turns: self.max_replay_turns.unwrap_or(DEFAULT_MAX_REPLAY_TURNS),
            max_replay_chars: self.max_replay_chars.unwrap_or(DEFAULT_MAX_REPLAY_CHARS),
            base_url,
            local_only,
        })
    }
}
