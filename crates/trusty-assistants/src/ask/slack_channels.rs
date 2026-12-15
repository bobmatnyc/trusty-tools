//! The per-instance Slack read channel allowlist: the `[slack_read]` table of
//! an instance's `config.toml` (#13538).
//!
//! Why: the Slack read tools ([`super::slack_read`]) read any channel the
//! shared `slack` bot can list. An instance such as a thread summarizer needs
//! exactly the channels its owner names, enforced in code and not in a prompt.
//! What: [`SlackReadScope::parse`] reads `[slack_read] channels = ["C…"]`.
//! No table is [`SlackReadScope::Unrestricted`]: today's seven reads. A table
//! is [`SlackReadScope::Channels`]: only `slack_read_channel` and
//! `slack_read_thread` are registered, and each refuses a channel off the
//! list; `channels = []` reads no channel. A `slack_read` that is not a table,
//! a key other than `channels`, a missing or non-list `channels`, or an entry
//! that is not a channel id is a [`SlackReadConfigError`].
//! [`SlackReadScope::for_home`] turns that error into
//! [`SlackReadScope::Refused`], which registers the same two reads and refuses
//! every call with the error.
//! Test: `super::tests::slack_allowlist_tests` — the whole module.

use std::collections::BTreeSet;

use crate::assistants::AssistantHome;

/// The `config.toml` table holding the channel list.
pub const SLACK_READ_TABLE: &str = "slack_read";

/// The one key of [`SLACK_READ_TABLE`].
pub const CHANNELS_KEY: &str = "channels";

/// Which Slack channels one instance may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlackReadScope {
    /// No `[slack_read]` table: the seven reads, any non-DM channel.
    Unrestricted,
    /// Only these channel ids; empty reads no channel.
    Channels(BTreeSet<String>),
    /// The table could not be used; every read is refused with this reason.
    Refused(String),
}

/// Why a home's `[slack_read]` table was refused; each variant reads nothing.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SlackReadConfigError {
    /// `config.toml` exists but could not be read.
    #[error("config.toml could not be read ({0})")]
    Unreadable(String),
    /// `config.toml` is not valid TOML; the parser's first line only.
    #[error("config.toml does not parse ({0})")]
    Malformed(String),
    /// `slack_read` is present but is not a table.
    #[error("`slack_read` is not a table")]
    NotATable,
    /// The table holds a key other than `channels`.
    #[error("`slack_read.{0}` is not a known key; the table takes `channels` only")]
    UnknownKey(String),
    /// The table has no `channels` key.
    #[error("`slack_read.channels` is missing")]
    MissingChannels,
    /// `channels` is not a list.
    #[error("`slack_read.channels` is not a list")]
    NotAList,
    /// Entry `n` of `channels` is not a channel id (see [`is_channel_id`]).
    #[error(
        "`slack_read.channels[{0}]` is not a channel id (C or G, then upper-case letters and digits)"
    )]
    BadChannelId(usize),
}

impl SlackReadScope {
    /// The scope in the text of a `config.toml`.
    /// Test: `the_table_parses_to_the_channel_list`, `a_malformed_table_is_a_config_error`.
    pub fn parse(raw: &str) -> Result<Self, SlackReadConfigError> {
        use SlackReadConfigError as E;
        let doc: toml::Table = toml::from_str(raw).map_err(|e| {
            // The first line names the position, never a value from the file.
            let reason = e.to_string();
            E::Malformed(reason.lines().next().unwrap_or("invalid TOML").into())
        })?;
        let Some(value) = doc.get(SLACK_READ_TABLE) else {
            return Ok(Self::Unrestricted);
        };
        let table = value.as_table().ok_or(E::NotATable)?;
        if let Some(key) = table.keys().find(|key| key.as_str() != CHANNELS_KEY) {
            return Err(E::UnknownKey(key.clone()));
        }
        let list = table
            .get(CHANNELS_KEY)
            .ok_or(E::MissingChannels)?
            .as_array()
            .ok_or(E::NotAList)?;
        let mut channels = BTreeSet::new();
        for (index, entry) in list.iter().enumerate() {
            // #13538: one bad entry fails the table; no partial list survives.
            let id = entry
                .as_str()
                .filter(|id| is_channel_id(id))
                .ok_or(E::BadChannelId(index))?;
            channels.insert(id.to_string());
        }
        Ok(Self::Channels(channels))
    }

    /// The scope of `home`'s `config.toml`; an absent file is no table.
    /// Test: `for_home_reads_the_table_and_refuses_a_bad_one`.
    pub fn read(home: &AssistantHome) -> Result<Self, SlackReadConfigError> {
        match std::fs::read_to_string(home.config_path()) {
            Ok(raw) => Self::parse(&raw),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::Unrestricted),
            Err(e) => Err(SlackReadConfigError::Unreadable(e.to_string())),
        }
    }

    /// [`Self::read`], with an error logged and turned into [`Self::Refused`].
    /// Test: `for_home_reads_the_table_and_refuses_a_bad_one`.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::read(home).unwrap_or_else(|e| {
            // #13538: fail closed; a table that cannot be read reads nothing.
            tracing::warn!(
                instance = %home.id(),
                error = %e,
                "ask: [slack_read] refused; every Slack channel read is refused"
            );
            Self::Refused(e.to_string())
        })
    }

    /// Whether the scope narrows the Slack tools to the two channel reads.
    /// Test: `super::tests::slack_read_tests::slack_tools_are_wrapped_and_a_send_tool_is_not_registered`.
    pub fn restricts(&self) -> bool {
        !matches!(self, Self::Unrestricted)
    }

    /// `Ok` when `channel` may be read; otherwise the refusal.
    ///
    /// What: [`Self::Unrestricted`] admits every channel (the DM checks of
    /// [`super::slack_read`] still apply); [`Self::Channels`] admits an exact
    /// member only; [`Self::Refused`] admits none.
    /// Test: `a_channel_off_the_list_is_refused_before_any_slack_call`,
    /// `an_empty_list_reads_no_channel`, `a_refused_table_refuses_every_read_with_the_error`.
    pub fn admits(&self, channel: &str) -> Result<(), String> {
        match self {
            Self::Unrestricted => Ok(()),
            Self::Channels(listed) if listed.contains(channel) => Ok(()),
            Self::Channels(listed) if listed.is_empty() => Err(
                "refused: this assistant's [slack_read] channel list is empty, so no Slack \
                 channel can be read"
                    .to_string(),
            ),
            Self::Channels(_) => Err(format!(
                "refused: channel `{channel}` is not on this assistant's [slack_read] channel \
                 list; only the listed channels and their threads can be read"
            )),
            Self::Refused(reason) => Err(format!(
                "refused: this assistant's [slack_read] table cannot be used ({reason}); no \
                 Slack channel can be read"
            )),
        }
    }
}

/// Whether `id` has the shape of a Slack channel id: `C` (public or
/// private) or `G` (older private), then upper-case ASCII letters and digits,
/// 2 to 32 characters. A `D` (direct message) id is not one.
/// Test: `a_malformed_table_is_a_config_error`.
pub fn is_channel_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some('C' | 'G'))
        && (2..=32).contains(&id.len())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}
