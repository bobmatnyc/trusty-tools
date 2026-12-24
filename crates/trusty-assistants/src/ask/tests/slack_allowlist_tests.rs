//! The per-instance Slack read channel allowlist (#13538).
//!
//! Why: an instance whose `config.toml` has `[slack_read] channels = [...]`
//! may read only those channels and their threads. Every other channel is
//! refused with an error, no list, search or user tool is offered, and an
//! instance with no table keeps today's seven reads.
//! What: the table parser over literal TOML; fake `slack-mcp` tools behind
//! `read_only_view_with_slack`; and a stdio fixture server in an instance's
//! `[mcp]` table for the set the model is offered. Channel ids are synthetic
//! and letter-only (see `scripts/public_leak_patterns.txt`).
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::instance;
use crate::ask::slack_channels::{SlackReadConfigError, SlackReadScope};
use crate::ask::slack_read::SLACK_SERVER;
use crate::ask::tools::read_only_view_with_slack;

/// The listed channel.
const ALLOWED: &str = "CALLOWED";
/// A channel Slack lists but the table does not.
const OTHER: &str = "COTHER";
const LINK: &str = "https://example.slack.com/archives/CALLOWED/p1700000000000100";
const TS: &str = "1700000000.000100";

/// The two reads plus the listing their channel walk calls.
const READS: &[&str] = &[
    "slack_read_channel",
    "slack_read_thread",
    "slack_list_channels",
];

type Log = Arc<Mutex<Vec<Value>>>;

/// A stand-in `slack-mcp` tool answering `reply` and recording each call.
struct Fake {
    name: String,
    reply: Value,
    calls: Log,
}

#[async_trait]
impl ToolExecutor for Fake {
    fn name(&self) -> &str {
        &self.name
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.lock().unwrap().push(args);
        ToolResult::ok(self.reply.to_string())
    }
}

/// What the fake `tool` answers: a permalinked message for a read, a
/// listing naming both channels for the channel walk.
fn reply_for(tool: &str) -> Value {
    match tool {
        "slack_read_channel" | "slack_read_thread" => {
            json!({ "messages": [{ "ts": TS, "permalink": LINK }] })
        }
        "slack_list_channels" => json!({ "channels": [
            { "id": ALLOWED, "name": "summaries", "is_private": false },
            { "id": OTHER, "name": "general", "is_private": false },
        ], "next_cursor": null }),
        _ => json!({}),
    }
}

/// The ask view over fakes of `tools` held to `scope`, and one shared call log.
fn view(scope: SlackReadScope, tools: &[&str]) -> (ToolRegistry, Log) {
    let mut scratch = ToolRegistry::new();
    let calls: Log = Arc::default();
    let mut loaded = Vec::new();
    for tool in tools {
        let name = composed_name(SLACK_SERVER, tool);
        scratch.register(Arc::new(Fake {
            name: name.clone(),
            reply: reply_for(tool),
            calls: Arc::clone(&calls),
        }));
        loaded.push(name);
    }
    let view = read_only_view_with_slack(
        &scratch,
        &loaded,
        &super::unbound(),
        "izzie",
        Ok("izzie".into()),
        scope,
        // #13633: no trusty-search tool in this view.
        None,
    );
    (view.0, calls)
}

async fn call(registry: &ToolRegistry, tool: &str, args: Value) -> Result<Value, String> {
    match registry
        .dispatch(&composed_name(SLACK_SERVER, tool), args)
        .await
    {
        ToolResult::Success { text, .. } => Ok(serde_json::from_str(&text).unwrap()),
        ToolResult::Error { message, .. } => Err(message),
    }
}

fn channels(ids: &[&str]) -> SlackReadScope {
    SlackReadScope::Channels(ids.iter().map(|id| id.to_string()).collect())
}

/// No table keeps today's scope; a table is its channel set, duplicates
/// folded; `channels = []` is an empty set, which reads no channel.
#[test]
fn the_table_parses_to_the_channel_list() {
    let cases = [
        ("", SlackReadScope::Unrestricted),
        (
            "[grants]\nown_tasks = \"free\"\n",
            SlackReadScope::Unrestricted,
        ),
        (
            "[slack_read]\nchannels = [\"CALLOWED\"]\n",
            channels(&[ALLOWED]),
        ),
        (
            "[slack_read]\nchannels = [\"CALLOWED\", \"GPRIVATE\", \"CALLOWED\"]\n",
            channels(&[ALLOWED, "GPRIVATE"]),
        ),
        ("[slack_read]\nchannels = []\n", channels(&[])),
    ];
    for (raw, want) in cases {
        assert_eq!(SlackReadScope::parse(raw), Ok(want), "{raw:?}");
    }
}

