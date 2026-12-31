//! `ta settings channels get|set`: one assistant's channel bindings (#14066).
//!
//! Why: the native app's Channels section reads and saves where an assistant
//! receives and sends messages. `operations::agent_channels` holds that file
//! and its checks, but only a model turn called its write, behind a
//! credential no shipped process records.
//! What: [`run_at`] serves `get` as [`view_at`] and `set` as [`set_at`]. Both
//! go through the library's own load, validation and compare-and-swap
//! (`load_at_with`, `write_at`). A save writes the channels file and nothing
//! else: it sends no message and creates no grant or credential. The generic
//! instance ([`GENERIC_ID`]) is refused before its home is read (#14908).
//! Test: `tests` (`channels_tests.rs`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::cli::{Flags, no_more, required};
use super::{SettingsError, instance_home, revision_of};
use crate::assistants::AssistantInstanceId;
use crate::assistants::instance::GENERIC_ID;
use crate::channels::Channel;
use crate::operations::agent_channels::{self, Binding, Update};
use crate::operations::{Json, StatusCode};

/// `ta settings channels <verb>` against the user's real homes and agents.
///
/// # Errors
///
/// As [`run_at`].
pub(crate) async fn run(
    root: &Path,
    verb: &str,
    flags: &mut Flags,
) -> Result<Value, SettingsError> {
    let globals = crate::mcp::config::GlobalConfig::load().await.channels;
    run_at(
        root,
        &crate::agents::agents_dir_candidates(),
        &globals,
        verb,
        flags,
    )
    .await
}

/// `get` or `set` for the `--assistant` under `root`, its agent in `dirs`.
///
/// What: `get` takes no other flag. `set` takes `--revision` and
/// `--bindings`, a JSON array in the library's binding shape, and refuses
/// the generic instance before anything is read.
///
/// # Errors
///
/// [`SettingsError::Usage`] for a malformed line; otherwise as [`view_at`]
/// and [`set_at`].
/// Test: `tests` (`channels_tests.rs`).
pub(crate) async fn run_at(
    root: &Path,
    dirs: &[PathBuf],
    globals: &[Channel],
    verb: &str,
    flags: &mut Flags,
) -> Result<Value, SettingsError> {
    let raw = required(flags, "--assistant")?;
    match verb {
        "get" => {
            no_more(flags)?;
            let home = instance_home(root, &raw)?;
            view_at(dirs, home.id(), globals).await
        }
        "set" => {
            refuse_generic(&raw)?;
            let home = instance_home(root, &raw)?;
            let revision = required(flags, "--revision")?;
            let bindings = required(flags, "--bindings")?;
            no_more(flags)?;
            set_at(dirs, home.id(), &revision, &bindings).await?;
            view_at(dirs, home.id(), globals).await
        }
        _ => Err(SettingsError::Usage(format!("no verb `channels {verb}`"))),
    }
}

/// Refuse a channels save for the generic instance (#14908).
fn refuse_generic(raw: &str) -> Result<(), SettingsError> {
    if raw == GENERIC_ID {
        return Err(SettingsError::Invalid(format!(
            "the generic `{GENERIC_ID}` holds no custom channels; set channels on a named assistant"
        )));
    }
    Ok(())
}

/// `{instance, revision, entries, bindings, inert_overlays}` for `id`.
///
/// What: `revision` is the library's own (the SHA-256 of the stored file),
/// so a `set` compares against it. `entries` is the list the native app
/// draws: `{id, title, detail, enabled, send_enabled, receive_enabled}` per
/// binding. `bindings` is the full stored shape a save sends back;
/// `inert_overlays` names records hidden from it, which a save keeps.
///
/// # Errors
///
/// [`SettingsError::NotFound`] when `id` has no agent in `dirs`;
/// [`SettingsError::Invalid`] for a stored binding the library refuses;
/// [`SettingsError::Failed`] for an unreadable file, never an empty list.
/// Test: `tests::channels_get_reads_the_saved_bindings`.
pub(crate) async fn view_at(
    dirs: &[PathBuf],
    id: &AssistantInstanceId,
    globals: &[Channel],
) -> Result<Value, SettingsError> {
    let name = id.as_str();
    let (_, raw, bindings) = agent_channels::load_at_with(dirs, name, globals)
        .await
        .map_err(|e| refusal(id, e))?;
    let inert: Vec<String> = agent_channels::inert_overlays_at(dirs, name, globals)
        .await
        .map_err(|e| refusal(id, e))?
        .into_iter()
        .map(|binding| binding.id)
        .collect();
    let entries: Vec<Value> = bindings.iter().map(entry).collect();
    Ok(json!({
        "instance": name,
        "revision": revision_of(&raw),
        "entries": entries,
        "bindings": bindings,
        "inert_overlays": inert,
    }))
}

