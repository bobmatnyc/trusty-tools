//! `ta settings channels get|set`: one assistant's channel bindings (#14066).
//!
//! Why: the native app's Channels section reads and saves where an assistant
//! receives and sends messages. `operations::agent_channels` holds that file
//! and its checks, but only a model turn called its write, behind a
//! credential no shipped process records.
//! What: [`run_at`] serves `get` as [`view_at`] and `set` as [`set_at`]. Both
//! go through the library's own load, validation and compare-and-swap
//! (`load_at_with`, `write_saved`). `set` reads the bindings from stdin,
//! never the command line. A save writes the channels file and nothing else:
//! it sends no message and creates no grant or credential. The generic
//! instance ([`GENERIC_ID`]) is refused before its home is read (#14908).
//! Test: `tests` (`channels_tests.rs`).

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::cli::{Flags, no_more, required};
use super::{SettingsError, instance_home, revision_of};
use crate::assistants::AssistantInstanceId;
use crate::assistants::instance::GENERIC_ID;
use crate::channels::Channel;
use crate::operations::agent_channels::{self, Binding, Update};
use crate::operations::{Json, StatusCode};

/// Largest bindings list `set` reads from stdin; the console's channels body
/// limit is the same (`config_routes::MAX_CHANNELS_BODY_BYTES`).
pub const MAX_BINDINGS_BYTES: usize = 8 * 1024 * 1024;

/// `ta settings channels <verb>` against the user's real homes and agents.
///
/// What: `set` reads its bindings from stdin, at most [`MAX_BINDINGS_BYTES`].
///
/// # Errors
///
/// As [`run_at`]; [`SettingsError::Invalid`] for stdin over the limit or not
/// UTF-8; [`SettingsError::Failed`] for a `config.toml` that exists and cannot
/// be read or parsed (a missing one gives the default channels).
pub(crate) async fn run(
    root: &Path,
    verb: &str,
    flags: &mut Flags,
) -> Result<Value, SettingsError> {
    let input = if verb == "set" {
        Some(read_stdin()?)
    } else {
        None
    };
    // #14066: an unreadable or unparsable config.toml fails the read, not a 200 with no channels.
    let globals = crate::mcp::config::GlobalConfig::load_checked()
        .await
        .map_err(|e| {
            // #14066: the parser's later lines quote config.toml's source line; keep the first.
            let full = format!("{e:#}");
            let first = full.lines().next().unwrap_or("invalid TOML");
            SettingsError::Failed(format!("the harness config could not be read ({first})"))
        })?
        .channels;
    let dirs = crate::agents::agents_dir_candidates();
    run_at(root, &dirs, &globals, verb, flags, input.as_deref()).await
}

/// Stdin, refused past [`MAX_BINDINGS_BYTES`].
fn read_stdin() -> Result<String, SettingsError> {
    let mut body = Vec::new();
    std::io::stdin()
        .take(MAX_BINDINGS_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| SettingsError::Failed(format!("stdin could not be read ({e})")))?;
    if body.len() > MAX_BINDINGS_BYTES {
        return Err(SettingsError::Invalid(format!(
            "the bindings on stdin are over {MAX_BINDINGS_BYTES} bytes"
        )));
    }
    String::from_utf8(body)
        .map_err(|_| SettingsError::Invalid("the bindings on stdin are not UTF-8".into()))
}

/// `get` or `set` for the `--assistant` under `root`, its agent in `dirs`.
///
/// What: `get` takes no other flag. `set` takes `--revision`, with `input`
/// the bindings, a JSON array in the library's binding shape, and refuses the
/// generic instance before anything is read.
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
    input: Option<&str>,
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
            no_more(flags)?;
            let bindings = input.ok_or_else(|| {
                SettingsError::Usage("`channels set` reads its bindings from stdin".into())
            })?;
            set_at(dirs, home.id(), globals, &revision, bindings).await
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
/// so a `set` compares against it. `bindings` is the stored list a save
/// sends back; `inert_overlays` names records hidden from it, which a save
/// keeps. `entries` is what the native app draws, as [`entries`].
///
/// # Errors
///
/// [`SettingsError::NotFound`] when `id` has no agent in `dirs`;
/// [`SettingsError::Invalid`] for a stored binding the library refuses;
/// [`SettingsError::Failed`] for an unreadable file, never an empty list.
/// Test: `tests::channels_get_reads_the_saved_bindings`,
/// `tests::channels_get_lists_every_harness_channel`.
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
    Ok(view(id, &raw, &bindings, &inert, globals))
}