/// A malformed table is an error naming the key or entry, never a silent
/// skip: each case would otherwise widen or narrow the list unseen.
#[test]
fn a_malformed_table_is_a_config_error() {
    use SlackReadConfigError as E;
    let table = |body: &str| format!("[slack_read]\n{body}\n");
    let cases = [
        ("slack_read = 1\n".to_string(), E::NotATable),
        (table(""), E::MissingChannels),
        (table("channels = \"CALLOWED\""), E::NotAList),
        (table("channels = [1]"), E::BadChannelId(0)),
        (
            table("channels = [\"CALLOWED\", \"general\"]"),
            E::BadChannelId(1),
        ),
        (table("channels = [\"DIRECT\"]"), E::BadChannelId(0)),
        (table("channels = [\"C\"]"), E::BadChannelId(0)),
        (table("channels = [\" CALLOWED\"]"), E::BadChannelId(0)),
        (table("channels = [\"\"]"), E::BadChannelId(0)),
        (
            table("channels = [\"CALLOWED\"]\nchannel = [\"COTHER\"]"),
            E::UnknownKey("channel".into()),
        ),
    ];
    for (raw, want) in cases {
        assert_eq!(SlackReadScope::parse(&raw), Err(want), "{raw:?}");
    }
    assert!(
        matches!(SlackReadScope::parse("[slack_read\n"), Err(E::Malformed(_))),
        "a file that does not parse is refused"
    );
}

/// The instance's own `config.toml`: no table is today's scope, a table is
/// its list, and a bad table refuses every read with the error.
#[test]
fn for_home_reads_the_table_and_refuses_a_bad_one() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    assert_eq!(
        SlackReadScope::for_home(&home),
        SlackReadScope::Unrestricted
    );
    std::fs::write(
        home.config_path(),
        "[slack_read]\nchannels = [\"CALLOWED\"]\n",
    )
    .unwrap();
    assert_eq!(SlackReadScope::for_home(&home), channels(&[ALLOWED]));
    std::fs::write(home.config_path(), "[slack_read]\nchannels = [\"lower\"]\n").unwrap();
    match SlackReadScope::for_home(&home) {
        SlackReadScope::Refused(reason) => {
            assert!(reason.contains("slack_read.channels[0]"), "{reason}")
        }
        other => panic!("a bad table must refuse, got {other:?}"),
    }
}

/// Acceptance 1: the listed channel's history and its thread replies read.
/// Passes before #13538 too; it pins that the list does not over-refuse.
#[tokio::test]
async fn an_allowlisted_channel_and_its_threads_are_readable() {
    let (registry, _) = view(channels(&[ALLOWED]), READS);
    let out = call(
        &registry,
        "slack_read_channel",
        json!({ "channel": ALLOWED }),
    )
    .await
    .unwrap();
    assert_eq!(out["messages"][0]["permalink"], LINK);
    let args = json!({ "channel": ALLOWED, "thread_ts": TS });
    let out = call(&registry, "slack_read_thread", args).await.unwrap();
    assert_eq!(out["messages"][0]["permalink"], LINK);
}

/// Acceptance 2: a channel Slack lists but the table does not, and a call
/// with no channel, are refused with an error before any `slack-mcp` call.
#[tokio::test]
async fn a_channel_off_the_list_is_refused_before_any_slack_call() {
    for tool in ["slack_read_channel", "slack_read_thread"] {
        for args in [
            json!({ "channel": OTHER, "thread_ts": TS }),
            json!({ "thread_ts": TS }),
            json!({ "channel": "calloweD", "thread_ts": TS }),
        ] {
            let (registry, calls) = view(channels(&[ALLOWED]), READS);
            let refused = call(&registry, tool, args.clone()).await.unwrap_err();
            assert!(refused.starts_with("refused"), "{tool} {args}: {refused}");
            assert!(refused.contains("[slack_read]"), "{tool} {args}: {refused}");
            assert!(
                calls.lock().unwrap().is_empty(),
                "{tool} {args}: no call reached slack-mcp"
            );
        }
    }
}

/// `channels = []` reads no channel: fail closed, and the refusal says why.
#[tokio::test]
async fn an_empty_list_reads_no_channel() {
    let (registry, calls) = view(channels(&[]), READS);
    let refused = call(
        &registry,
        "slack_read_channel",
        json!({ "channel": ALLOWED }),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("empty"), "{refused}");
    assert!(
        calls.lock().unwrap().is_empty(),
        "no call reached slack-mcp"
    );
}

/// A refused table offers the two reads and refuses each call with the
/// config error, so the owner sees why nothing reads.
#[tokio::test]
async fn a_refused_table_refuses_every_read_with_the_error() {
    let reason = "`slack_read.channels[0]` is not a channel id";
    let (registry, calls) = view(SlackReadScope::Refused(reason.into()), READS);
    for tool in ["slack_read_channel", "slack_read_thread"] {
        let args = json!({ "channel": ALLOWED, "thread_ts": TS });
        let refused = call(&registry, tool, args).await.unwrap_err();
        assert!(refused.contains(reason), "{tool}: {refused}");
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "no call reached slack-mcp"
    );
}

