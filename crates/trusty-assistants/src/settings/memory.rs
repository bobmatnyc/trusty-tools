//! `ta settings memory list|get`: the drawers of one assistant's own palace
//! (#14068).
//!
//! Why: the owner reads what an assistant remembers in the console, which has
//! no Cargo edge on this crate and serves what these verbs print.
//! What: [`own_palace`] accepts the palace the memory tools use, unless
//! another assistant or the supervisor claims it. [`list_at`] and [`get_at`]
//! read it from the trusty-memory daemon, never showing a drawer of the
//! `prompts` room or one tagged as a captured prompt. When that room cannot be
//! read whole, nothing is shown.
//! Neither verb writes: `memory_policy::resolve` is not called, because it
//! pins the palace on disk. Every error text is fixed, so no memory text and
//! no daemon message reaches stderr, which the console logs.
//! Test: `tests` (`memory_tests.rs`) — the whole module.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_common::memory_rpc::{MemoryRpcError, resolve_memory_dial_socket};
use uuid::Uuid;

use super::SettingsError;
use crate::ask::memory_read::checked_palace_in;
use crate::assistants::{AssistantHome, memory_policy};
use crate::memory::checked_rpc::call_with_timeout;
use crate::tools::assistant_memory::args::hid_retired;
use crate::tools::assistant_memory::daemon::{lookup_args, prompt_ids};

/// Most drawers one list shows; past it the state is `truncated`.
pub(crate) const LIST_LIMIT: usize = 200;

/// Most characters of a drawer's text a list row shows.
const PREVIEW_CHARS: usize = 240;

/// Longest one verb may take, below the console's 20 s limit on `ta`
/// (`plans_cli::TA_TIMEOUT`), so a slow daemon is `timeout`, not a killed `ta`.
const BUDGET: Duration = Duration::from_secs(15);

/// One call's own limit; longer than [`BUDGET`], which therefore decides.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// The tag of a captured prompt, in whatever room it is; written by
/// `crates/trusty-mpm/src/core/prompt_capture.rs`.
const CAPTURE_TAG: &str = "prompt-capture";

const NOT_OWN: &str = "this assistant's memory palace could not be confirmed as its own: another assistant may be bound to it, or a binding cannot be read";
const UNREADABLE: &str = "this assistant's memory palace could not be confirmed as its own: the memory binding of another assistant cannot be read";
const SUPERVISOR: &str = "this assistant is bound to the supervisor's memory palace";
const NO_PALACE: &str = "this assistant has no memory palace yet; it is created on the first save";
const NO_DRAWER: &str = "this assistant's memory holds no such drawer";
const UNAVAILABLE: &str =
    "trusty-memory did not answer with this assistant's memory in full, so none of it is shown";

fn unavailable() -> SettingsError {
    SettingsError::Unavailable(UNAVAILABLE.into())
}

/// `{instance, palace, state, limit, drawers}` for `home`; see [`list_at`].
///
/// # Errors
///
/// As [`own_palace`] and [`list_at`].
pub async fn list(home: &AssistantHome) -> Result<Value, SettingsError> {
    let palace = own_palace(&crate::agents::agents_dir_candidates(), home)?;
    list_at(&socket()?, home.id().as_str(), &palace, BUDGET).await
}

/// `{instance, palace, drawer}` for `home`; see [`get_at`].
///
/// # Errors
///
/// As [`own_palace`] and [`get_at`].
pub async fn get(home: &AssistantHome, drawer: Uuid) -> Result<Value, SettingsError> {
    let palace = own_palace(&crate::agents::agents_dir_candidates(), home)?;
    get_at(&socket()?, home.id().as_str(), &palace, drawer, BUDGET).await
}

fn socket() -> Result<PathBuf, SettingsError> {
    // The dial lookup creates no directory.
    resolve_memory_dial_socket().map_err(|_| unavailable())
}

