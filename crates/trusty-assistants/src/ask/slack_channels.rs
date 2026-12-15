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
    pub fn parse(_raw: &str) -> Result<Self, SlackReadConfigError> {
        // #13538: stub for the red commit.
        Ok(Self::Unrestricted)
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
        Self::read(home).unwrap_or_else(|e| Self::Refused(e.to_string()))
    }

    /// Whether the scope narrows the Slack tools to the two channel reads.
    pub fn restricts(&self) -> bool {
        false
    }

    /// `Ok` when `channel` may be read; otherwise the refusal.
    /// Test: `a_channel_off_the_list_is_refused_before_any_slack_call`.
    pub fn admits(&self, _channel: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Whether `id` has the shape of a Slack channel id.
pub fn is_channel_id(_id: &str) -> bool {
    true
}
