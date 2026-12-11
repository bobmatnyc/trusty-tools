//! `tm channels routes list|add|remove` (#10119).
//!
//! Why: the channel routing table needs a CLI; a change to it goes through
//! a PR the owner approves (#8454).
//! What: [`ChannelsAction`] and [`RoutesAction`]; the handler is
//! `commands::channels_routes`.
//! Test: `cli_parses_channels_routes_10119`.

use std::path::PathBuf;

use clap::Subcommand;
use trusty_channels::policy::{Channel, MessageKind};

/// Actions for `tm channels`.
#[derive(Debug, Subcommand)]
pub(crate) enum ChannelsAction {
    /// Show or change the channel routing table.
    Routes {
        /// Routes action to perform.
        #[command(subcommand)]
        action: RoutesAction,
    },
}

/// Actions for `tm channels routes`.
///
/// Why: `add` and `remove` edit a project's `.trusty-channels/routes.toml`
/// on a branch only; the change takes effect once a PR merges it.
/// What: `list` prints the routes in effect; `add` and `remove` write and
/// log a pending change.
/// Test: `cli_parses_channels_routes_10119`.
#[derive(Debug, Subcommand)]
pub(crate) enum RoutesAction {
    /// Print the routing table in effect.
    List,
    /// Add a route on the current branch; it takes effect after its PR merges.
    Add {
        /// Project directory (its repo's top level); defaults to the cwd.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Channel: gchat, slack or telegram.
        #[arg(long, value_parser = parse_channel)]
        channel: Channel,
        /// Route name, `[A-Za-z0-9_-]+`.
        #[arg(long)]
        name: String,
        /// The one recipient: an email, a Slack user ID or a Telegram chat id.
        #[arg(long)]
        recipient: String,
        /// Allowed kinds: question, review_notice (gchat only).
        #[arg(long = "kind", value_parser = parse_kind, default_value = "question")]
        kinds: Vec<MessageKind>,
    },
    /// Remove a route on the current branch; it takes effect after its PR merges.
    Remove {
        /// Project directory (its repo's top level); defaults to the cwd.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Channel: gchat, slack or telegram.
        #[arg(long, value_parser = parse_channel)]
        channel: Channel,
        /// Route name.
        #[arg(long)]
        name: String,
    },
}

fn parse_channel(s: &str) -> Result<Channel, String> {
    Channel::ALL
        .into_iter()
        .find(|c| c.as_str() == s)
        .ok_or_else(|| format!("unknown channel {s:?}; expected gchat, slack or telegram"))
}

fn parse_kind(s: &str) -> Result<MessageKind, String> {
    MessageKind::ALL
        .into_iter()
        .find(|k| k.as_str() == s)
        .ok_or_else(|| format!("unknown kind {s:?}; expected question, review_notice or result"))
}