/// The id of the palace `home` reads and writes.
///
/// Why: a palace shared with something else, such as prompt capture, is the
/// assistant's own; one another assistant or the supervisor uses is not.
/// What: [`checked_palace_in`], the rule of the memory tools, then
/// [`memory_policy::is_bound_elsewhere`], which also covers the homes without
/// an agent config, then [`memory_policy::is_supervisor_palace`]. All read
/// only. The id is the one the name reached, so a later alias change cannot
/// redirect a read.
///
/// # Errors
///
/// [`SettingsError::PalaceRefused`], also when a binding or the alias file
/// cannot be read; [`SettingsError::Unavailable`] when the daemon does not say
/// which folder it serves (#13892).
/// Test: `tests::a_shared_palace_is_accepted_and_nothing_is_written`,
/// `tests::another_assistants_palace_is_refused`,
/// `tests::a_palace_bound_to_a_home_without_an_agent_config_is_refused`,
/// `tests::an_alias_bound_to_a_home_without_an_agent_config_is_refused`,
/// `tests::another_homes_unreadable_binding_is_refused`,
/// `tests::the_own_palace_is_served_beside_a_home_without_a_palace`,
/// `crate::assistants::memory_policy::alias_tests::the_sharing_check_uses_the_folder_the_daemon_names`,
/// `crate::assistants::memory_policy::alias_tests::a_daemon_that_names_no_folder_refuses`,
/// `tests::the_supervisors_palace_is_refused_by_name_and_by_alias`.
pub(crate) fn own_palace(dirs: &[PathBuf], home: &AssistantHome) -> Result<String, SettingsError> {
    // #13892: the checks below resolve names by the daemon's own folder.
    memory_policy::palace_registry().map_err(|_| unavailable())?;
    let own = checked_palace_in(dirs, home).map_err(|_| SettingsError::PalaceRefused(NOT_OWN))?;
    let names = [own.name.as_str(), own.reached.as_str()];
    match memory_policy::is_bound_elsewhere(dirs, home, &names) {
        Ok(false) => {}
        Ok(true) => return Err(SettingsError::PalaceRefused(NOT_OWN)),
        Err(_) => return Err(SettingsError::PalaceRefused(UNREADABLE)),
    }
    match memory_policy::is_supervisor_palace(&names) {
        Ok(false) => Ok(own.reached),
        Ok(true) => Err(SettingsError::PalaceRefused(SUPERVISOR)),
        Err(_) => Err(SettingsError::PalaceRefused(NOT_OWN)),
    }
}

/// The drawers of `palace` on the daemon at `socket`, without the prompts
/// room, captured prompts and retired drawers, most important first.
///
/// What: `state` is `ok`, `empty` (the palace holds nothing to show) or
/// `truncated` (more than [`LIST_LIMIT`]). A row is [`row`].
///
/// # Errors
///
/// [`SettingsError::PalaceMissing`], [`SettingsError::Timeout`] past `budget`,
/// or [`SettingsError::Unavailable`] for any other failure, a reply that was
/// cut included; never an empty list.
/// Test: `tests::a_list_shows_own_drawers_and_no_prompt`,
/// `tests::a_captured_prompt_outside_the_prompts_room_is_not_shown`,
/// `tests::empty_and_truncated_lists_say_so`,
/// `tests::a_cut_prompts_lookup_shows_nothing`,
/// `tests::each_failure_is_its_own_error_and_carries_no_memory_text`.
pub(crate) async fn list_at(
    socket: &Path,
    instance: &str,
    palace: &str,
    budget: Duration,
) -> Result<Value, SettingsError> {
    within(budget, async {
        require_palace(socket, palace).await?;
        let mut hidden = prompts_of(socket, palace).await?;
        let wide = LIST_LIMIT + 1 + hidden.len();
        let args = json!({
            "palace": palace, "limit": wide, "hide_retired": true, "full": true,
        });
        let page = call(socket, "memory_list", args).await?;
        whole(&page)?;
        hid_retired(&page).map_err(|_| unavailable())?;
        // #14068: a prompt captured after the first lookup may be on the page.
        hidden.extend(prompts_of(socket, palace).await?);
        let listed = page["drawers"].as_array().ok_or_else(unavailable)?;
        let mut drawers = Vec::new();
        for drawer in listed {
            let id = drawer_id(drawer)?;
            if !hidden.contains(&id) && !is_captured(drawer)? {
                drawers.push(row(&id, drawer)?);
            }
        }
        let state = if listed.len() >= wide || drawers.len() > LIST_LIMIT {
            "truncated"
        } else if drawers.is_empty() {
            "empty"
        } else {
            "ok"
        };
        drawers.truncate(LIST_LIMIT);
        Ok(json!({
            "instance": instance, "palace": palace, "state": state,
            "limit": LIST_LIMIT, "drawers": drawers,
        }))
    })
    .await
}

