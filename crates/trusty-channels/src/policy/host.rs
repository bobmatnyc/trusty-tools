//! The host ceiling: the `channels:` section of trusty-mpm's `config.yaml`.
//!
//! Why: the host file is the root of trust for every channel (#8454 plan
//! §3.1, Bob Daa). It names which channels are on, which projects may define
//! routes for each, the default rate limit, the kind ceiling and the
//! connection refs. A project file can narrow it, never widen it. Slack and
//! Telegram name their credentials by role (#8454 S2c): `bot_ref` is the
//! token that posts, `app_ref` Slack's Socket Mode token, which cannot post.
//! What: [`parse_host`] takes the file text, reads only the `channels` key,
//! and deserializes it with unknown keys denied at every level. Any fault is
//! a [`HostError`], which denies every route. No file I/O here (S2b).
//! Test: `src/policy/tests/host.rs`.
//!
//! ```yaml
//! channels:
//!   version: 1
//!   rate_limit: { limit: 100, window_secs: 60 }
//!   gchat:
//!     enabled: true
//!     connection: { project_id: p, subscription: s, key_file: ~/sa.json }
//!     kinds: [question, review_notice]
//!     projects: [/Users/me/proj]
//!   slack: { enabled: true, connection: { bot_ref: slack, app_ref: slack-app }, projects: [/abs] }
//!   slack_read_allowlist:   # #10387, see `slack_read`
//!     - { project: /abs, name: proj, tools: [slack_read_channel] }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::de::IgnoredAny;
use serde::Deserialize;
use trusty_common::credentials::CredentialRef;

use crate::gchat::routes::{expand_home, validate_connection, Connection, RawConnection};
use crate::policy::redact::withhold;
use crate::policy::slack_read::{parse_allowlist, RawSlackReadEntry, SlackReadAllowlist};
use crate::policy::types::{Channel, MessageKind, RateLimit, RateLimitSpec};

/// The only `channels.version` this parser reads.
pub const HOST_SCHEMA_VERSION: i64 = 1;

/// The connection key naming the credential that posts.
pub(super) const BOT_REF: &str = "bot_ref";
/// The connection key naming Slack's Socket Mode (app-level) credential.
pub(super) const APP_REF: &str = "app_ref";

