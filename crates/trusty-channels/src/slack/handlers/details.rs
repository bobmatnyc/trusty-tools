//! The extra fields of `slack_list_channels`, `slack_read_channel` and
//! `slack_read_thread`, on only under `slack-mcp serve --read-details`
//! (#12800).
//!
//! Why: a recurring check must know which messages are its own or a service
//! notice, which are edited or have replies, and which channels are archived.
//! Without the flag nothing here runs and the output is unchanged.
//! What: [`add_message_details`] and [`add_channel_details`] copy a field from
//! the raw answer when Slack sends it and its value has the form of that
//! field: an ID, a timestamp, a slug, a count or a flag. Anything else stays
//! out, so no new field can carry free text, a token or an address; the
//! message text keeps its escaping from [`super::clean`].
//! Test: `tests/slack_check_reads_http.rs` — the whole module.

use serde_json::{json, Value};

use super::AUTH_TEST;
use crate::slack::api::client::BaseClient;
use crate::slack::api::error::SlackError;
use crate::slack::server::ToolCallError;

/// The string `v[key]` when `fits` accepts it.
fn field<'a>(v: &'a Value, key: &str, fits: fn(&str) -> bool) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| fits(s))
}

/// Whether `s` is a Slack ID whose first letter is one of `kinds`.
fn is_id(s: &str, kinds: &str) -> bool {
    (2..=32).contains(&s.len())
        && s.starts_with(|c: char| kinds.contains(c))
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn is_bot(s: &str) -> bool {
    is_id(s, "B")
}

fn is_user(s: &str) -> bool {
    is_id(s, "UW")
}

/// Whether `s` is a message timestamp, `<seconds>.<count>`.
fn is_ts(s: &str) -> bool {
    let digits = |p: &str| (1..=16).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    s.split_once('.')
        .is_some_and(|(a, b)| digits(a) && digits(b))
}

/// Whether `s` is a slug such as `channel_join`.
fn is_slug(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Add `bot_id`, `subtype`, `thread_ts`, `reply_count` and `edited_ts` to the
/// `messages` cleaned from `resp`; a no-op without the flag.
///
/// Test: `tests/slack_check_reads_http.rs::the_details_come_out_only_when_asked_for`,
/// `::a_detail_never_carries_free_text`.
pub(super) fn add_message_details(client: &BaseClient, resp: &Value, messages: &mut [Value]) {
    let raw = resp.get("messages").and_then(Value::as_array);
    let Some(raw) = raw.filter(|_| client.read_details()) else {
        return;
    };
    for (m, out) in raw.iter().zip(messages) {
        let edited = m.get("edited").and_then(|e| field(e, "ts", is_ts));
        for (key, value) in [
            ("bot_id", field(m, "bot_id", is_bot)),
            ("subtype", field(m, "subtype", is_slug)),
            ("thread_ts", field(m, "thread_ts", is_ts)),
            ("edited_ts", edited),
        ] {
            if let Some(value) = value {
                out[key] = json!(value);
            }
        }
        if let Some(count) = m.get("reply_count").and_then(Value::as_u64) {
            out["reply_count"] = json!(count);
        }
    }
}

/// Add `is_archived` to the `channels` cleaned from `resp`, and give the
/// token's own `{user_id, bot_id}`; `None` and a no-op without the flag.
///
/// Why: the own IDs come with the listing because a check starts with one and
/// no tool answers `auth.test`.
///
/// # Errors
/// A failed `auth.test`: without its own IDs a check would report itself.
/// Test: `tests/slack_check_reads_http.rs::the_own_identity_is_asked_for_once`.
pub(super) async fn add_channel_details(
    client: &BaseClient,
    resp: &Value,
    channels: &mut [Value],
) -> Result<Option<Value>, ToolCallError> {
    if !client.read_details() {
        return Ok(None);
    }
    let raw = resp.get("channels").and_then(Value::as_array);
    for (c, out) in raw.into_iter().flatten().zip(channels) {
        if let Some(archived) = c.get("is_archived").and_then(Value::as_bool) {
            out["is_archived"] = json!(archived);
        }
    }
    let (user, bot) = client
        .identity_cell()
        .get_or_try_init(|| async {
            let who = client.call_method(AUTH_TEST, &json!({})).await?;
            let user = field(&who, "user_id", is_user).ok_or_else(|| {
                SlackError::Api("auth.test returned no usable user id".to_string())
            })?;
            let bot = field(&who, "bot_id", is_bot).map(String::from);
            Ok::<_, SlackError>((user.to_string(), bot))
        })
        .await?;
    let mut own = json!({ "user_id": user });
    // A user token has none.
    if let Some(bot) = bot {
        own["bot_id"] = json!(bot);
    }
    Ok(Some(own))
}
