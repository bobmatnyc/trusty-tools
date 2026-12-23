//! Per-run request overrides: where cache points go, and whether the 1M
//! context window is requested (#12518, Stage 1 of the cache study).
//!
//! Why: Stage 1 runs Ergo 1.0 and Claude Opus 5.5 on Bedrock like for like,
//! both with prompt-cache reads and the 1M window. The pair table sends Ergo
//! no cache markers, and nothing asked Bedrock for the 1M window. A probe
//! must also try cache placements on Ergo to find one Bedrock accepts.
//! What: [`RequestOverrides`] holds three settings read from the environment
//! of the process that runs the agent loop (`tcode run-task` spawns its own
//! daemon, which inherits the invocation's environment, so a setting is per
//! run). Unset, every setting leaves today's request unchanged; a set value
//! tcode cannot read fails the run before any model call ([`InvalidOverride`]):
//! - [`CACHE_PLACEMENT_ENV`]: a [`CachePlacement`]. Set, it replaces the
//!   pair table's placement for every model, and the request shaping
//!   below the agent loop keeps the markers it places.
//! - [`CONTEXT_WINDOW_ENV`]: `1m` makes `resolve_context_window` answer
//!   1,000,000 for Claude and Ergo on Bedrock and, for Claude, adds the
//!   [`BEDROCK_1M_BETA_ENV`] flag (default [`DEFAULT_BEDROCK_1M_BETA`]) as
//!   `additionalModelRequestFields.anthropic_beta`.
//!
//! The effective settings, and forced markers Bedrock would not honour
//! ([`DroppedMarkers`]), go into the run report ([`report_json`]).
//!
//! Test: `provider::request_overrides_tests::*`.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};

/// Env var naming the cache placement (see [`CachePlacement`]).
pub const CACHE_PLACEMENT_ENV: &str = "TCODE_CACHE_PLACEMENT";
/// Env var requesting the 1M context window; accepts `1m` or `1000000`.
pub const CONTEXT_WINDOW_ENV: &str = "TCODE_CONTEXT_WINDOW";
/// Env var overriding the Bedrock 1M-context beta flag; empty sends none.
pub const BEDROCK_1M_BETA_ENV: &str = "TCODE_BEDROCK_1M_BETA";
/// Anthropic's 1M-context beta flag, as sent in `anthropic_beta` on Bedrock.
// #12518: no repo data names it; see the changelog fragment for the source.
pub const DEFAULT_BEDROCK_1M_BETA: &str = "context-1m-2025-08-07";
/// The window [`CONTEXT_WINDOW_ENV`] requests, in tokens.
pub const ONE_MILLION_TOKENS: usize = 1_000_000;

/// Which parts of a request carry a cache marker.
///
/// Why: the probe needs each placement on its own, and in combination.
/// What: `system` marks the system prompt, `tools` the last tool, `messages`
/// the last two non-system messages (the rolling history prefix tcode sends
/// Opus today), `user` only the last `user`-role message (a plain user turn,
/// never a tool result). Parsed from `none`, `all` (system, tools, messages),
/// or a `,`/`+` list of `system`, `tools`, `messages`, `user`.
/// Test: `provider::request_overrides_tests::cache_placement_parses_every_spelling_and_rejects_unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CachePlacement {
    /// Mark the system prompt.
    pub system: bool,
    /// Mark the last tool definition.
    pub tools: bool,
    /// Mark the last two non-system messages.
    pub messages: bool,
    /// Mark the last `user`-role message.
    pub user: bool,
}

impl CachePlacement {
    /// No cache markers.
    pub const NONE: Self = Self {
        system: false,
        tools: false,
        messages: false,
        user: false,
    };
    /// Today's placement for a pair that caches: system, tools, history.
    pub const DEFAULT_ON: Self = Self {
        system: true,
        tools: true,
        messages: true,
        user: false,
    };
    /// The system prompt only (#12699: Ergo's default on Bedrock).
    pub const SYSTEM: Self = Self {
        system: true,
        ..Self::NONE
    };

    /// Whether this places no marker at all.
    pub fn is_none(self) -> bool {
        self == Self::NONE
    }
}

impl fmt::Display for CachePlacement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<&str> = [
            (self.system, "system"),
            (self.tools, "tools"),
            (self.messages, "messages"),
            (self.user, "user"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if parts.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&parts.join(","))
        }
    }
}

/// A cache placement token tcode does not know.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "unknown cache placement `{0}`; expected none, all, or a list of system, tools, messages, user"
)]
pub struct UnknownPlacement(pub String);

impl FromStr for CachePlacement {
    type Err = UnknownPlacement;

