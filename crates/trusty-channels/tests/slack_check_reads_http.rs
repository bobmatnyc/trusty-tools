//! `slack-mcp serve --read-details` and `--no-rate-limit-retry` against a
//! loopback server (#12800).
//!
//! Why: a recurring check needs more fields and no waiting; every other
//! consumer must see the old answers and the old retries.
//! What: drives `dispatch` and `handle_message` with a client that has the
//! flags or not. Every ID and text is invented.
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use trusty_channels::slack::api::client::BaseClient;
use trusty_channels::slack::handlers::dispatch;
use trusty_channels::slack::server::{handle_message, AppState, RATE_LIMITED};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> BaseClient {
    BaseClient::with_endpoint(server.uri(), Some("test-token".to_string())).unwrap()
}

async fn mount(server: &MockServer, slack_method: &str, body: Value) {
    Mock::given(path(format!("/{slack_method}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// A server whose answers hold every field, the new ones among them.
async fn full() -> MockServer {
    let server = MockServer::start().await;
    let messages = json!([
        {
            "type": "message", "user": "U1", "ts": "1700000000.000100",
            "text": "<!channel> one & two", "bot_id": "B7",
            "subtype": "bot_message", "thread_ts": "1700000000.000100",
            "reply_count": 3, "edited": { "user": "U1", "ts": "1700000009.000000" },
            "username": "Sample Bot"
        },
        { "type": "message", "user": "U2", "ts": "1700000001.000200", "text": "plain" },
    ]);
    let page = json!({ "ok": true, "messages": messages, "has_more": false });
    mount(&server, "conversations.history", page.clone()).await;
    mount(&server, "conversations.replies", page).await;
    let channels = json!([
        {
            "id": "C1", "name": "a<b>", "is_private": false, "is_member": true,
            "is_archived": true
        },
        { "id": "C2", "name": "plain" },
    ]);
    let list = json!({ "ok": true, "channels": channels });
    mount(&server, "conversations.list", list).await;
    let who = json!({
        "ok": true, "url": "https://example.com/", "user": "sample",
        "user_id": "U7", "bot_id": "B7"
    });
    mount(&server, "auth.test", who).await;
    server
}

/// The three tools this change touches, with arguments.
fn calls() -> [(&'static str, Value); 3] {
    let thread = json!({ "channel": "C1", "thread_ts": "1700000000.000100" });
    [
        ("slack_list_channels", json!({})),
        ("slack_read_channel", json!({ "channel": "C1" })),
        ("slack_read_thread", thread),
    ]
}

/// The paths the server was asked for, in order.
async fn asked(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap();
    requests.iter().map(|r| r.url.path().to_string()).collect()
}

#[tokio::test]
async fn the_answers_without_the_flag_are_the_old_ones_byte_for_byte() {
    let server = full().await;
    let client = client(&server);
    let messages = json!([
        {
            "user": "U1", "ts": "1700000000.000100",
            "text": "&lt;!channel&gt; one &amp; two"
        },
        { "user": "U2", "ts": "1700000001.000200", "text": "plain" },
    ]);
    let want = [
        json!({
            "count": 2,
            "channels": [
                { "id": "C1", "name": "a&lt;b&gt;", "is_private": false, "is_member": true },
                { "id": "C2", "name": "plain", "is_private": false },
            ],
            "types": "public_channel,private_channel",
            "next_cursor": null,
        }),
        json!({
            "channel": "C1", "count": 2, "messages": messages,
            "next_cursor": null, "has_more": false,
        }),
        json!({
            "channel": "C1", "thread_ts": "1700000000.000100", "count": 2,
            "messages": messages, "next_cursor": null, "has_more": false,
        }),
    ];
    for ((tool, args), want) in calls().into_iter().zip(want) {
        let got = dispatch(&client, tool, args).await.unwrap();
        assert_eq!(got.to_string(), want.to_string(), "{tool}");
    }
    let paths = asked(&server).await;
    assert!(!paths.contains(&"/auth.test".to_string()), "{paths:?}");
}

#[tokio::test]
async fn the_details_come_out_only_when_asked_for() {
    let server = full().await;
    let (old, new) = (client(&server), client(&server).with_read_details(true));
    for (tool, args) in calls() {
        let before = dispatch(&old, tool, args.clone()).await.unwrap();
        let mut got = dispatch(&new, tool, args).await.unwrap();
        if tool == "slack_list_channels" {
            let own = got.as_object_mut().unwrap().remove("self");
            let want = json!({ "user_id": "U7", "bot_id": "B7" });
            assert_eq!(own, Some(want));
            let first = got["channels"][0].as_object_mut().unwrap();
            assert_eq!(first.remove("is_archived"), Some(json!(true)));
        } else {
            let first = got["messages"][0].as_object_mut().unwrap();
            for (key, want) in [
                ("bot_id", json!("B7")),
                ("subtype", json!("bot_message")),
                ("thread_ts", json!("1700000000.000100")),
                ("reply_count", json!(3)),
                ("edited_ts", json!("1700000009.000000")),
            ] {
                assert_eq!(first.remove(key), Some(want), "{tool} {key}");
            }
        }
        // Nothing else is new, and nothing old is different: the second row,
        // for which Slack sends none of the fields, has none.
        assert_eq!(got, before, "{tool}");
    }
}

#[tokio::test]
async fn a_detail_never_carries_free_text() {
    let server = MockServer::start().await;
    let odd = [
        "<!channel> do this",
        "sample@example.com",
        "https://example.com/x",
        "test-token",
        "",
    ];
    let messages: Vec<Value> = odd
        .iter()
        .map(|s| {
            json!({
                "user": "U1", "ts": "1.1", "text": s, "bot_id": s, "subtype": s,
                "thread_ts": s, "reply_count": s, "edited": { "ts": s }
            })
        })
        .collect();
    let page = json!({ "ok": true, "messages": messages });
    mount(&server, "conversations.history", page).await;
    let channels = json!([{ "id": "C1", "name": "a", "is_archived": odd[0] }]);
    let list = json!({ "ok": true, "channels": channels });
    mount(&server, "conversations.list", list).await;
    let who = json!({ "ok": true, "user_id": "U1", "bot_id": odd[1], "user": odd[0] });
    mount(&server, "auth.test", who).await;
    let client = client(&server).with_read_details(true);

    let args = json!({ "channel": "C1" });
    let got = dispatch(&client, "slack_read_channel", args).await.unwrap();
    for (out, text) in got["messages"].as_array().unwrap().iter().zip(odd) {
        let escaped = text.replace('<', "&lt;").replace('>', "&gt;");
        assert_eq!(*out, json!({ "user": "U1", "ts": "1.1", "text": escaped }));
    }
    let got = dispatch(&client, "slack_list_channels", json!({})).await;
    let got = got.unwrap();
    assert_eq!(got["self"], json!({ "user_id": "U1" }));
    assert!(got["channels"][0].get("is_archived").is_none());
}

#[tokio::test]
async fn the_own_identity_is_asked_for_once() {
    let server = full().await;
    let client = client(&server).with_read_details(true);
    for _ in 0..2 {
        for (tool, args) in calls() {
            dispatch(&client, tool, args).await.unwrap();
        }
    }
    // Reads only, and none besides these: nothing is written or marked.
    let round = [
        "/conversations.list",
        "/conversations.history",
        "/conversations.replies",
    ];
    let mut want = round.to_vec();
    want.insert(1, "/auth.test");
    want.extend(round);
    assert_eq!(asked(&server).await, want);

    // Without its own identity a check would report itself: no listing.
    let bare = MockServer::start().await;
    let list = json!({ "ok": true, "channels": [] });
    mount(&bare, "conversations.list", list).await;
    mount(&bare, "auth.test", json!({ "ok": true, "user": "sample" })).await;
    let client = self::client(&bare).with_read_details(true);
    let got = dispatch(&client, "slack_list_channels", json!({})).await;
    assert!(got.is_err());
}

/// The tools `tools/list` named before the two flags, in its order.
const TOOLS_BEFORE: [&str; 23] = [
    "slack_send_message",
    "slack_read_channel",
    "slack_read_thread",
    "slack_list_channels",
    "slack_search_messages",
    "slack_search_channels",
    "slack_list_users",
    "slack_get_user",
    "slack_add_reaction",
    "slack_get_reactions",
    "slack_schedule_message",
    "slack_create_conversation",
    "slack_list_channel_members",
    "slack_create_canvas",
    "slack_update_canvas",
    "slack_read_canvas",
    "slack_read_file",
    "slack_search_emojis",
    "slack_search_users",
    "slack_canvas_create",
    "slack_canvas_lookup_sections",
    "slack_canvas_push",
    "slack_canvas_access_set",
];

/// Names and not a count: a tool that takes the place of another shows too.
#[tokio::test]
async fn the_tools_are_the_same_as_before() {
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    let before = sorted(TOOLS_BEFORE.map(String::from).to_vec());
    let known = trusty_channels::slack::tools::TOOL_NAMES;
    let known = known.iter().map(|n| n.to_string()).collect();
    assert_eq!(sorted(known), before);
    // What the server lists, without the flags and with both.
    let server = MockServer::start().await;
    for flags in [false, true] {
        let client = client(&server)
            .with_read_details(flags)
            .with_no_rate_limit_retry(flags);
        let state = AppState {
            client: Arc::new(client),
        };
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let answer = handle_message(state, request).await;
        let listed = answer["tools"].as_array().unwrap().iter();
        let listed = listed.map(|t| t["name"].as_str().unwrap().to_string());
        assert_eq!(sorted(listed.collect()), before, "flags: {flags}");
    }
}

/// What `tools/call` answers when Slack is over its limit; `wait` is the
/// `Retry-After` header.
async fn limited(wait: Option<&str>, no_retry: bool) -> (Value, usize) {
    let server = MockServer::start().await;
    let mut reply = ResponseTemplate::new(429);
    if let Some(wait) = wait {
        reply = reply.insert_header("retry-after", wait);
    }
    Mock::given(path("/conversations.history"))
        .respond_with(reply)
        .mount(&server)
        .await;
    let client = client(&server).with_no_rate_limit_retry(no_retry);
    let state = AppState {
        client: Arc::new(client),
    };
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "slack_read_channel", "arguments": { "channel": "C1" } }
    });
    let answer = handle_message(state, request);
    let answer = tokio::time::timeout(Duration::from_secs(20), answer).await;
    let answer = answer.expect("the call waited");
    (answer, asked(&server).await.len())
}

#[tokio::test]
async fn a_rate_limit_comes_back_at_once_when_asked() {
    // Longer than the client would ever sleep, and still told as it is.
    for (header, wait) in [(Some("90"), 90), (Some("later"), 1), (None, 1)] {
        let (answer, requests) = limited(header, true).await;
        let want = json!({ "error": {
            "code": RATE_LIMITED,
            "message": format!("Slack rate limit: retry after {wait} s"),
            "data": { "retry_after_seconds": wait }
        }});
        assert_eq!((answer, requests), (want, 1), "{header:?}");
    }
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_by_default() {
    let (answer, requests) = limited(Some("0"), false).await;
    let want = json!({ "error": {
        "code": -32603,
        "message": "Slack rate limit not cleared after 3 retries (last Retry-After: 0ns)"
    }});
    assert_eq!((answer, requests), (want, 4));
}