/// Drawer `id` of `palace` on the daemon at `socket`, its text in full.
///
/// What: reads the drawer (`memory.drawer_get`, #13438), then the prompts
/// room. A drawer of that room, or a captured prompt of any room, answers as
/// an absent one does.
///
/// # Errors
///
/// [`SettingsError::NotFound`] for an id the palace does not show; otherwise
/// as [`list_at`].
/// Test: `tests::a_drawer_opens_by_id`,
/// `tests::a_prompts_drawer_reads_as_an_absent_one`,
/// `tests::a_captured_prompt_outside_the_prompts_room_is_not_shown`,
/// `tests::a_cut_prompts_lookup_shows_nothing`.
pub(crate) async fn get_at(
    socket: &Path,
    instance: &str,
    palace: &str,
    id: Uuid,
    budget: Duration,
) -> Result<Value, SettingsError> {
    let id = id.to_string();
    within(budget, async {
        require_palace(socket, palace).await?;
        let args = json!({ "palace_id": palace, "drawer_id": id });
        let got = call(socket, "memory.drawer_get", args).await?;
        let absent = || SettingsError::NotFound(NO_DRAWER.into());
        match got["found"].as_bool() {
            Some(true) => {}
            Some(false) => return Err(absent()),
            None => return Err(unavailable()),
        }
        if prompts_of(socket, palace).await?.contains(&id) {
            return Err(absent());
        }
        let drawer = &got["drawer"];
        if drawer_id(drawer)? != id {
            return Err(unavailable());
        }
        if is_captured(drawer)? {
            return Err(absent());
        }
        Ok(json!({
            "instance": instance,
            "palace": palace,
            "drawer": {
                "drawer_id": id,
                "content": text(drawer)?,
                "created_at": drawer["created_at"],
                "drawer_type": drawer["drawer_type"],
                "tags": drawer["tags"],
                "fact_key": drawer["fact_key"],
                "expires_at": drawer["expires_at"],
            },
        }))
    })
    .await
}

/// `work`, or [`SettingsError::Timeout`] once `budget` has passed.
async fn within(
    budget: Duration,
    work: impl Future<Output = Result<Value, SettingsError>>,
) -> Result<Value, SettingsError> {
    tokio::time::timeout(budget, work)
        .await
        .unwrap_or(Err(SettingsError::Timeout("trusty-memory")))
}

/// One daemon call; its error text never leaves this function.
async fn call(socket: &Path, method: &str, params: Value) -> Result<Value, SettingsError> {
    call_with_timeout(socket, method, params, CALL_TIMEOUT)
        .await
        .map_err(|e| match e.downcast_ref::<MemoryRpcError>() {
            Some(rpc) if rpc.is_not_found() => SettingsError::PalaceMissing(NO_PALACE),
            _ => unavailable(),
        })
}

/// `Ok` when the daemon lists `palace`, which it then never redirects through
/// an alias (#13892).
async fn require_palace(socket: &Path, palace: &str) -> Result<(), SettingsError> {
    let reply = call(socket, "palace_list", json!({})).await?;
    let palaces = reply["palaces"].as_array().ok_or_else(unavailable)?;
    if palaces.iter().any(|p| p.as_str() == Some(palace)) {
        Ok(())
    } else {
        Err(SettingsError::PalaceMissing(NO_PALACE))
    }
}

/// The id of every prompts-room drawer of `palace`; an error, never a part of
/// them, when the reply was cut or cannot be read.
async fn prompts_of(socket: &Path, palace: &str) -> Result<HashSet<String>, SettingsError> {
    let reply = call(socket, "memory_list", lookup_args(&json!(palace))).await?;
    whole(&reply)?;
    prompt_ids(&reply).map_err(|_| unavailable())
}

/// `Ok` unless the daemon marked `reply` as cut to its size limit.
fn whole(reply: &Value) -> Result<(), SettingsError> {
    match reply.get("truncated") {
        None | Some(Value::Bool(false)) => Ok(()),
        Some(_) => Err(unavailable()),
    }
}

/// The hyphenated lowercase id of one drawer row, the form [`prompt_ids`] has.
fn drawer_id(drawer: &Value) -> Result<String, SettingsError> {
    drawer["drawer_id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .map(|id| id.to_string())
        .ok_or_else(unavailable)
}

/// Whether `drawer` carries [`CAPTURE_TAG`]; an error when it has no tag list.
fn is_captured(drawer: &Value) -> Result<bool, SettingsError> {
    let tags = drawer["tags"].as_array().ok_or_else(unavailable)?;
    Ok(tags.iter().any(|t| t.as_str() == Some(CAPTURE_TAG)))
}

fn text(drawer: &Value) -> Result<&str, SettingsError> {
    drawer["content"].as_str().ok_or_else(unavailable)
}

/// `{drawer_id, preview, created_at, drawer_type, tags}`; the preview is the
/// first [`PREVIEW_CHARS`] characters, with `…` when the text is longer.
fn row(id: &str, drawer: &Value) -> Result<Value, SettingsError> {
    let content = text(drawer)?;
    let mut preview: String = content.chars().take(PREVIEW_CHARS).collect();
    if preview.len() < content.len() {
        preview.push('…');
    }
    Ok(json!({
        "drawer_id": id,
        "preview": preview,
        "created_at": drawer["created_at"],
        "drawer_type": drawer["drawer_type"],
        "tags": drawer["tags"],
    }))
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