/// Why the host ceiling was refused. Any of these denies every route.
///
/// Why: the host file is the master switch; a fault there must not leave
/// any route in effect (#8454 Q1).
/// What: one variant per rule. No variant carries a credential value.
/// Test: `host_faults_deny_all`, `host_unknown_key_denies_all`,
/// `no_channels_section_denies_all`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HostError {
    /// No home directory is known; the host file cannot be found and `~/`
    /// entries cannot expand. No cwd fallback (#8454 S2b).
    #[error("no home directory is known; every channel is denied")]
    HomeUnknown,
    /// config.yaml does not exist.
    #[error("config.yaml is missing; every channel is denied")]
    Missing,
    /// config.yaml or its parent directory is a symlink or not a regular
    /// file or directory (#8454 S2b, Architect review).
    #[error("{what} is a symlink or not a regular {kind}; every channel is denied")]
    NotRegular {
        /// `config.yaml` or `its parent directory`.
        what: &'static str,
        /// `file` or `directory`.
        kind: &'static str,
    },
    /// config.yaml does not resolve to `.trusty-tools/trusty-mpm/config.yaml`
    /// under the canonical home: a symlinked `~/.trusty-tools` would let
    /// another tree supply the ceiling (#8454 Architect ruling).
    #[error("config.yaml {reason}; every channel is denied")]
    NotUnderHome {
        /// What failed: the paths did not match, or one did not resolve.
        reason: &'static str,
    },
    /// config.yaml could not be read.
    #[error("config.yaml could not be read: {reason}")]
    Read {
        /// The I/O error kind.
        reason: String,
    },
    /// config.yaml is larger than the read cap.
    #[error("config.yaml is larger than {limit} bytes")]
    TooLarge {
        /// The cap in bytes.
        limit: u64,
    },
    /// config.yaml is not UTF-8.
    #[error("config.yaml is not valid UTF-8")]
    NotUtf8,
    /// The text is not YAML, or its top level is not a mapping.
    #[error("config.yaml is malformed: {reason}")]
    Malformed {
        /// The parser's message, any quoted value withheld.
        reason: String,
    },
    /// The file has no top-level `channels` key.
    #[error("config.yaml has no channels section; every channel is denied")]
    NoChannelsSection,
    /// The `channels` section has an unknown key, a wrong type or a missing
    /// field.
    #[error("channels section is invalid: {reason}")]
    Invalid {
        /// The parser's message, any quoted value withheld.
        reason: String,
    },
    /// `channels.version` is not [`HOST_SCHEMA_VERSION`].
    #[error("channels.version {found} is not supported; expected 1")]
    Version {
        /// The version found.
        found: i64,
    },
    /// `channels.rate_limit` is out of range.
    #[error("channels.rate_limit: {reason}")]
    RateLimit {
        /// What is wrong.
        reason: String,
    },
    /// A channel's `kinds` ceiling is empty or lists a kind it cannot carry.
    #[error("channels.{channel}.kinds: {reason}")]
    Kinds {
        /// The channel.
        channel: Channel,
        /// What is wrong.
        reason: String,
    },
    /// A `projects` entry is empty, relative, holds `..`, or needs a home
    /// directory that is not known. The entry is named by position only
    /// (#8454): a token typed into the list must not reach a log.
    #[error("channels.{channel}.projects[{index}]: {reason}")]
    Project {
        /// The channel.
        channel: Channel,
        /// The entry's zero-based position in the list.
        index: usize,
        /// What is wrong.
        reason: String,
    },
    /// The gchat connection is malformed.
    #[error("channels.gchat.connection: {reason}")]
    Connection {
        /// What is wrong.
        reason: String,
    },
    /// A connection still names `credential_ref`, which `bot_ref` and
    /// `app_ref` replaced (#8454 S2c). Refused, never ignored.
    #[error(
        "channels.{channel}.connection.credential_ref was replaced: name the token that posts in \
         bot_ref and, for Slack Socket Mode, the app-level token in app_ref"
    )]
    LegacyCredentialRef {
        /// The channel.
        channel: Channel,
    },
    /// A connection names no `bot_ref`, so nothing could post.
    #[error("channels.{channel}.connection needs bot_ref, the credential that posts")]
    MissingBotRef {
        /// The channel.
        channel: Channel,
    },
    /// A `bot_ref` or `app_ref` is refused. The value is not echoed: a
    /// pasted token must not reach a log.
    #[error("channels.{channel}.connection.{key} {fault}")]
    CredentialRef {
        /// The channel.
        channel: Channel,
        /// `bot_ref` or `app_ref`.
        key: &'static str,
        /// Why the reference was refused.
        fault: RefFault,
    },
    /// A `slack_read_allowlist` entry is refused (#10387). Named by position;
    /// the reason is fixed text and never echoes a value.
    #[error("channels.slack_read_allowlist[{index}]: {reason}")]
    SlackReadAllowlist {
        /// The entry's zero-based position in the list.
        index: usize,
        /// What is wrong.
        reason: &'static str,
    },
}

/// Why a `bot_ref` or `app_ref` was refused (#8454 S2c).
///
/// Why: each fault tells the operator a different fix; none carries the
/// value, which may be a pasted token.
/// What: the allowed provider keys travel with each fault that has any.
/// Test: `secret_scheme_and_pasted_token_refused_without_echo`,
/// `slack_app_ref_in_bot_slot_refused`, `telegram_app_ref_refused`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RefFault {
    /// The channel has no such credential role: Telegram has no app token.
    #[error("is not supported: this channel has no app-level token")]
    NoSuchRole,
    /// A `secret://` reference; only provider keys are read for now.
    #[error(
        "is a secret:// reference, which is not accepted; name a provider key, one of {allowed:?}"
    )]
    SecretScheme {
        /// The provider keys this slot accepts.
        allowed: &'static [&'static str],
    },
    /// Not a provider-key name (lowercase kebab-case, at most 64 bytes):
    /// most likely a credential value.
    #[error(
        "is not a provider key name; it may be a credential value. Expected one of {allowed:?}"
    )]
    NotAName {
        /// The provider keys this slot accepts.
        allowed: &'static [&'static str],
    },
    /// A provider key this slot does not accept.
    #[error("is not allowed; expected one of {allowed:?}")]
    NotAllowed {
        /// The provider keys this slot accepts.
        allowed: &'static [&'static str],
    },
}

/// The validated host ceiling.
///
/// Why: fields are private so a ceiling exists only as the output of
/// [`parse_host`].
/// What: the default rate limit and the channels present in the file.
/// Test: `host_ceiling_parses_every_field`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCeiling {
    rate_limit: RateLimit,
    channels: BTreeMap<Channel, HostChannel>,
    slack_read_allowlist: SlackReadAllowlist,
}

