//! The `slack-mcp` read tools in an ask: seven reads only, no direct
//! messages, a permalink on every message (#12453).
//!
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{tool_names, unbound};
use crate::ask::slack_channels::SlackReadScope;
use crate::ask::slack_read::{
    ALLOWLIST_TOOLS, MAX_LIST_PAGES, SLACK_READ_TOOLS, SLACK_SERVER, checked_output, is_dm_entry,
};
use crate::ask::tools::{read_only_view, read_only_view_with_slack};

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
    view_in(SlackReadScope::Unrestricted, tools)
}

/// [`view`] with the Slack reads held to `scope` (#13538).
fn view_in(
    scope: SlackReadScope,
    tools: &[(&str, Value)],
) -> (ToolRegistry, Vec<Arc<Mutex<Vec<Value>>>>) {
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
    let view = read_only_view_with_slack(
        &scratch,
        &loaded,
        &unbound(),
        "izzie",
        Ok("izzie".into()),
        scope,
        // #13633: no trusty-search tool in this view.
        None,
    );
    (view.0, logs)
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

/// #13538: also with a `[slack_read]` table, which narrows the set to the
/// two channel reads, and with a refused table, which offers the same two.
#[test]
fn slack_tools_are_wrapped_and_a_send_tool_is_not_registered() {
    let all = trusty_channels::slack::tools::TOOL_NAMES;
    let tools: Vec<(&str, Value)> = all.iter().map(|t| (*t, json!({}))).collect();
    let listed = SlackReadScope::Channels(["CALLOWED".to_string()].into());
    let refused = SlackReadScope::Refused("`slack_read` is not a table".into());
    for (scope, offered) in [
        (SlackReadScope::Unrestricted, SLACK_READ_TOOLS),
        (listed, ALLOWLIST_TOOLS),
        (refused, ALLOWLIST_TOOLS),
    ] {
        let case = format!("{scope:?}");
        let (registry, _) = view_in(scope, &tools);
        let mut expected: Vec<String> = offered
            .iter()
            .map(|t| composed_name(SLACK_SERVER, t))
            .collect();
        expected.sort();
        assert_eq!(tool_names(&registry), expected, "{case}");
        assert!(
            !registry.contains(&composed_name(SLACK_SERVER, "slack_send_message")),
            "{case}"
        );
        // #12453: a canvas shared only in a DM cannot be told apart yet.
        assert!(
            !registry.contains(&composed_name(SLACK_SERVER, "slack_read_canvas")),
            "{case}"
        );
    }
}

// See #12453: the scripted channel walk and the real slack-mcp projections.

/// A `slack_list_channels` stand-in whose answer depends on the call's args.
type Script = Arc<dyn Fn(&Value) -> ToolResult + Send + Sync>;

struct Scripted {
    name: String,
    script: Script,
    calls: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolExecutor for Scripted {
    fn name(&self) -> &str {
        &self.name
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {} } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.lock().unwrap().push(args.clone());
        (self.script)(&args)
    }
}

type Log = Arc<Mutex<Vec<Value>>>;

/// The ask view over a `read_tool` answering one permalinked message and a
/// scripted `slack_list_channels`; returns the read and list call logs.
fn scripted_view(read_tool: &str, script: Script) -> (ToolRegistry, Log, Log) {
    let mut scratch = ToolRegistry::new();
    let read_name = composed_name(SLACK_SERVER, read_tool);
    let list_name = composed_name(SLACK_SERVER, "slack_list_channels");
    let read_log: Log = Arc::default();
    let list_log: Log = Arc::default();
    scratch.register(Arc::new(Fake {
        name: read_name.clone(),
        reply: json!({ "messages": [{ "ts": "1700000000.000100", "permalink": LINK }] }),
        calls: Arc::clone(&read_log),
    }));
    scratch.register(Arc::new(Scripted {
        name: list_name.clone(),
        script,
        calls: Arc::clone(&list_log),
    }));
    let view = read_only_view(
        &scratch,
        &[read_name, list_name],
        &unbound(),
        "izzie",
        Ok("izzie".into()),
    )
    .0;
    (view, read_log, list_log)
}

fn page(ids: &[&str], next: Option<&str>) -> ToolResult {
    let channels: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "id": id, "name": "team", "is_private": false }))
        .collect();
    ToolResult::ok(json!({ "channels": channels, "next_cursor": next }).to_string())
}