    /// Case-insensitive; tokens are OR-ed, so `user+all` keeps `user`.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let mut placement = Self::NONE;
        for token in raw.split([',', '+']).map(str::trim) {
            match token.to_ascii_lowercase().as_str() {
                "none" => {}
                // #12518: OR-ed in, so a token listed before `all` survives.
                "all" => {
                    placement.system = true;
                    placement.tools = true;
                    placement.messages = true;
                }
                "system" => placement.system = true,
                "tools" => placement.tools = true,
                "messages" => placement.messages = true,
                "user" => placement.user = true,
                _ => return Err(UnknownPlacement(token.to_string())),
            }
        }
        Ok(placement)
    }
}

/// A set override variable whose value tcode cannot read.
///
/// Why (#12518): a run whose override was ignored would run on the defaults
/// and still be counted; it must fail before any model call instead.
/// What: names the variable, the value as set, and what was expected.
/// Test: `provider::request_overrides_tests::invalid_values_are_errors_naming_the_variable`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{var}={value:?} is invalid: {expected}")]
pub struct InvalidOverride {
    /// The environment variable.
    pub var: &'static str,
    /// Its value as set.
    pub value: String,
    /// What the variable accepts.
    pub expected: String,
}

/// The resolved per-run overrides.
///
/// What: `cache_placement` `None` keeps the pair table's answer;
/// `context_window_1m` asks for the 1M window; `bedrock_1m_beta` is the flag
/// sent for it (`None` sends no flag).
/// Test: `provider::request_overrides_tests::unset_environment_changes_nothing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOverrides {
    /// The forced cache placement, when set.
    pub cache_placement: Option<CachePlacement>,
    /// Whether the 1M context window is requested.
    pub context_window_1m: bool,
    /// The `anthropic_beta` flag sent for the 1M window on Bedrock.
    pub bedrock_1m_beta: Option<String>,
}

impl Default for RequestOverrides {
    fn default() -> Self {
        Self {
            cache_placement: None,
            context_window_1m: false,
            bedrock_1m_beta: Some(DEFAULT_BEDROCK_1M_BETA.to_string()),
        }
    }
}