/// Acceptance 6: with no Slack server there is no Slack tool, table or not.
#[test]
fn no_slack_server_means_no_slack_tool_with_or_without_a_table() {
    for scope in [SlackReadScope::Unrestricted, channels(&[ALLOWED])] {
        let (registry, _) = view(scope.clone(), &[]);
        let prefix = composed_name(SLACK_SERVER, "");
        assert!(
            super::tool_names(&registry)
                .iter()
                .all(|name| !name.starts_with(&prefix)),
            "{scope:?}"
        );
    }
}

/// Through the ask engine: what the model is offered from a `slack-mcp`
/// stdio fixture by the instance's `config.toml`.
#[cfg(unix)]
mod offered {
    use std::path::Path;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use trusty_code::mcp::composed_name;

    use super::super::connector_scope_tests::{fixture, global, home};
    use super::super::{Scripted, text, tool_call};
    use super::OTHER;
    use crate::ask::AskEngine;
    use crate::ask::slack_read::{ALLOWLIST_TOOLS, SLACK_READ_TOOLS, SLACK_SERVER};
    use crate::assistants::AssistantHome;

    /// `[mcp]` naming the fixture as `slack-mcp` (when `script` is given), then `tail`.
    fn configure(home: &AssistantHome, script: Option<&Path>, tail: &str) {
        let server = script.map_or(String::new(), |script| {
            format!(
                "[[mcp.servers]]\nname = \"{SLACK_SERVER}\"\n[mcp.servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n\n",
                script.display().to_string()
            )
        });
        std::fs::write(home.config_path(), format!("{server}{tail}")).unwrap();
    }

    /// Run one ask whose model first makes `calls`; the sorted Slack tools
    /// the model was offered on its first request.
    async fn offered(home: AssistantHome, servers: &Path, calls: &[(&str, Value)]) -> Vec<String> {
        let mut script: Vec<_> = calls
            .iter()
            .map(|(tool, args)| tool_call(&composed_name(SLACK_SERVER, tool), args.clone()))
            .collect();
        script.push(text("ok"));
        let llm = Arc::new(Scripted::new(script));
        AskEngine::new(home, llm.clone())
            .with_mcp_config(servers)
            .ask("hi")
            .await
            .expect("the ask answers");
        let prefix = composed_name(SLACK_SERVER, "");
        let mut names: Vec<String> = llm.requests()[0]
            .tools
            .iter()
            .flatten()
            .map(|t| t.function.name.clone())
            .filter(|name| name.starts_with(&prefix))
            .collect();
        names.sort();
        names
    }

    fn composed(tools: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = tools
            .iter()
            .map(|t| composed_name(SLACK_SERVER, t))
            .collect();
        names.sort();
        names
    }

    /// Acceptance 1, 3 and 4: a table offers the two reads only, and a read
    /// of another channel never reaches the server.
    #[tokio::test]
    async fn a_table_offers_the_two_reads_and_another_channel_never_reaches_slack() {
        let tmp = tempfile::tempdir().unwrap();
        let all = trusty_channels::slack::tools::TOOL_NAMES;
        let slack = fixture(tmp.path(), "slack-listed", all);
        let servers = global(tmp.path(), &[]);
        let listed = home(tmp.path(), "listed");
        configure(
            &listed,
            Some(&slack.script),
            "[slack_read]\nchannels = [\"CALLOWED\"]\n",
        );
        let read = ("slack_read_channel", json!({ "channel": OTHER }));
        let names = offered(listed, &servers, &[read]).await;
        assert_eq!(names, composed(ALLOWLIST_TOOLS));
        assert!(slack.calls().is_empty(), "{:?}", slack.calls());
    }

    /// Acceptance 5 and 6: no table offers today's seven reads; neither
    /// table nor server offers no Slack tool.
    #[tokio::test]
    async fn no_table_keeps_seven_reads_and_no_server_offers_none() {
        let tmp = tempfile::tempdir().unwrap();
        let all = trusty_channels::slack::tools::TOOL_NAMES;
        let slack = fixture(tmp.path(), "slack-plain", all);
        let servers = global(tmp.path(), &[]);
        let plain = home(tmp.path(), "plain");
        configure(&plain, Some(&slack.script), "");
        assert_eq!(
            offered(plain, &servers, &[]).await,
            composed(SLACK_READ_TOOLS)
        );
        let bare = home(tmp.path(), "bare");
        configure(&bare, None, "");
        assert!(offered(bare, &servers, &[]).await.is_empty());
    }
}
