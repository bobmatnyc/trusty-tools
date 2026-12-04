//! `slack_canvas_access_set` — grant read or write access on a canvas
//! (#10890).
//!
//! Why: a canvas made by `canvases.create` is owned by the bot, so the person
//! it is shared with as a link can only view it. `canvases.access.set` lets
//! the owner grant edit access to named users or regular channels.
//! What: [`canvas_access_set`] validates its arguments, then posts one
//! `canvases.access.set` call with the bot token. [`editor_user_ids`] and
//! [`grant_editors`] serve `slack_canvas_create`'s `editor_user_ids` option
//! (#12627). Kept out of `canvas.rs`, which is near the line cap.
//! Test: `tests/canvas_access_http.rs`, `tests/tools_http.rs`.

use serde_json::{json, Value};

use super::args::{opt_str_array, require_str};
use super::canvas::with_endpoint;
use super::CANVASES_ACCESS_SET;
use crate::slack::api::client::BaseClient;
use crate::slack::api::error::SlackError;
use crate::slack::server::ToolCallError;

/// The access levels this tool grants. `owner` is left out on purpose.
// #10890: the tool never hands out ownership of a canvas.
const ACCESS_LEVELS: &[&str] = &["read", "write"];

/// Slack's per-call limit on `user_ids` / `channel_ids`.
const MAX_IDS: usize = 20;

/// Grant `read` or `write` access on a canvas via `canvases.access.set`
/// (requires `canvases:write`).
///
/// Why: the owner's model is "create the canvas and share it as a link"; an
/// edit grant is what turns that link from view-only into editable (#10890).
/// What: requires `canvas_id` and `access_level` (`read` | `write`; `owner`
/// and anything else are refused before any network call). Exactly one of
/// `user_ids` or `channel_ids` (1-20 ids each) must be given, as Slack
/// requires. A `channel_ids` entry starting with `D` is a DM and is refused,
/// because Slack accepts regular channels only; grant a person through
/// `user_ids`. Returns `{ok, canvas_id, access_level}`. A Slack `ok:false`
/// surfaces as [`crate::slack::api::error::SlackError::Api`] with the method
/// named.
/// Test: `tests/canvas_access_http.rs::access_set_posts_user_ids_and_level`,
/// `::access_set_posts_channel_ids`, `::access_set_rejects_owner_and_unknown_levels`,
/// `::access_set_requires_exactly_one_target_list`,
/// `::access_set_rejects_dm_channel_ids`,
/// `::access_set_maps_ok_false_to_slack_api_error`.
pub(super) async fn canvas_access_set(
    client: &BaseClient,
    args: Value,
) -> Result<Value, ToolCallError> {
    let canvas_id = require_str(&args, "canvas_id")?;
    let access_level = require_str(&args, "access_level")?;
    if !ACCESS_LEVELS.contains(&access_level.as_str()) {
        return Err(ToolCallError::InvalidArgs(format!(
            "access_level must be \"read\" or \"write\", got {access_level:?}"
        )));
    }
    let mut body = json!({ "canvas_id": canvas_id.as_str(), "access_level": access_level });
    match (
        opt_str_array(&args, "user_ids"),
        opt_str_array(&args, "channel_ids"),
    ) {
        (Some(users), None) => {
            check_count("user_ids", &users)?;
            body["user_ids"] = json!(users);
        }
        (None, Some(channels)) => {
            check_count("channel_ids", &channels)?;
            if let Some(dm) = channels.iter().find(|id| id.starts_with('D')) {
                return Err(ToolCallError::InvalidArgs(format!(
                    "channel_ids takes regular channels only; {dm} is a DM — \
                     grant the person through user_ids instead"
                )));
            }
            body["channel_ids"] = json!(channels);
        }
        _ => {
            return Err(ToolCallError::InvalidArgs(
                "give exactly one of user_ids or channel_ids (non-empty)".to_string(),
            ))
        }
    }
    client
        .call_method(CANVASES_ACCESS_SET, &body)
        .await
        .map_err(|e| with_endpoint(CANVASES_ACCESS_SET, e))?;
    Ok(json!({ "ok": true, "canvas_id": canvas_id, "access_level": access_level }))
}

/// Read `slack_canvas_create`'s optional `editor_user_ids`.
///
/// Why: #12627 — the grant runs after the canvas exists, so a bad list must be
/// refused before the create, not after it, and never silently dropped.
/// What: `None` when the key is absent, `null` or `[]`. Anything else must be
/// an array of 1-[`MAX_IDS`] strings; a non-array, a non-string item or an
/// over-long list is refused with [`ToolCallError::InvalidArgs`].
/// Test: `tests/tools_http.rs::canvas_create_refuses_too_many_editors_before_network`,
/// `::canvas_create_refuses_malformed_editor_user_ids_before_network`,
/// `::canvas_create_with_empty_editor_user_ids_skips_access_set`.
pub(super) fn editor_user_ids(args: &Value) -> Result<Option<Vec<String>>, ToolCallError> {
    let items = match args.get("editor_user_ids") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items,
        Some(other) => {
            return Err(ToolCallError::InvalidArgs(format!(
                "editor_user_ids must be an array of user ID strings, got {other}"
            )))
        }
    };
    // #12627: one non-string item refuses the whole list (fail closed).
    let ids = items
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| {
            ToolCallError::InvalidArgs("editor_user_ids must hold user ID strings only".to_string())
        })?;
    if ids.is_empty() {
        return Ok(None);
    }
    check_count("editor_user_ids", &ids)?;
    Ok(Some(ids))
}

/// Grant `write` on a just-created canvas to `user_ids`, never failing.
///
/// Why: #12627 — a bot-owned canvas is view-only for the people it is shared
/// with; granting edit in the same call saves a second tool call. The canvas
/// already exists when this runs, so a grant failure must not discard it.
/// What: posts one `canvases.access.set` (`access_level: write`) and returns
/// Slack's reply as-is. A Slack `ok:false` comes back as
/// `{ok: false, error: <slug>}`; any other failure as
/// `{ok: false, error: <message>}`.
/// Test: `tests/tools_http.rs::canvas_create_grants_editor_user_ids_write_access`,
/// `::canvas_create_with_channel_grants_editor_user_ids`,
/// `::canvas_create_keeps_canvas_id_when_access_set_fails`.
pub(super) async fn grant_editors(
    client: &BaseClient,
    canvas_id: &str,
    user_ids: &[String],
) -> Value {
    let body = json!({ "canvas_id": canvas_id, "access_level": "write", "user_ids": user_ids });
    match client.call_method(CANVASES_ACCESS_SET, &body).await {
        Ok(reply) => reply,
        Err(SlackError::Api(slug)) => json!({ "ok": false, "error": slug }),
        Err(e) => json!({ "ok": false, "error": e.to_string() }),
    }
}

/// Refuse a target list longer than Slack's [`MAX_IDS`].
fn check_count(key: &str, ids: &[String]) -> Result<(), ToolCallError> {
    if ids.len() > MAX_IDS {
        return Err(ToolCallError::InvalidArgs(format!(
            "{key} takes at most {MAX_IDS} ids, got {}",
            ids.len()
        )));
    }
    Ok(())
}