impl RequestOverrides {
    /// Resolve the overrides from `lookup` (an env-var reader).
    ///
    /// What: an unset or empty variable is unset; any other value that does
    /// not parse is an [`InvalidOverride`] (#12518: never ignored).
    /// Test: `provider::request_overrides_tests::unset_environment_changes_nothing`,
    /// `provider::request_overrides_tests::invalid_values_are_errors_naming_the_variable`.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, InvalidOverride> {
        let set = |var| lookup(var).filter(|raw: &String| !raw.trim().is_empty());
        let cache_placement = set(CACHE_PLACEMENT_ENV)
            .map(|raw| {
                raw.parse::<CachePlacement>().map_err(|e| InvalidOverride {
                    var: CACHE_PLACEMENT_ENV,
                    value: raw.clone(),
                    expected: e.to_string(),
                })
            })
            .transpose()?;
        let context_window_1m = match set(CONTEXT_WINDOW_ENV) {
            None => false,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "1m" | "1000000" => true,
                "default" => false,
                _ => {
                    return Err(InvalidOverride {
                        var: CONTEXT_WINDOW_ENV,
                        value: raw,
                        expected: "expected 1m, 1000000 or default".into(),
                    });
                }
            },
        };
        let bedrock_1m_beta = match lookup(BEDROCK_1M_BETA_ENV) {
            None => Some(DEFAULT_BEDROCK_1M_BETA.to_string()),
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => Some(raw.trim().to_string()),
        };
        Ok(Self {
            cache_placement,
            context_window_1m,
            bedrock_1m_beta,
        })
    }

    /// This process's overrides, read from the environment once.
    ///
    /// What: `Err` when a variable is set to a value tcode cannot read; the
    /// run-task client and every agent-loop run check this before any model
    /// call.
    pub fn resolved() -> Result<&'static Self, &'static InvalidOverride> {
        static CURRENT: OnceLock<Result<RequestOverrides, InvalidOverride>> = OnceLock::new();
        CURRENT
            .get_or_init(|| {
                let resolved = Self::from_lookup(|name| std::env::var(name).ok());
                match &resolved {
                    Ok(set) if *set != Self::default() => {
                        tracing::info!(?set, "request overrides set (#12518)");
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!("{e}"),
                }
                resolved
            })
            .as_ref()
    }

    /// The overrides request shaping uses.
    ///
    /// What: [`Self::resolved`], or the defaults when it is `Err` — a run
    /// never reaches request shaping in that case, because
    /// `AgentLoop::run_with_transcript` and the Bedrock transport refuse first.
    pub fn current() -> &'static Self {
        static DEFAULTS: OnceLock<RequestOverrides> = OnceLock::new();
        Self::resolved().unwrap_or_else(|_| DEFAULTS.get_or_init(Self::default))
    }

    /// Whether a cache placement is forced, so shaping keeps its markers.
    pub fn cache_forced(&self) -> bool {
        self.cache_placement.is_some()
    }

    /// The context window to report for `model`, when the 1M window applies.
    ///
    /// What: 1,000,000 when the window is requested and `model` takes a 1M
    /// window — an Anthropic Claude model or Amazon Ergo on Bedrock; any
    /// other model keeps its table value (`None`), with a debug line.
    /// Test: `provider::request_overrides_tests::one_million_window_applies_only_to_1m_models`.
    pub fn context_window(&self, model: &str) -> Option<usize> {
        if !self.context_window_1m {
            return None;
        }
        let (provider, native) = super::pair::pair_of(model);
        let takes_1m = provider == super::RouteProvider::Bedrock
            && (native.starts_with("anthropic.claude-") || native.starts_with("amazon.ergo-"));
        if !takes_1m {
            tracing::debug!(
                model,
                "1M context requested; this model keeps its own window"
            );
        }
        takes_1m.then_some(ONE_MILLION_TOKENS)
    }

    /// Bedrock `additionalModelRequestFields` for `model`, when any apply.
    ///
    /// Why: an Anthropic model on Bedrock is asked for its 1M window through
    /// `anthropic_beta`; a model with no such opt-in (Ergo) gets nothing.
    /// What: `Some({"anthropic_beta": [flag]})` when the 1M window is
    /// requested, a flag is set, and `model`'s Bedrock base id is an
    /// `anthropic.claude-` model; otherwise `None`, with a debug line when the
    /// window was requested.
    /// Test: `provider::request_overrides_tests::bedrock_1m_flag_is_sent_for_opus_and_not_ergo`.
    pub fn bedrock_request_fields(&self, model: &str) -> Option<Value> {
        if !self.context_window_1m {
            return None;
        }
        if !super::pair::bedrock_base_id(model).starts_with("anthropic.claude-") {
            tracing::debug!(model, "1M context requested; this model has no opt-in flag");
            return None;
        }
        let Some(flag) = &self.bedrock_1m_beta else {
            tracing::debug!(
                model,
                "1M context requested; {BEDROCK_1M_BETA_ENV} is empty"
            );
            return None;
        };
        Some(json!({ "anthropic_beta": [flag] }))
    }

    /// The effective settings and dropped forced markers, for a run report.
    ///
    /// What: `cache_placement` (`null` when not forced), `context_window_1m`,
    /// `bedrock_1m_beta`, and [`DroppedMarkers::global`]'s list as
    /// `forced_markers_dropped`.
    /// Test: `provider::request_overrides_tests::report_names_settings_and_dropped_markers`.
    pub fn report_json(&self, dropped: &DroppedMarkers) -> Value {
        json!({
            "cache_placement": self.cache_placement.map(|p| p.to_string()),
            "context_window_1m": self.context_window_1m,
            "bedrock_1m_beta": self.bedrock_1m_beta,
            "forced_markers_dropped": dropped.list(),
        })
    }
}

/// The effective overrides of this process for a run report, or the
/// invalid-variable error.
pub fn report_json() -> Value {
    match RequestOverrides::resolved() {
        Ok(overrides) => overrides.report_json(DroppedMarkers::global()),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

/// Forced cache markers Bedrock would not have honoured, so they were not
/// sent (#12518).
///
/// Why: a probe reading "accepted, cache read 0" must be able to tell that a
/// forced marker never reached Bedrock.
/// What: a deduplicated, ordered set of notes such as `system (floor)` or
/// `message 1 user (limit)`; [`Self::global`] is this process's (one run's,
/// for a `tcode run-task` daemon).
/// Test: `provider::request_overrides_tests::report_names_settings_and_dropped_markers`.
#[derive(Debug, Default)]
pub struct DroppedMarkers(Mutex<BTreeSet<String>>);

impl DroppedMarkers {
    /// This process's record.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<DroppedMarkers> = OnceLock::new();
        GLOBAL.get_or_init(Self::default)
    }

    /// Record one dropped marker.
    pub fn note(&self, marker: impl Into<String>) {
        if let Ok(mut set) = self.0.lock() {
            set.insert(marker.into());
        }
    }

    /// Every dropped marker recorded, in order.
    pub fn list(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }
}
