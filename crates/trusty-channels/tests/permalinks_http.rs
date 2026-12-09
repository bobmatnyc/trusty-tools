//! `slack-mcp serve --permalinks`: per-message permalinks on the read tools
//! (#12453), against a mock Slack API.
//!
//! Why: an ask instance cites every message it reads; every other consumer
//! must see the old output and no extra `auth.test` call.
//! What: drives `dispatch` with a client built `with_permalinks(true)` or
//! left at the default, and asserts the permalink shape, the unchanged output
//! without the flag, and that a missing workspace URL fails the read.
//! Test: this file.

use serde_json::json;
use trusty_channels::slack::api::client::BaseClient;
use trusty_channels::slack::handlers::dispatch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const WORKSPACE: &str = "https://example.slack.com";

fn client(server: &MockServer, permalinks: bool) -> BaseClient {
    BaseClient::with_endpoint(server.uri(), Some("xoxb-test".to_string()))
        .expect("construct client")
        .with_permalinks(permalinks)
}

/// Mount `auth.test` answering `body`, expected exactly `times` times.
async fn mount_auth(server: &MockServer, body: serde_json::Value, times: u64) {
    Mock::given(method("POST"))
        .and(path("/auth.test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(times)
        .mount(server)
        .await;
}

async fn mount_get(server: &MockServer, slack_method: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("/{slack_method}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn history() -> serde_json::Value {
    json!({ "ok": true, "messages": [
        { "user": "U1", "ts": "1700000000.000100", "text": "one" },
        { "user": "U2", "ts": "1700000001.000200", "text": "two" },
    ]})
}

#[tokio::test]
async fn read_channel_adds_permalinks_when_enabled() {
    let server = MockServer::start().await;
    // Two reads, one `auth.test`: the workspace URL is cached.
    mount_auth(
        &server,
        json!({ "ok": true, "url": format!("{WORKSPACE}/") }),
        1,
    )
    .await;
    mount_get(&server, "conversations.history", history()).await;
    let client = client(&server, true);

    for _ in 0..2 {
        let out = dispatch(&client, "slack_read_channel", json!({ "channel": "C1" }))
            .await
            .expect("read succeeds");
        assert_eq!(
            out["messages"][0]["permalink"],
            format!("{WORKSPACE}/archives/C1/p1700000000000100")
        );
        assert_eq!(
            out["messages"][1]["permalink"],
            format!("{WORKSPACE}/archives/C1/p1700000001000200")
        );
    }
}

#[tokio::test]
async fn read_channel_output_unchanged_without_the_flag() {
    let server = MockServer::start().await;
    mount_auth(
        &server,
        json!({ "ok": true, "url": format!("{WORKSPACE}/") }),
        0,
    )
    .await;
    mount_get(&server, "conversations.history", history()).await;

    let out = dispatch(
        &client(&server, false),
        "slack_read_channel",
        json!({ "channel": "C1" }),
    )
    .await
    .expect("read succeeds");
    assert!(out["messages"][0].get("permalink").is_none(), "{out}");
}

#[tokio::test]
async fn read_thread_reply_permalinks_carry_the_thread() {
    let server = MockServer::start().await;
    mount_auth(
        &server,
        json!({ "ok": true, "url": format!("{WORKSPACE}/") }),
        1,
    )
    .await;
    mount_get(
        &server,
        "conversations.replies",
        json!({ "ok": true, "messages": [
            { "user": "U1", "ts": "1700000000.000100", "text": "parent" },
            { "user": "U2", "ts": "1700000005.000500", "text": "reply" },
        ]}),
    )
    .await;

    let args = json!({ "channel": "C1", "thread_ts": "1700000000.000100" });
    let out = dispatch(&client(&server, true), "slack_read_thread", args)
        .await
        .expect("read succeeds");
    assert_eq!(
        out["messages"][0]["permalink"],
        format!("{WORKSPACE}/archives/C1/p1700000000000100")
    );
    assert_eq!(
        out["messages"][1]["permalink"],
        format!("{WORKSPACE}/archives/C1/p1700000005000500?thread_ts=1700000000.000100&cid=C1")
    );
}

#[tokio::test]
async fn a_failed_auth_test_fails_the_read() {
    for answer in [
        json!({ "ok": true }),
        json!({ "ok": false, "error": "invalid_auth" }),
    ] {
        let server = MockServer::start().await;
        mount_auth(&server, answer, 1).await;
        mount_get(&server, "conversations.history", history()).await;

        let result = dispatch(
            &client(&server, true),
            "slack_read_channel",
            json!({ "channel": "C1" }),
        )
        .await;
        assert!(
            result.is_err(),
            "a read with permalinks on must not succeed without them"
        );
    }
}