#[tokio::test]
async fn the_channel_walk_refuses_unless_a_listed_page_names_the_channel() {
    let target = "CEXAMPLEAAA";
    let cases: Vec<(&str, Script, bool, usize)> = vec![
        (
            "list error",
            Arc::new(|_| ToolResult::err("boom")),
            false,
            1,
        ),
        (
            "non-JSON page",
            Arc::new(|_| ToolResult::ok("not json")),
            false,
            1,
        ),
        (
            "page without channels",
            Arc::new(|_| ToolResult::ok(json!({ "ok": true }).to_string())),
            false,
            1,
        ),
        (
            "found on page 2",
            Arc::new(move |args: &Value| match args.get("cursor") {
                Some(_) => page(&[target], None),
                None => page(&["CEXAMPLEABA"], Some("page2")),
            }),
            true,
            2,
        ),
        (
            "pages exhausted",
            Arc::new(|_| page(&["CEXAMPLEABA"], Some("more"))),
            false,
            MAX_LIST_PAGES,
        ),
    ];
    for (case, script, allowed, list_calls) in cases {
        let (registry, read_log, list_log) = scripted_view("slack_read_channel", script);
        let out = call(
            &registry,
            "slack_read_channel",
            json!({ "channel": target }),
        )
        .await;
        assert_eq!(list_log.lock().unwrap().len(), list_calls, "{case}");
        if allowed {
            assert_eq!(out.unwrap()["messages"][0]["permalink"], LINK, "{case}");
            assert_eq!(read_log.lock().unwrap().len(), 1, "{case}");
        } else {
            let refused = out.unwrap_err();
            assert!(refused.starts_with("refused"), "{case}: {refused}");
            assert!(read_log.lock().unwrap().is_empty(), "{case}: no read call");
        }
    }
}

#[tokio::test]
async fn a_thread_in_a_listed_mpim_is_refused() {
    let script: Script = Arc::new(|_| {
        ToolResult::ok(
            json!({ "channels": [{ "id": "CEXAMPLEACA", "name": "team-chat",
                    "is_private": true, "is_mpim": true }], "next_cursor": null })
            .to_string(),
        )
    });
    let (registry, read_log, _) = scripted_view("slack_read_thread", script);
    let args = json!({ "channel": "CEXAMPLEACA", "thread_ts": "1700000000.000100" });
    let refused = call(&registry, "slack_read_thread", args)
        .await
        .unwrap_err();
    assert!(refused.contains("group DMs"), "{refused}");
    assert!(
        read_log.lock().unwrap().is_empty(),
        "the mpim thread was never read"
    );
}

/// Serve `conversations` and `search` as Slack's `conversations.list` and
/// `search.messages` on a loopback port; returns the base URL.
async fn slack_stub(conversations: Value, search: Value) -> String {
    use axum::{Json, Router, routing::any};
    let app = Router::new()
        .route(
            "/conversations.list",
            any(move || {
                let body = conversations.clone();
                async move { Json(body) }
            }),
        )
        .route(
            "/search.messages",
            any(move || {
                let body = search.clone();
                async move { Json(body) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn real_projections_carry_the_flags_that_drop_an_unnamed_mpim_and_an_im() {
    let general = json!({ "id": "CEXAMPLEAAA", "name": "general", "is_private": false,
        "is_im": false, "is_mpim": false });
    let mpim = json!({ "id": "CEXAMPLEADA", "name": "team-chat", "is_private": true,
        "is_im": false, "is_mpim": true });
    let im = json!({ "id": "DEXAMPLEAEA", "user": "UEXAMPLEAFA", "is_private": true,
        "is_im": true, "is_mpim": false });
    let matched = |channel: &Value| {
        json!({ "channel": channel, "user": "UEXAMPLEAFA", "ts": "1700000000.000100",
            "text": "hello", "permalink": LINK })
    };
    let im_match = json!({ "id": "DEXAMPLEAEA", "name": "UEXAMPLEAFA", "is_im": true });
    let base = slack_stub(
        json!({ "ok": true, "channels": [general, mpim, im] }),
        json!({ "ok": true, "messages": { "matches": [
            matched(&general), matched(&mpim), matched(&im_match),
        ]}}),
    )
    .await;
    let client = trusty_channels::slack::api::client::BaseClient::with_endpoint_tokens(
        base,
        Some("xoxb-test".into()),
        Some("xoxp-test".into()),
    )
    .unwrap();
    let cases = [
        ("slack_list_channels", json!({}), "channels", "id"),
        (
            "slack_search_channels",
            json!({ "query": "" }),
            "channels",
            "id",
        ),
        (
            "slack_search_messages",
            json!({ "query": "hello" }),
            "matches",
            "channel_id",
        ),
    ];
    for (tool, args, key, id_key) in cases {
        let raw = trusty_channels::slack::handlers::dispatch(&client, tool, args)
            .await
            .unwrap();
        // The mpim's name has no `mpdm-` prefix, so only its flag can drop it.
        let projected: Vec<&Value> = raw[key].as_array().unwrap().iter().collect();
        assert_eq!(projected.len(), 3, "{tool}: Slack's three conversations");
        let projected_mpim = projected
            .iter()
            .find(|entry| entry[id_key] == "CEXAMPLEADA")
            .unwrap();
        assert_eq!(projected_mpim["is_mpim"], true, "{tool}");
        let checked: Value =
            serde_json::from_str(&checked_output(tool, &raw.to_string()).unwrap()).unwrap();
        let kept: Vec<&str> = checked[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry[id_key].as_str().unwrap())
            .collect();
        assert_eq!(kept, ["CEXAMPLEAAA"], "{tool}");
    }
}