impl HostCeiling {
    /// The projects granted read-only Slack tools (#10387); empty when the
    /// file names none. Test: `slack_read_allowlist_parses_both_tools`.
    pub fn slack_read_allowlist(&self) -> &SlackReadAllowlist {
        &self.slack_read_allowlist
    }

    /// The default rate limit; a route may lower it, never raise it.
    pub fn rate_limit(&self) -> RateLimit {
        self.rate_limit
    }

    /// The channel's ceiling; `None` when the file does not name it.
    pub fn channel(&self, channel: Channel) -> Option<&HostChannel> {
        self.channels.get(&channel)
    }
}

/// One channel's ceiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostChannel {
    enabled: bool,
    kinds: BTreeSet<MessageKind>,
    projects: Vec<PathBuf>,
    gchat_connection: Option<Connection>,
    // #8454 S2c: the allowlisted key itself, so `CredentialRef` stays internal.
    bot_ref: Option<&'static str>,
    app_ref: Option<&'static str>,
}

impl HostChannel {
    /// False means every route on this channel is dropped.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The kinds a route may list; when unset, the channel's own kinds
    /// except the opt-in `result` (#13316).
    pub fn kinds(&self) -> &BTreeSet<MessageKind> {
        &self.kinds
    }

    /// The project directories that may define routes, `~/` expanded.
    pub fn projects(&self) -> &[PathBuf] {
        &self.projects
    }

    /// True when `project` is listed, compared by path components.
    pub fn lists(&self, project: &Path) -> bool {
        self.projects.iter().any(|p| p == project)
    }

    /// gchat only: the authoritative connection, when the host names one.
    pub fn gchat_connection(&self) -> Option<&Connection> {
        self.gchat_connection.as_ref()
    }

    /// Slack and Telegram: the provider key of the token that posts, e.g.
    /// `"slack"`. Test: `slack_bot_and_app_ref_parse`.
    pub fn bot_ref(&self) -> Option<&str> {
        self.bot_ref
    }

    /// Slack only: the provider key of the Socket Mode token, `"slack-app"`.
    /// It cannot post. Test: `slack_bot_and_app_ref_parse`.
    pub fn app_ref(&self) -> Option<&str> {
        self.app_ref
    }
}

/// The provider keys a connection key accepts on a channel; empty when the
/// channel has no such role.
///
/// Why: the role is the type (#8454 S2c): the Socket Mode token cannot post,
/// so it never fills `bot_ref`; a user token is never accepted (#8454 ruling
/// 2026-09-23).
/// What: names from `trusty_common::credential_registry::REGISTRY`.
/// Test: `every_allowed_ref_is_a_registry_key`,
/// `ref_names_round_trip_through_credential_ref_parse`.
pub(super) fn allowed_refs(channel: Channel, key: &str) -> &'static [&'static str] {
    match (channel, key) {
        (Channel::Slack, BOT_REF) => &["slack"],
        (Channel::Slack, APP_REF) => &["slack-app"],
        (Channel::Telegram, BOT_REF) => &["telegram"],
        _ => &[],
    }
}

/// Validate a Slack or Telegram connection into its two references.
///
/// Why: a credential slot that accepts the wrong thing is a fail-open path;
/// every fault here denies the whole host (#8454 S2c Fail-Open Check).
/// What: refuses a legacy `credential_ref` key and a missing `bot_ref`,
/// then checks each reference with [`check_ref`].
/// Test: `legacy_credential_ref_key_is_refused_naming_its_replacement`,
/// `bot_ref_required_when_connection_present`, `slack_bot_and_app_ref_parse`.
fn connection_refs(
    channel: Channel,
    conn: RawBotConnection,
) -> Result<(&'static str, Option<&'static str>), HostError> {
    if conn.credential_ref {
        return Err(HostError::LegacyCredentialRef { channel });
    }
    let Some(bot) = conn.bot_ref else {
        return Err(HostError::MissingBotRef { channel });
    };
    let bot = check_ref(channel, BOT_REF, &bot)?;
    let app = conn
        .app_ref
        .map(|app| check_ref(channel, APP_REF, &app))
        .transpose()?;
    Ok((bot, app))
}

