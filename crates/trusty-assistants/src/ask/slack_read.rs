//! The ask engine's Slack read tools: seven `slack-mcp` reads, with direct
//! messages kept out (#12453).
//!
//! Why: an instance whose `[mcp]` table lists `slack-mcp` may read Slack, but
//! never a direct message (DM) or group DM (mpim). The check sits on the ask
//! side, so `slack-mcp` and the Slack bot keep their behaviour for every other
//! consumer.
//! What: [`wrap`] replaces each allowlisted `slack-mcp` tool with a
//! [`SlackReadTool`] that forwards to the real tool and:
//! - refuses, before the call, a `channel`/`channel_id` argument that names a
//!   DM, and a `slack_list_channels` `types` asking for `im` or `mpim`;
//! - reads a channel or thread only when `slack_list_channels` (which lists
//!   public and private channels, never DMs) lists that channel;
//! - drops every listed or matched conversation that [`is_dm_entry`] flags;
//! - requires a `https://` permalink on every message it returns
//!   (`slack-mcp serve --permalinks` supplies them).
//!
//! The DM rule ([`is_dm_entry`]): a conversation is a DM when its id starts
//! with `D` (a 1:1 DM), its name starts with `mpdm-` (Slack's name for every
//! group DM), or Slack marks it `is_im`/`is_mpim` (`slack-mcp`'s channel
//! listings and search matches carry both flags when Slack sends them, so a
//! group DM without an `mpdm-` name is still caught). An entry with no id is
//! treated as a DM. Any output the wrapper cannot parse or check fails the
//! call; nothing passes unchecked.
//!
//! `slack_read_canvas` is not registered: a canvas shared only in a DM cannot
//! be told apart yet.
//!
//! #13538: an instance with a `[slack_read]` table ([`SlackReadScope`]) is
//! offered [`ALLOWLIST_TOOLS`] only, and each refuses a channel off the list
//! before any `slack-mcp` call; the DM checks above still run.
//! Test: `super::tests::slack_read_tests` — the whole module;
//! `super::tests::slack_allowlist_tests` — the channel allowlist.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::slack_channels::SlackReadScope;

/// The `servers.toml` / `[mcp]` name of the Slack MCP server.
pub const SLACK_SERVER: &str = "slack-mcp";

/// The seven read tools an instance may call on [`SLACK_SERVER`].
pub const SLACK_READ_TOOLS: &[&str] = &[
    "slack_search_messages",
    "slack_read_channel",
    "slack_read_thread",
    "slack_search_channels",
    "slack_list_channels",
    "slack_search_users",
    "slack_get_user",
];

/// The two reads an instance with a `[slack_read]` table is offered (#13538).
pub const ALLOWLIST_TOOLS: &[&str] = &[READ_CHANNEL, READ_THREAD];

/// The message search; only its success backs a Slack search count (#13309).
pub(crate) const SEARCH_MESSAGES: &str = "slack_search_messages";
const READ_CHANNEL: &str = "slack_read_channel";
const READ_THREAD: &str = "slack_read_thread";
const SEARCH_CHANNELS: &str = "slack_search_channels";
const LIST_CHANNELS: &str = "slack_list_channels";

/// Page size and page bound of the channel walk behind a read.
const LIST_PAGE_LIMIT: i64 = 1000;
pub(crate) const MAX_LIST_PAGES: usize = 20;

/// Whether a conversation entry is a DM or group DM (see the module doc).
/// Test: `super::tests::slack_read_tests::the_dm_rule_covers_ims_and_mpims`,
/// `super::tests::slack_read_tests::real_projections_carry_the_flags_that_drop_an_unnamed_mpim_and_an_im`.
pub fn is_dm_entry(entry: &Value, id_key: &str, name_key: &str) -> bool {
    let Some(id) = entry
        .get(id_key)
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return true;
    };
    let name = entry.get(name_key).and_then(Value::as_str).unwrap_or("");
    let flagged = |key: &str| entry.get(key).and_then(Value::as_bool) == Some(true);
    id.starts_with('D') || name.starts_with("mpdm-") || flagged("is_im") || flagged("is_mpim")
}

