//! The `channel_router:` key of trusty-mpm's `config.yaml` (#13417 C2).
//!
//! Why: one config names which assistant instance answers which Slack
//! conversation, and who may ask it; it replaces the retired unit's
//! `SLACK_DEFAULT_PERSONA` / `SLACK_RBAC_USERS` environment. It sits beside
//! the strict `channels:` host ceiling, never inside it: trusty-channels
//! denies every route on an unknown `channels:` key, while the top-level
//! config parse is lenient, so an older tm reading this key changes nothing.
//! What: [`parse_router`] reads only the `channel_router` key of the file
//! text, with unknown keys denied; [`load_router`] reads the host file.
//! Absent key or absent file is `Ok(None)`, which routes nothing.
//! Test: `router_tests.rs` (`router_config_*`).
//!
//! ```yaml
//! channel_router:
//!   enabled: false
//!   bindings:
//!     - { provider: slack, match: dm, instance: izzie, allow_users: [UEXAMPLE] }
//! ```

use std::path::Path;

use serde::Deserialize;

/// The top-level key this module reads.
pub const ROUTER_KEY: &str = "channel_router";

/// Longest assistant instance id, as `ta` and the console allow.
const MAX_INSTANCE_LEN: usize = 64;

/// The parsed `channel_router:` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterConfig {
    /// The master switch; absent is `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Which conversation goes to which instance.
    #[serde(default)]
    pub bindings: Vec<Binding>,
}

/// One conversation bound to one assistant instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// The chat provider; only Slack today.
    pub provider: Provider,
    /// The conversation: every DM to the bot, or one channel id.
    #[serde(rename = "match")]
    pub matches: Match,
    /// The assistant instance whose ask socket answers.
    pub instance: String,
    /// The Slack user ids (`U…`/`W…`) allowed to ask; empty allows nobody.
    #[serde(default)]
    pub allow_users: Vec<String>,
}

/// A chat provider a binding names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Slack, through the daemon's Socket Mode source.
    Slack,
}

/// What a binding matches.
///
/// What: `dm` is every direct message to the bot; a `C…`/`G…` id is one
/// channel. #13417 S1: a channel binding parses and is validated but routes
/// nothing yet, because the Socket Mode source carries DMs only.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Match {
    /// Every DM to the bot.
    Dm,
    /// One channel id.
    Channel(String),
}

impl TryFrom<String> for Match {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, String> {
        if raw == "dm" {
            return Ok(Self::Dm);
        }
        let id_ok = raw.len() > 1
            && raw.starts_with(['C', 'G'])
            && raw
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if id_ok {
            Ok(Self::Channel(raw))
        } else {
            Err("match is `dm` or a Slack channel id (`C…` or `G…`)".to_owned())
        }
    }
}

impl RouterConfig {
    /// The binding for a Slack DM, when routing is on and one exists.
    ///
    /// Test: `router_config_parses_the_documented_shape`.
    pub fn dm_binding(&self) -> Option<&Binding> {
        if !self.enabled {
            return None;
        }
        self.bindings
            .iter()
            .find(|b| b.provider == Provider::Slack && b.matches == Match::Dm)
    }
}

impl Binding {
    /// Whether `sender` is on this binding's allowlist.
    pub fn allows(&self, sender: &str) -> bool {
        self.allow_users.iter().any(|u| u == sender)
    }
}

/// The `channel_router` section of the config text `text`.
///
/// Why: a fault here must leave routing off, never half on.
/// What: `Ok(None)` when the key is absent; `Err` naming the fault when the
/// text is not YAML, the section has an unknown key or a bad value, an
/// instance id breaks `ta`'s rule, a user id is not `U…`/`W…`, or two
/// bindings match the same conversation. Values are never echoed.
/// Test: `router_config_parses_the_documented_shape`,
/// `router_config_faults_leave_routing_off`.
pub fn parse_router(text: &str) -> Result<Option<RouterConfig>, String> {
    let value: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|_| "config.yaml is not valid YAML".to_owned())?;
    let Some(section) = value.get(ROUTER_KEY) else {
        return Ok(None);
    };
    if section.is_null() {
        return Ok(None);
    }
    let config: RouterConfig = serde_yaml::from_value(section.clone())
        .map_err(|e| format!("{ROUTER_KEY} is invalid: {}", strip_values(&e.to_string())))?;
    validate(&config)?;
    Ok(Some(config))
}

/// The `channel_router` section of the host file under `home`. Blocking.
///
/// What: no home or no file is `Ok(None)`; an unreadable file is `Err`.
/// Test: `daemon_router_env_reads_channel_router_beside_channels`.
pub fn load_router(home: Option<&Path>) -> Result<Option<RouterConfig>, String> {
    let Some(home) = home else {
        return Ok(None);
    };
    let path = crate::channels::slack_bot::host_file(home);
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_router(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} unreadable: {}", path.display(), e.kind())),
    }
}

/// Each binding's instance and user ids, and one binding per conversation.
fn validate(config: &RouterConfig) -> Result<(), String> {
    let mut seen: Vec<(Provider, &Match)> = Vec::new();
    for b in &config.bindings {
        check_instance(&b.instance)?;
        if b.allow_users.iter().any(|u| !is_user_id(u)) {
            return Err(format!(
                "{ROUTER_KEY}: allow_users holds an entry that is not a Slack user id (U… or W…)"
            ));
        }
        if seen.contains(&(b.provider, &b.matches)) {
            return Err(format!(
                "{ROUTER_KEY}: two bindings match the same conversation"
            ));
        }
        seen.push((b.provider, &b.matches));
    }
    Ok(())
}

/// `ta`'s instance id rule: 1-64 of `[a-z0-9._-]`, a letter or digit, not
/// `.` or `..`.
fn check_instance(raw: &str) -> Result<(), String> {
    let ok = !raw.is_empty()
        && raw.len() <= MAX_INSTANCE_LEN
        && raw != "."
        && raw != ".."
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        && raw.chars().any(|c| c.is_ascii_alphanumeric());
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{ROUTER_KEY}: instance is not an assistant instance id \
             (lowercase letters, digits, `-`, `_`, `.`)"
        ))
    }
}

/// A Slack user id: `U` or `W`, then upper-case letters and digits.
fn is_user_id(raw: &str) -> bool {
    raw.len() > 1
        && raw.starts_with(['U', 'W'])
        && raw
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// A serde message with any backtick- or quote-delimited value cut out.
fn strip_values(msg: &str) -> String {
    // The YAML error may quote the offending value; keep only the text
    // before the first quote, which names the field and the rule.
    msg.split(['`', '"']).next().unwrap_or("").trim().to_owned()
}
