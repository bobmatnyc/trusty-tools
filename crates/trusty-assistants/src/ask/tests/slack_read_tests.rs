//! The `slack-mcp` read tools in an ask: seven reads only, no direct
//! messages, a permalink on every message (#12453).
//!
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::tool_names;
use crate::ask::slack_read::{SLACK_READ_TOOLS, SLACK_SERVER, checked_output, is_dm_entry};
use crate::ask::tools::read_only_view;

const LINK: &str = "https://example.slack.com/archives/C1/p1700000000000100";

/// A stand-in `slack-mcp` tool answering `reply` and recording each call.
struct Fake {
    name: String,
    reply: Value,
    calls: Arc<Mutex<Vec<Value>>>,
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

/// The ask view of a scratch registry holding `tools` (`(tool, reply)`), and
/// each tool's call log.
fn view(tools: &[(&str, Value)]) -> (ToolRegistry, Vec<Arc<Mutex<Vec<Value>>>>) {
    let mut scratch = ToolRegistry::new();
    let mut loaded = Vec::new();
    let mut logs = Vec::new();
    for (tool, reply) in tools {
        let name = composed_name(SLACK_SERVER, tool);
        let calls = Arc::new(Mutex::new(Vec::new()));
        scratch.register(Arc::new(Fake {
            name: name.clone(),
            reply: reply.clone(),
            calls: Arc::clone(&calls),
        }));
        loaded.push(name);
        logs.push(calls);
    }
    (read_only_view(&scratch, &loaded).0, logs)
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

fn listing() -> Value {
    json!({ "channels": [
        { "id": "C1", "name": "general", "is_private": false },
        { "id": "G1", "name": "mpdm-ann--bo-1", "is_private": true },
        { "id": "D1", "name": "", "is_private": true },
    ], "next_cursor": null })
}

#[test]
fn the_dm_rule_covers_ims_and_mpims() {
    let dm = |entry: Value| is_dm_entry(&entry, "id", "name");
    assert!(dm(json!({ "id": "D123", "name": "U9" })), "1:1 DM id");
    assert!(
        dm(json!({ "id": "G123", "name": "mpdm-ann--bo-1" })),
        "mpim name"
    );
    assert!(
        dm(json!({ "id": "C123", "name": "x", "is_mpim": true })),
        "is_mpim flag"
    );
    assert!(
        dm(json!({ "id": "C123", "name": "x", "is_im": true })),
        "is_im flag"
    );
    assert!(dm(json!({ "name": "general" })), "no id fails closed");
    assert!(!dm(json!({ "id": "C123", "name": "general" })));
    assert!(!dm(
        json!({ "id": "G123", "name": "private-team", "is_private": true })
    ));
}

#[tokio::test]
async fn a_dm_channel_argument_is_refused_before_the_call() {
    let (registry, logs) = view(&[
        ("slack_read_thread", json!({})),
        ("slack_list_channels", listing()),
    ]);
    let args = json!({ "channel": "D123", "thread_ts": "1.1" });
    let refused = call(&registry, "slack_read_thread", args)
        .await
        .unwrap_err();
    assert!(refused.contains("direct message"), "{refused}");
    let refused = call(
        &registry,
        "slack_list_channels",
        json!({ "types": "public_channel, mpim" }),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("mpim"), "{refused}");
    assert!(
        logs.iter().all(|log| log.lock().unwrap().is_empty()),
        "no call reached slack-mcp"
    );
}

#[tokio::test]
async fn an_mpim_channel_is_not_readable() {
    let read =
        json!({ "channel": "C1", "messages": [{ "ts": "1700000000.000100", "permalink": LINK }] });
    let (registry, logs) = view(&[
        ("slack_read_channel", read),
        ("slack_list_channels", listing()),
    ]);
    let refused = call(&registry, "slack_read_channel", json!({ "channel": "G1" }))
        .await
        .unwrap_err();
    assert!(refused.contains("group DMs"), "{refused}");
    assert!(
        logs[0].lock().unwrap().is_empty(),
        "the mpim was never read"
    );

    let out = call(&registry, "slack_read_channel", json!({ "channel": "C1" }))
        .await
        .unwrap();
    assert_eq!(out["messages"][0]["permalink"], LINK);
}

#[test]
fn dm_results_are_dropped_from_search_and_listings() {
    let search = json!({ "query": "q", "count": 3, "matches": [
        { "channel_id": "C1", "channel_name": "general", "permalink": LINK },
        { "channel_id": "D1", "channel_name": "U9", "permalink": LINK },
        { "channel_id": "G1", "channel_name": "mpdm-ann--bo-1", "permalink": LINK },
    ]});
    let out: Value = serde_json::from_str(
        &checked_output("slack_search_messages", &search.to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(out["count"], 1);
    assert_eq!(out["matches"][0]["channel_id"], "C1");

    for tool in ["slack_list_channels", "slack_search_channels"] {
        let out: Value =
            serde_json::from_str(&checked_output(tool, &listing().to_string()).unwrap()).unwrap();
        let ids: Vec<&str> = out["channels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["C1"], "{tool}");
    }
}

#[test]
fn a_read_without_permalinks_is_refused() {
    let without = json!({ "messages": [{ "ts": "1.1" }] }).to_string();
    let with = json!({ "messages": [{ "ts": "1.1", "permalink": LINK }] }).to_string();
    for tool in ["slack_read_channel", "slack_read_thread"] {
        assert!(checked_output(tool, &without).is_err(), "{tool}");
        assert!(checked_output(tool, &with).is_ok(), "{tool}");
    }
    // An answer that cannot be checked never passes.
    assert!(checked_output("slack_search_messages", "not json").is_err());
    assert!(checked_output("slack_list_channels", "{}").is_err());
}

#[test]
fn slack_tools_are_wrapped_and_a_send_tool_is_not_registered() {
    let all = trusty_channels::slack::tools::TOOL_NAMES;
    let tools: Vec<(&str, Value)> = all.iter().map(|t| (*t, json!({}))).collect();
    let (registry, _) = view(&tools);
    let mut expected: Vec<String> = SLACK_READ_TOOLS
        .iter()
        .map(|t| composed_name(SLACK_SERVER, t))
        .collect();
    expected.sort();
    assert_eq!(tool_names(&registry), expected);
    assert!(!registry.contains(&composed_name(SLACK_SERVER, "slack_send_message")));
    // #12453: a canvas shared only in a DM cannot be told apart yet.
    assert!(!registry.contains(&composed_name(SLACK_SERVER, "slack_read_canvas")));
}