/// The view of one stored file: its text, bindings and inert overlay ids.
fn view(
    id: &AssistantInstanceId,
    raw: &str,
    bindings: &[Binding],
    inert: &[String],
    globals: &[Channel],
) -> Value {
    json!({
        "instance": id.as_str(),
        "revision": revision_of(raw),
        "entries": entries(bindings, globals),
        "bindings": bindings,
        "inert_overlays": inert,
    })
}

/// One row per channel id: each binding, then each harness-wide channel this
/// assistant has no binding for.
///
/// What: a row is `{id, title, detail, bound, enabled, send_enabled,
/// receive_enabled}`. An overlay (blank target) takes its detail from the
/// global it names. An unbound global is `bound: false` with every enable
/// flag false, whatever the global declares.
/// Test: `tests::channels_get_lists_every_harness_channel`.
fn entries(bindings: &[Binding], globals: &[Channel]) -> Vec<Value> {
    let bound: HashSet<&str> = bindings.iter().map(|b| b.id.as_str()).collect();
    let rows = bindings.iter().map(|binding| {
        let global = globals.iter().find(|g| g.id == binding.id);
        let (provider, target) = match global {
            Some(g) if binding.target.is_empty() => (g.provider.as_str(), g.target.as_str()),
            _ => (binding.provider.as_str(), binding.target.as_str()),
        };
        json!({
            "id": binding.id,
            "title": binding.name,
            "detail": detail(provider, target),
            "bound": true,
            "enabled": binding.enabled,
            "send_enabled": binding.send_enabled,
            "receive_enabled": binding.receive_enabled,
        })
    });
    let unbound = globals
        .iter()
        .filter(|g| !bound.contains(g.id.as_str()))
        .map(|g| {
            json!({
                "id": g.id,
                "title": g.name,
                "detail": detail(&g.provider, &g.target),
                "bound": false,
                "enabled": false,
                "send_enabled": false,
                "receive_enabled": false,
            })
        });
    rows.chain(unbound).collect()
}

/// `<provider display name> <target>`, or a note when there is no target.
fn detail(provider: &str, target: &str) -> String {
    let name = crate::channels::adapter(provider).map_or(provider, |a| a.display_name());
    if target.is_empty() {
        format!("{name} (shared channel)")
    } else {
        format!("{name} {target}")
    }
}

/// Replace `id`'s bindings with `bindings` if `revision` is still current;
/// the view of what was written.
///
/// What: `bindings` must parse as a JSON array of the library's binding
/// shape; then `agent_channels::write_saved` validates every binding and
/// writes under its compare-and-swap. The answer is built from that write,
/// under its lock, with no re-read, so a committed save never reports an
/// error. The write leaves the library's audit line.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for a body that is not such an array or a
/// binding the library refuses; [`SettingsError::StaleRevision`] when the
/// file changed; [`SettingsError::NotFound`] when `id` has no agent. Every
/// refusal writes nothing.
/// Test: `tests::channels_set_then_get_returns_the_saved_value`,
/// `tests::a_malformed_channels_body_is_invalid_and_writes_nothing`,
/// `tests::a_committed_save_answers_from_what_it_wrote`.
pub(crate) async fn set_at(
    dirs: &[PathBuf],
    id: &AssistantInstanceId,
    globals: &[Channel],
    revision: &str,
    bindings: &str,
) -> Result<Value, SettingsError> {
    refuse_generic(id.as_str())?;
    let bindings: Value = serde_json::from_str(bindings)
        .map_err(|e| SettingsError::Invalid(format!("the bindings are not JSON: {e}")))?;
    if !bindings.is_array() {
        return Err(SettingsError::Invalid(
            "the bindings must be a JSON array of channel bindings".into(),
        ));
    }
    let update: Update =
        serde_json::from_value(json!({ "revision": revision, "bindings": bindings }))
            .map_err(|e| SettingsError::Invalid(format!("a channel binding is malformed: {e}")))?;
    let saved = agent_channels::write_saved(dirs, id.as_str(), update)
        .await
        .map_err(|e| refusal(id, e))?;
    crate::operations::channel_auth::audit_write(
        "settings:channels",
        "assistant",
        Some(id.as_str()),
        Some(saved.before),
        saved.after,
        "ta-settings",
    );
    Ok(view(
        id,
        &saved.raw,
        &saved.bindings,
        &saved.inert_overlays,
        globals,
    ))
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