/// One binding as the native app's row.
fn entry(binding: &Binding) -> Value {
    let provider = crate::channels::adapter(&binding.provider)
        .map_or(binding.provider.as_str(), |adapter| adapter.display_name());
    let detail = if binding.target.is_empty() {
        format!("{provider} (shared channel)")
    } else {
        format!("{provider} {}", binding.target)
    };
    json!({
        "id": binding.id,
        "title": binding.name,
        "detail": detail,
        "enabled": binding.enabled,
        "send_enabled": binding.send_enabled,
        "receive_enabled": binding.receive_enabled,
    })
}

/// Replace `id`'s bindings with `bindings` if `revision` is still current.
///
/// What: `bindings` must parse as a JSON array of the library's binding
/// shape; then `agent_channels::write_at` validates every binding and writes
/// under its compare-and-swap. The write leaves the library's audit line.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for a body that is not such an array or a
/// binding the library refuses; [`SettingsError::StaleRevision`] when the
/// file changed; [`SettingsError::NotFound`] when `id` has no agent. Every
/// refusal writes nothing.
/// Test: `tests::channels_set_then_get_returns_the_saved_value`,
/// `tests::a_malformed_channels_body_is_invalid_and_writes_nothing`.
pub(crate) async fn set_at(
    dirs: &[PathBuf],
    id: &AssistantInstanceId,
    revision: &str,
    bindings: &str,
) -> Result<(), SettingsError> {
    refuse_generic(id.as_str())?;
    let bindings: Value = serde_json::from_str(bindings)
        .map_err(|e| SettingsError::Invalid(format!("`--bindings` is not JSON: {e}")))?;
    if !bindings.is_array() {
        return Err(SettingsError::Invalid(
            "`--bindings` must be a JSON array of channel bindings".into(),
        ));
    }
    let update: Update =
        serde_json::from_value(json!({ "revision": revision, "bindings": bindings }))
            .map_err(|e| SettingsError::Invalid(format!("a channel binding is malformed: {e}")))?;
    let (before, after) = agent_channels::write_at(dirs, id.as_str(), update)
        .await
        .map_err(|e| refusal(id, e))?;
    crate::operations::channel_auth::audit_write(
        "settings:channels",
        "assistant",
        Some(id.as_str()),
        Some(before),
        after,
        "ta-settings",
    );
    Ok(())
}

/// A library refusal as a [`SettingsError`], by its status.
///
/// What: `400` is invalid, `404` not found, `409` a stale revision; any
/// other status is a failure carrying the library's message.
/// Test: `tests::an_unknown_assistant_is_not_found`.
fn refusal(
    id: &AssistantInstanceId,
    (status, Json(body)): (StatusCode, Json<Value>),
) -> SettingsError {
    let reason = body
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("no reason given")
        .to_owned();
    match status {
        StatusCode::BAD_REQUEST => SettingsError::Invalid(reason),
        StatusCode::NOT_FOUND => SettingsError::NotFound(format!(
            "assistant `{id}` has no agent, so it has no channels"
        )),
        StatusCode::CONFLICT => SettingsError::StaleRevision("channel settings"),
        _ => SettingsError::Failed(format!("the channels of `{id}` ({status}): {reason}")),
    }
}

#[cfg(test)]
#[path = "channels_tests.rs"]
mod tests;