/// The reason to refuse `args` before the call, if any.
/// Test: `super::tests::slack_read_tests::a_dm_channel_argument_is_refused_before_the_call`.
fn refusal(tool: &str, args: &Value) -> Option<String> {
    for key in ["channel", "channel_id"] {
        if let Some(channel) = args.get(key).and_then(Value::as_str)
            && (channel.starts_with('D') || channel.starts_with("mpdm-"))
        {
            return Some(format!(
                "refused: `{key}` {channel} is a direct message; this assistant cannot read \
                 direct messages or group DMs"
            ));
        }
    }
    let types = args.get("types").and_then(Value::as_str).unwrap_or("");
    if tool == LIST_CHANNELS && types.split(',').any(|t| matches!(t.trim(), "im" | "mpim")) {
        return Some(
            "refused: `types` may not include `im` or `mpim`; this assistant cannot list \
             direct messages or group DMs"
                .to_string(),
        );
    }
    None
}

/// Drop the DM entries of the `key` array of `out` and fix its `count`.
fn drop_dms(out: &mut Value, key: &str, id_key: &str, name_key: &str) -> Result<(), String> {
    let list = out
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| format!("refused: the Slack answer has no `{key}` list to check"))?;
    list.retain(|entry| !is_dm_entry(entry, id_key, name_key));
    let kept = list.len();
    if out.get("count").is_some() {
        out["count"] = json!(kept);
    }
    Ok(())
}

/// Whether `value` carries a `https://` `permalink`.
fn has_permalink(value: &Value) -> bool {
    value
        .get("permalink")
        .and_then(Value::as_str)
        .is_some_and(|link| link.starts_with("https://"))
}

/// The checked form of one successful tool answer, or why it is refused.
/// Test: `super::tests::slack_read_tests::dm_results_are_dropped_from_search_and_listings`,
/// `super::tests::slack_read_tests::a_read_without_permalinks_is_refused`.
pub fn checked_output(tool: &str, text: &str) -> Result<String, String> {
    let mut out: Value = serde_json::from_str(text).map_err(|_| {
        "refused: the Slack answer is not JSON, so it cannot be checked".to_string()
    })?;
    match tool {
        SEARCH_MESSAGES => drop_dms(&mut out, "matches", "channel_id", "channel_name")?,
        LIST_CHANNELS | SEARCH_CHANNELS => drop_dms(&mut out, "channels", "id", "name")?,
        READ_CHANNEL | READ_THREAD => {
            let messages = out
                .get("messages")
                .and_then(Value::as_array)
                .ok_or("refused: the Slack answer has no `messages` list to check")?;
            if !messages.iter().all(has_permalink) {
                return Err(MISSING_PERMALINKS.to_string());
            }
        }
        _ => {}
    }
    Ok(out.to_string())
}

const MISSING_PERMALINKS: &str = "refused: slack-mcp returned a message without a permalink; \
     start it with `serve --permalinks`";

/// State the wrappers of one registry share.
struct Shared {
    /// The real `slack-mcp` tools.
    inner: ToolRegistry,
    /// Channels a listing has shown to be public or private, not DMs.
    readable: Mutex<HashSet<String>>,
    /// The instance's `[slack_read]` channel allowlist (#13538).
    scope: SlackReadScope,
}

/// One `slack-mcp` read tool with the DM checks around it.
pub struct SlackReadTool {
    name: String,
    tool: &'static str,
    schema: Value,
    shared: Arc<Shared>,
}

impl SlackReadTool {
    /// Whether `channel` is listed as a public or private channel.
    ///
    /// What: walks `slack_list_channels` pages (default types, never DMs)
    /// until it finds `channel`, caching what it saw. A failed or unparsable
    /// page, or no match within [`MAX_LIST_PAGES`], refuses the read.
    /// Test: `super::tests::slack_read_tests::an_mpim_channel_is_not_readable`,
    /// `super::tests::slack_read_tests::the_channel_walk_refuses_unless_a_listed_page_names_the_channel`,
    /// `super::tests::slack_read_tests::a_thread_in_a_listed_mpim_is_refused`.
    async fn ensure_readable(&self, channel: &str) -> Result<(), String> {
        if self
            .shared
            .readable
            .lock()
            .is_ok_and(|seen| seen.contains(channel))
        {
            return Ok(());
        }
        let not_listed = || {
            format!(
                "refused: {channel} is not a public or private channel this assistant can \
                 list; direct messages and group DMs cannot be read"
            )
        };
        let list = composed_name(SLACK_SERVER, LIST_CHANNELS);
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut args = json!({ "limit": LIST_PAGE_LIMIT });
            if let Some(cursor) = &cursor {
                args["cursor"] = json!(cursor);
            }
            let text = match self.shared.inner.dispatch(&list, args).await {
                ToolResult::Success { text, .. } => text,
                ToolResult::Error { message, .. } => {
                    return Err(format!(
                        "{}: the channel list failed: {message}",
                        not_listed()
                    ));
                }
            };
            let page: Value = serde_json::from_str(&text).map_err(|_| not_listed())?;
            let channels = page
                .get("channels")
                .and_then(Value::as_array)
                .ok_or_else(not_listed)?;
            let ids: Vec<String> = channels
                .iter()
                .filter(|entry| !is_dm_entry(entry, "id", "name"))
                .filter_map(|entry| entry.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            let hit = ids.iter().any(|id| id == channel);
            if let Ok(mut seen) = self.shared.readable.lock() {
                seen.extend(ids);
            }
            if hit {
                return Ok(());
            }
            match page.get("next_cursor").and_then(Value::as_str) {
                Some(next) if !next.is_empty() => cursor = Some(next.to_string()),
                _ => break,
            }
        }
        Err(not_listed())
    }
}