/// One reference: the role exists, no `secret://` scheme, the DOC-45
/// provider-key grammar, then the role's allowlist. Returns the allowlisted
/// key; the error never holds `text`.
/// Test: `secret_scheme_and_pasted_token_refused_without_echo`,
/// `slack_user_ref_refused_in_either_slot`, `telegram_app_ref_refused`.
fn check_ref(channel: Channel, key: &'static str, text: &str) -> Result<&'static str, HostError> {
    let fail = |fault| HostError::CredentialRef {
        channel,
        key,
        fault,
    };
    let allowed = allowed_refs(channel, key);
    if allowed.is_empty() {
        return Err(fail(RefFault::NoSuchRole));
    }
    // #8454 S2c: a trusty-secrets reference is a later, additive change.
    let scheme = text.trim_start().as_bytes().get(..9);
    if scheme.is_some_and(|s| s.eq_ignore_ascii_case(b"secret://")) {
        return Err(fail(RefFault::SecretScheme { allowed }));
    }
    CredentialRef::parse(text).map_err(|_| fail(RefFault::NotAName { allowed }))?;
    allowed
        .iter()
        .copied()
        .find(|k| *k == text)
        .ok_or_else(|| fail(RefFault::NotAllowed { allowed }))
}

/// Parse and validate the host ceiling from `config.yaml` text.
///
/// Why: a separate strict parse of the same file the lenient
/// `TrustyToolsConfig` loader reads (#8454 plan §4, Architect Q8): that
/// loader returns a default on error, which must never apply to routes.
/// What: YAML to a value, take only `channels`, deserialize it with unknown
/// keys denied at every level, then check `version`, the rate limit, each
/// channel's kinds, projects (absolute after `~/` expansion against `home`,
/// no `..`), gchat connection and credential refs, and the #10387
/// `slack_read_allowlist`. Other top-level keys are
/// ignored. Pure: `home` is a parameter.
/// Test: `host_faults_deny_all`, `host_unknown_key_denies_all`,
/// `no_channels_section_denies_all`, `host_ceiling_parses_every_field`.
pub fn parse_host(text: &str, home: Option<&Path>) -> Result<HostCeiling, HostError> {
    // #8454: both serde_yaml messages pass through withhold_values.
    let value: serde_yaml::Value =
        serde_yaml::from_str(text).map_err(|e| HostError::Malformed {
            reason: withhold_values(&e),
        })?;
    let section = match value {
        serde_yaml::Value::Null => return Err(HostError::NoChannelsSection),
        serde_yaml::Value::Mapping(mut map) => {
            map.remove("channels").ok_or(HostError::NoChannelsSection)?
        }
        _ => {
            return Err(HostError::Malformed {
                reason: "the top level is not a mapping".into(),
            });
        }
    };
    let raw: RawHost = serde_yaml::from_value(section).map_err(|e| HostError::Invalid {
        reason: withhold_values(&e),
    })?;
    if raw.version != HOST_SCHEMA_VERSION {
        return Err(HostError::Version { found: raw.version });
    }
    let rate_limit = match raw.rate_limit {
        None => RateLimit::DEFAULT,
        Some(spec) => {
            RateLimit::from_spec(spec).map_err(|reason| HostError::RateLimit { reason })?
        }
    };
    let mut channels = BTreeMap::new();
    if let Some(g) = raw.gchat {
        let connection = g
            .connection
            .map(|c| validate_connection(c, home))
            .transpose()
            .map_err(|e| HostError::Connection {
                reason: e.to_string(),
            })?;
        let common = RawCommon {
            enabled: g.enabled,
            kinds: g.kinds,
            projects: g.projects,
        };
        let ch = channel(Channel::Gchat, common, home)?;
        channels.insert(
            Channel::Gchat,
            HostChannel {
                gchat_connection: connection,
                ..ch
            },
        );
    }
    for (c, raw_ch) in [
        (Channel::Slack, raw.slack),
        (Channel::Telegram, raw.telegram),
    ] {
        let Some(b) = raw_ch else { continue };
        // #8454 S2c: role-typed refs; any fault denies the whole host.
        let (bot_ref, app_ref) = match b.connection {
            None => (None, None),
            Some(conn) => {
                let (bot, app) = connection_refs(c, conn)?;
                (Some(bot), app)
            }
        };
        let common = RawCommon {
            enabled: b.enabled,
            kinds: b.kinds,
            projects: b.projects,
        };
        let ch = channel(c, common, home)?;
        channels.insert(
            c,
            HostChannel {
                bot_ref,
                app_ref,
                ..ch
            },
        );
    }
    let slack_read_allowlist = parse_allowlist(raw.slack_read_allowlist, home)?;
    Ok(HostCeiling {
        rate_limit,
        channels,
        slack_read_allowlist,
    })
}

/// A serde_yaml message from host input, with every value it quotes withheld.
///
/// Why: a token typed into the wrong host key must not reach a `HostError`
/// (#8454).
/// What: [`withhold`] over the message, with serde_yaml's location.
/// Test: `host_faults_deny_all`, `host_unknown_key_denies_all`.
fn withhold_values(e: &serde_yaml::Error) -> String {
    // #8454 S2b: the rule is shared with the project-file parser.
    withhold(&e.to_string(), e.location().map(|l| (l.line(), l.column())))
}

fn channel(c: Channel, raw: RawCommon, home: Option<&Path>) -> Result<HostChannel, HostError> {
    let kinds = match raw.kinds {
        // #13316: `result` is opt-in; a ceiling naming no kinds keeps the
        // kinds it carried before that kind existed.
        None => MessageKind::ALL
            .into_iter()
            .filter(|k| c.allows_kind(*k) && *k != MessageKind::Result)
            .collect(),
        Some(list) => {
            let kind_err = |reason: String| HostError::Kinds { channel: c, reason };
            if list.is_empty() {
                return Err(kind_err(
                    "empty; use enabled: false to turn the channel off".into(),
                ));
            }
            if let Some(k) = list.iter().find(|k| !c.allows_kind(**k)) {
                return Err(kind_err(format!("{k} is not carried on {c}")));
            }
            list.into_iter().collect()
        }
    };
    let projects = raw
        .projects
        .into_iter()
        .enumerate()
        .map(|(index, entry)| project_entry(c, index, &entry, home))
        .collect::<Result<_, _>>()?;
    Ok(HostChannel {
        enabled: raw.enabled,
        kinds,
        projects,
        gchat_connection: None,
        bot_ref: None,
        app_ref: None,
    })
}

/// #8454 plan §4: a bad `projects` entry is a ceiling fault, never skipped.
fn project_entry(
    c: Channel,
    index: usize,
    entry: &str,
    home: Option<&Path>,
) -> Result<PathBuf, HostError> {
    // #8454: the error names the entry's position; no reason repeats it.
    let fail = |reason: &str| HostError::Project {
        channel: c,
        index,
        reason: reason.into(),
    };
    if entry.trim().is_empty() {
        return Err(fail("is empty"));
    }
    let Some(path) = expand_home(entry, home) else {
        return Err(fail("starts with ~/ but no home directory is known"));
    };
    if !path.is_absolute() {
        return Err(fail("is not an absolute path"));
    }
    if path.components().any(|p| matches!(p, Component::ParentDir)) {
        return Err(fail("holds a .. component"));
    }
    Ok(path)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHost {
    version: i64,
    #[serde(default)]
    rate_limit: Option<RateLimitSpec>,
    #[serde(default)]
    gchat: Option<RawGchatChannel>,
    #[serde(default)]
    slack: Option<RawBotChannel>,
    #[serde(default)]
    telegram: Option<RawBotChannel>,
    #[serde(default)]
    slack_read_allowlist: Vec<RawSlackReadEntry>,
}

/// The keys every channel shares, moved out of its raw struct.
struct RawCommon {
    enabled: bool,
    kinds: Option<Vec<MessageKind>>,
    projects: Vec<String>,
}

// `deny_unknown_fields` does not combine with `flatten`, so each channel
// struct lists the common keys itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGchatChannel {
    enabled: bool,
    #[serde(default)]
    kinds: Option<Vec<MessageKind>>,
    #[serde(default)]
    projects: Vec<String>,
    #[serde(default)]
    connection: Option<RawConnection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBotChannel {
    enabled: bool,
    #[serde(default)]
    kinds: Option<Vec<MessageKind>>,
    #[serde(default)]
    projects: Vec<String>,
    #[serde(default)]
    connection: Option<RawBotConnection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBotConnection {
    #[serde(default)]
    bot_ref: Option<String>,
    #[serde(default)]
    app_ref: Option<String>,
    // #8454 S2c: read only to refuse it by name, even when null; the value
    // is skipped, never kept.
    #[serde(default, deserialize_with = "key_present")]
    credential_ref: bool,
}

/// True for any value, null included: the key is present.
fn key_present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(d).map(|_| true)
}
