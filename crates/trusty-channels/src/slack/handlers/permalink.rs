//! Per-message permalinks for `slack_read_channel` and `slack_read_thread`,
//! on only under `slack-mcp serve --permalinks` (#12453).
//!
//! Why: `search.messages` returns a Slack-made `permalink`; the history and
//! replies methods do not. An ask instance cites every message it reads, so
//! with the flag on each read message carries one. Without the flag nothing
//! here runs and the output is unchanged.
//! What: [`add_permalinks`] fills `permalink` on every message from the
//! workspace URL that `auth.test` reports (fetched once per process, cached on
//! the client) — `<url>/archives/<channel>/p<ts without the dot>`, plus
//! `?thread_ts=<parent>&cid=<channel>` on a thread reply. A failed or
//! unusable `auth.test` answer fails the read: with the flag on, a message
//! never leaves without its permalink.
//! Test: `tests/permalinks_http.rs` — the whole module.

use serde_json::{json, Value};

use super::AUTH_TEST;
use crate::slack::api::client::BaseClient;
use crate::slack::api::error::SlackError;
use crate::slack::server::ToolCallError;

/// The workspace URL without its trailing slash, from `auth.test` once.
///
/// What: refuses an answer whose `url` is not `https://…` with
/// [`SlackError::Api`]; the cache stays empty after a failure, so the next
/// read tries again.
/// Test: `tests/permalinks_http.rs::a_failed_auth_test_fails_the_read`.
async fn workspace_url(client: &BaseClient) -> Result<&str, ToolCallError> {
    let url = client
        .workspace_url_cell()
        .get_or_try_init(|| async {
            let identity = client.call_method(AUTH_TEST, &json!({})).await?;
            identity
                .get("url")
                .and_then(Value::as_str)
                .map(|u| u.trim_end_matches('/'))
                .filter(|u| u.len() > "https://".len() && u.starts_with("https://"))
                .map(str::to_string)
                .ok_or_else(|| {
                    SlackError::Api("auth.test returned no usable workspace url".to_string())
                })
        })
        .await?;
    Ok(url.as_str())
}

/// One message's permalink: `<base>/archives/<channel>/p<ts digits>`, with
/// `?thread_ts=<parent>&cid=<channel>` when `thread_ts` names another message.
/// Test: `tests/permalinks_http.rs::read_thread_reply_permalinks_carry_the_thread`.
fn message_permalink(base: &str, channel: &str, ts: &str, thread_ts: Option<&str>) -> String {
    let digits: String = ts.chars().filter(|c| *c != '.').collect();
    let mut link = format!("{base}/archives/{channel}/p{digits}");
    if let Some(parent) = thread_ts.filter(|parent| *parent != ts) {
        link.push_str(&format!("?thread_ts={parent}&cid={channel}"));
    }
    link
}

/// Fill `permalink` on every message when the client has permalinks on.
///
/// What: a no-op when [`BaseClient::permalinks`] is false. Otherwise resolves
/// the workspace URL (an error fails the read) and sets each message's
/// `permalink`; a message with no `ts` fails the read too.
/// Test: `tests/permalinks_http.rs::read_channel_adds_permalinks_when_enabled`,
/// `tests/permalinks_http.rs::read_channel_output_unchanged_without_the_flag`.
pub(super) async fn add_permalinks(
    client: &BaseClient,
    channel: &str,
    thread_ts: Option<&str>,
    messages: &mut [Value],
) -> Result<(), ToolCallError> {
    if !client.permalinks() {
        return Ok(());
    }
    let base = workspace_url(client).await?;
    for message in messages.iter_mut() {
        let ts = message
            .get("ts")
            .and_then(Value::as_str)
            .filter(|ts| !ts.is_empty())
            .ok_or_else(|| SlackError::Decode("a message has no ts for its permalink".into()))?;
        let link = message_permalink(base, channel, ts, thread_ts);
        message["permalink"] = json!(link);
    }
    Ok(())
}