#[async_trait]
impl ToolExecutor for SlackReadTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Refuse, check readability, forward, then check the answer.
    /// Test: `super::tests::slack_read_tests` — the whole module.
    async fn execute(&self, args: Value) -> ToolResult {
        if let Some(reason) = refusal(self.tool, &args) {
            return ToolResult::err(reason);
        }
        if matches!(self.tool, READ_CHANNEL | READ_THREAD) {
            let channel = args.get("channel").and_then(Value::as_str).unwrap_or("");
            // #13538: the instance's channel list, before any Slack call.
            if let Err(reason) = self.shared.scope.admits(channel) {
                return ToolResult::err(reason);
            }
            if let Err(reason) = self.ensure_readable(channel).await {
                return ToolResult::err(reason);
            }
        } else if self.shared.scope.restricts() {
            // #13538: `wrap` never registers it; refuse rather than trust that.
            return ToolResult::err(format!(
                "refused: {} is not offered to an assistant with a [slack_read] channel list",
                self.tool
            ));
        }
        match self.shared.inner.dispatch(&self.name, args).await {
            ToolResult::Success { text, .. } => match checked_output(self.tool, &text) {
                Ok(checked) => ToolResult::ok(checked),
                Err(reason) => ToolResult::err(reason),
            },
            error => error,
        }
    }
}

/// Split `kept` into the names registered as-is and the wrapped Slack tools.
///
/// What: every `slack-mcp` read tool in `kept` becomes a [`SlackReadTool`]
/// over a registry of the real Slack tools from `scratch`; a Slack tool with
/// no schema in `scratch` is dropped. #13538: when `scope` restricts, only
/// [`ALLOWLIST_TOOLS`] are wrapped and the other reads are dropped, never
/// registered bare.
/// Test: `super::tests::slack_read_tests::slack_tools_are_wrapped_and_a_send_tool_is_not_registered`,
/// `super::tests::slack_allowlist_tests::no_slack_server_means_no_slack_tool_with_or_without_a_table`.
pub(crate) fn wrap(
    scratch: &ToolRegistry,
    kept: Vec<String>,
    scope: SlackReadScope,
) -> (Vec<String>, Vec<Arc<dyn ToolExecutor>>) {
    let all: Vec<(String, &'static str)> = SLACK_READ_TOOLS
        .iter()
        .map(|tool| (composed_name(SLACK_SERVER, tool), *tool))
        .filter(|(name, _)| kept.contains(name))
        .collect();
    let plain = kept
        .into_iter()
        .filter(|name| !all.iter().any(|(slack_name, _)| slack_name == name))
        .collect();
    let slack: Vec<(String, &'static str)> = all
        .into_iter()
        .filter(|(_, tool)| !scope.restricts() || ALLOWLIST_TOOLS.contains(tool))
        .collect();
    let mut inner_names: Vec<String> = slack.iter().map(|(name, _)| name.clone()).collect();
    inner_names.push(composed_name(SLACK_SERVER, LIST_CHANNELS));
    let shared = Arc::new(Shared {
        inner: scratch.gated(&inner_names),
        readable: Mutex::new(HashSet::new()),
        scope,
    });
    let wrapped = slack
        .into_iter()
        .filter_map(|(name, tool)| {
            let schema = scratch.schema_for(&name)?;
            let wrapped: Arc<dyn ToolExecutor> = Arc::new(SlackReadTool {
                name,
                tool,
                schema,
                shared: Arc::clone(&shared),
            });
            Some(wrapped)
        })
        .collect();
    (plain, wrapped)
}
