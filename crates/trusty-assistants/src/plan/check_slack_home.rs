//! Which assistant may have a Slack check (#12800).
//!
//! Why: a check runs with nobody watching and posts what it read into its
//! assistant's chat, so only the one assistant the owner names may read Slack
//! this way.
//! What: [`server`] is the one rule, used at save and at every run, before
//! anything is started. The home's `config.toml` has `[slack_check]` with
//! `enabled = true`, its own `[mcp].servers` lists an enabled `slack-mcp`, and
//! no other home has a `[slack_check]` table, whatever it says. A settings
//! file of any home that cannot be read or parsed refuses. No refusal quotes a
//! file: `[mcp]` can hold a token.
//! Test: `super::tests::check_slack_tick_tests::a_home_that_may_not_check_slack_is_refused_with_no_call`.

use std::io::ErrorKind;

use trusty_mcp::config::McpServerConfig;

use super::tick::homes_under;
use crate::ask::slack_channels::SlackReadScope;
use crate::ask::slack_read::SLACK_SERVER;
use crate::assistants::AssistantHome;
use crate::assistants::mcp::read_overrides;

/// The table that turns the check on.
const TABLE: &str = "slack_check";

/// What a home's settings say of the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    No,
    Off,
    On,
}

/// The `[slack_check]` table of `home`; an absent file has none.
fn holds(home: &AssistantHome) -> Result<Holds, String> {
    let unread = || {
        format!(
            "the settings of assistant `{}` could not be read, so nothing says which \
             assistant may check Slack",
            home.id()
        )
    };
    let raw = match std::fs::read_to_string(home.config_path()) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Holds::No),
        Err(_) => return Err(unread()),
    };
    let document: toml::Value = toml::from_str(&raw).map_err(|_| unread())?;
    let Some(table) = document.get(TABLE) else {
        return Ok(Holds::No);
    };
    match table.get("enabled").and_then(toml::Value::as_bool) {
        Some(true) => Ok(Holds::On),
        _ => Ok(Holds::Off),
    }
}

/// The Slack server a check of `home` may start, or why it may not.
///
/// What: see the module doc. The home's own entry is the effective one: an
/// entry in `[mcp].servers` replaces a global server of that name.
pub(crate) fn server(home: &AssistantHome) -> Result<McpServerConfig, String> {
    if holds(home)? != Holds::On {
        return Err(format!(
            "this assistant may not check Slack: its config.toml has no [{TABLE}] table with \
             enabled = true"
        ));
    }
    let root = (home.path().parent()).ok_or("the assistant homes could not be listed")?;
    for other in homes_under(root).map_err(|_| "the assistant homes could not be listed")? {
        if other.id() != home.id() && holds(&other)? != Holds::No {
            return Err(format!(
                "assistant `{}` has a [{TABLE}] table too; only one assistant may",
                other.id()
            ));
        }
    }
    let read = read_overrides(home);
    if read.error.is_some() {
        return Err("the [mcp] table of this assistant is not valid".to_string());
    }
    let mut servers = read.overrides.servers.into_iter();
    servers
        .find(|s| s.name == SLACK_SERVER && s.enabled)
        .ok_or_else(|| {
            format!("this assistant has no Slack connection: its [mcp] servers list no enabled `{SLACK_SERVER}`")
        })
}

/// The channels `home` may read at all: its `[slack_read]` list when it has
/// one (#13538).
/// Test: `super::tests::check_slack_tick_tests::the_slack_read_list_narrows_the_check`.
pub(super) fn scope(home: &AssistantHome) -> Result<SlackReadScope, String> {
    SlackReadScope::read(home)
        .map_err(|_| "the [slack_read] table of this assistant is not valid".to_string())
}

/// Whether `home` may have a Slack check; for the save.
pub(crate) fn allowed(home: &AssistantHome) -> Result<(), String> {
    server(home)?;
    scope(home).map(drop)
}
