//! The daemon side of a bound memory operation (#14051, #14052).
//!
//! Why: split from `assistant_memory.rs` for the 500-SLOC cap. trusty-memory
//! keeps the write-only `prompts` room out of recall only; its `memory_list`
//! and `memory_forget` still reach it, and an assistant whose own palace is
//! the prompt-capture palace could list or forget tm's captured prompts.
//! What: [`rpc_outside_prompts`] runs a list or a forget with the prompts
//! room's drawers looked up first, then left out of the list or refused for
//! the forget. #14324: a daemon that can leave the room out itself is asked
//! to, so that lookup, which grows with the room, is only the fallback. The
//! pure helpers serve the ask's MCP reads
//! (`crate::ask::memory_read`) too. #13892: [`held_to_checked`] sends a save,
//! list or forget to the checked palace id, and creates that palace before a
//! first save. #14052: [`own_palace_missing`] reads a list
//! or recall of an own palace not created yet as nothing saved.
//! Test: `prompts_room_tests`, `exclude_room_tests`, `crate::ask::tests::prompts_room_tests`,
//! `missing_palace_tests`.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::args::NOT_IN_PALACE;
use crate::assistants::memory_policy::MemoryPolicy;

/// The room trusty-memory's prompt capture writes to; an assistant never
/// lists or forgets a drawer in it.
// #14051: mirrors `EXCLUDED_ROOMS` in crates/trusty-memory/src/engine/excluded_rooms.rs,
// which is crate-private there.
pub(crate) const PROMPTS_ROOM: &str = "prompts";

/// What a list naming [`PROMPTS_ROOM`] answers; no daemon call is made.
pub(crate) const PROMPTS_NOT_LISTED: &str = r#"{"results":[],"note":"Nothing is listed: that part of memory holds captured prompts, which an assistant never lists or forgets."}"#;

/// trusty-memory's `memory_list` page size when the caller names none
/// (`handle_memory_list` in crates/trusty-memory/src/tools/memory_ops.rs).
const DAEMON_LIST_LIMIT: u64 = 50;

/// trusty-memory's default and hard ceilings on a serialized reply
/// (`DEFAULT_MAX_BYTES` and `HARD_MAX_BYTES` in
/// crates/trusty-memory/src/tools/byte_cap.rs).
const DAEMON_REPLY_BYTES: usize = 48 * 1024;
const DAEMON_REPLY_BYTES_MAX: usize = 512 * 1024;

/// Room kept in a cut page for the fields [`fit`] adds to it.
const CUT_NOTE_BYTES: usize = 512;

/// Whether `args` names [`PROMPTS_ROOM`], in any case or padding, as
/// trusty-memory's own room label check reads it.
/// Test: `prompts_room_tests::a_list_naming_the_prompts_room_returns_nothing_and_calls_no_daemon`.
pub(crate) fn names_prompts_room(args: &Value) -> bool {
    args.get("room")
        .and_then(Value::as_str)
        .is_some_and(|room| room.trim().eq_ignore_ascii_case(PROMPTS_ROOM))
}

/// The `memory_list` arguments that read every [`PROMPTS_ROOM`] drawer of
/// `palace`, retired ones included.
/// Test: `prompts_room_tests::a_prompts_room_of_ten_thousand_drawers_still_lists_and_forgets`.
pub(crate) fn lookup_args(palace: &Value) -> Value {
    // #14051: no row limit, and `full` lifts the daemon's 48 KiB reply ceiling,
    // which otherwise withholds all but the first rows.
    json!({ "palace": palace, "room": PROMPTS_ROOM, "limit": u64::MAX, "full": true })
}

/// The `memory_list` argument that leaves out a room in every wing, and the
/// reply field a daemon that applied it repeats the value in (#14324).
const EXCLUDE_ROOM: &str = "exclude_room";

/// `args`, a `memory_list`, asking the daemon to leave out [`PROMPTS_ROOM`].
/// Test: `exclude_room_tests::a_list_past_the_frame_limit_shows_the_own_drawers`.
pub(crate) fn without_prompts(mut args: Value) -> Value {
    if let Some(map) = args.as_object_mut() {
        map.insert(EXCLUDE_ROOM.into(), json!(PROMPTS_ROOM));
    }
    args
}

/// [`lookup_args`] that also ask whether the daemon can leave the room out.
///
/// Why: #14324 — one call serves both daemons. One with the argument answers
/// no drawer and the echo ([`left_out`]); an older one ignores it, and its
/// reply is the lookup itself.
/// Test: `exclude_room_tests::a_daemon_without_the_echo_is_read_as_before`.
pub(crate) fn probe_args(palace: &Value) -> Value {
    without_prompts(lookup_args(palace))
}

/// Whether `reply` says the daemon left out [`PROMPTS_ROOM`]; the echo is
/// removed, so the model never sees it. Another value is no echo (#14324).
/// Test: `exclude_room_tests::a_daemon_without_the_echo_is_read_as_before`.
pub(crate) fn left_out(reply: &mut Value) -> bool {
    let echo = reply
        .as_object_mut()
        .and_then(|map| map.remove(EXCLUDE_ROOM));
    echo.as_ref().and_then(Value::as_str) == Some(PROMPTS_ROOM)
}

/// Whether `error`, a failed [`probe_args`] call, is the daemon refusing the
/// exclusion itself (its room records are unreadable), so the plain lookup may
/// still work. The daemon names the argument in that error only (#14324).
/// Test: `exclude_room_tests::a_refused_exclusion_falls_back_to_the_lookup`.
pub(crate) fn refused_exclusion(error: &str) -> bool {
    error.contains(EXCLUDE_ROOM)
}

/// An error when `reply`, the daemon's answer to `what`, does not hold every
/// row asked for.
///
/// What: the daemon marks each list reply `truncated`; anything but `false` is
/// an error. A reply without the field is from a daemon older than the byte
/// ceiling (#7493), which never cuts one.
/// Test: `prompts_room_tests::a_list_on_a_cut_prompts_lookup_is_a_clear_error`,
/// `prompts_room_tests::a_cut_list_page_is_a_clear_error`.
fn ensure_whole(reply: &Value, what: &str) -> Result<(), String> {
    match reply.get("truncated") {
        None | Some(Value::Bool(false)) => Ok(()),
        Some(_) => Err(format!(
            "refused: trusty-memory cut short its reply to {what}, so captured prompts cannot be \
             told apart; nothing was listed or forgotten"
        )),
    }
}

/// The drawer rows of a `memory_list` reply: under `drawers`, as the daemon
/// writes them, or `results`.
fn rows(reply: &Value) -> Option<&Vec<Value>> {
    reply["drawers"]
        .as_array()
        .or_else(|| reply["results"].as_array())
}

/// One drawer id in the form trusty-memory parses: a UUID in any spelling
/// the daemon accepts compares as its hyphenated lowercase form.
fn drawer_key(id: &str) -> String {
    uuid::Uuid::parse_str(id).map_or_else(|_| id.to_string(), |u| u.to_string())
}

/// The drawer ids a [`lookup_args`] `reply` lists; also those of the whole
/// list a forget reads without the room (#14324).
///
/// What: an error, never an empty or partial set, when the reply was cut
/// ([`ensure_whole`]), has no row list, or a row has no string `drawer_id`.
/// Test: `prompts_room_tests::an_unreadable_prompts_lookup_lists_nothing`,
/// `prompts_room_tests::a_forget_on_a_cut_prompts_lookup_deletes_nothing`.
pub(crate) fn prompt_ids(reply: &Value) -> Result<HashSet<String>, String> {
    // #14051: a cut lookup is no exclusion set.
    ensure_whole(reply, "the prompts-room lookup")?;
    let rows = rows(reply).ok_or("refused: the prompts-room lookup has no drawer list")?;
    rows.iter()
        .map(|row| {
            row["drawer_id"]
                .as_str()
                .map(drawer_key)
                .ok_or_else(|| "refused: a prompts-room drawer has no id".to_string())
        })
        .collect()
}

/// The page a list caller asked for, applied once the prompts are dropped.
pub(crate) struct Asked {
    /// The most rows.
    limit: u64,
    /// The most bytes of serialized reply; `None` when it asked for `full`.
    max_bytes: Option<usize>,
}

/// List `args` with its limit raised by `excluded`, so the page still holds
/// the asked number of rows once the excluded ones are dropped; and the page
/// asked for.
///
/// What: with prompts to drop, the daemon is asked for the whole reply
/// (`full`), since its byte ceiling would count them; [`drop_prompts`] applies
/// the asked ceiling afterwards.
/// Test: `prompts_room_tests::a_list_past_the_reply_ceiling_shows_every_own_drawer_and_no_prompt`.
pub(crate) fn widened(mut args: Value, excluded: usize) -> (Value, Asked) {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(DAEMON_LIST_LIMIT);
    let max_bytes = (args.get("full") != Some(&Value::Bool(true))).then(|| {
        args.get("max_bytes")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .map_or(DAEMON_REPLY_BYTES, |n| n.min(DAEMON_REPLY_BYTES_MAX))
    });
    if let Some(map) = args.as_object_mut() {
        // #14324: this list drops the prompts itself; the daemon did not.
        map.remove(EXCLUDE_ROOM);
        let wide = limit.saturating_add(excluded as u64);
        map.insert("limit".into(), json!(wide));
        if excluded > 0 {
            // #14051: a cut page can be all prompts, which reads as empty.
            map.insert("full".into(), json!(true));
            map.remove("max_bytes");
        }
    }
    (args, Asked { limit, max_bytes })
}

/// `page` without the rows whose drawer is in `excluded`, cut to `asked`.
/// A row with no string `drawer_id` is dropped too: it cannot be checked.
/// An empty `excluded` leaves `page` as the daemon sent it. #14051: else a
/// `page` the daemon cut is an error ([`ensure_whole`]).
/// Test: `prompts_room_tests::a_list_never_returns_a_prompts_drawer_whatever_its_arguments`,
/// `prompts_room_tests::a_cut_list_page_is_a_clear_error`.
pub(crate) fn drop_prompts(
    page: &mut Value,
    excluded: &HashSet<String>,
    asked: &Asked,
) -> Result<(), String> {
    if excluded.is_empty() {
        return Ok(());
    }
    ensure_whole(page, "the list")?;
    for key in ["drawers", "results"] {
        if let Some(rows) = page.get_mut(key).and_then(Value::as_array_mut) {
            rows.retain(|row| {
                row["drawer_id"]
                    .as_str()
                    .is_some_and(|id| !excluded.contains(&drawer_key(id)))
            });
            rows.truncate(usize::try_from(asked.limit).unwrap_or(usize::MAX));
        }
    }
    if let Some(max_bytes) = asked.max_bytes {
        fit(page, max_bytes);
    }
    Ok(())
}

/// Cut `page`'s drawers to the first whole rows that fit `max_bytes`.
///
/// Why: #14051 — the page was read with `full`, so the daemon's ceiling, which
/// keeps one list from filling the model's context, is applied here instead.
/// What: a page that fits is unchanged. A cut one keeps at least one row and
/// carries the daemon's `truncated`, `returned`, `withheld` and
/// `truncation_notice`, counting the rows left once the prompts are dropped.
/// Test: `prompts_room_tests::a_long_own_page_is_cut_to_the_ceiling_and_says_how_much_is_missing`.
fn fit(page: &mut Value, max_bytes: usize) {
    let size = page.to_string().len();
    if size <= max_bytes {
        return;
    }
    let Some(rows) = page.get_mut("drawers").and_then(Value::as_array_mut) else {
        return;
    };
    let total = rows.len();
    // Each row counts its separating comma.
    let sizes: Vec<usize> = rows.iter().map(|r| r.to_string().len() + 1).collect();
    let around = size.saturating_sub(sizes.iter().sum()) + CUT_NOTE_BYTES;
    let mut left = max_bytes.saturating_sub(around);
    let fits = sizes
        .iter()
        .take_while(|n| {
            let fits = **n <= left;
            left = left.saturating_sub(**n);
            fits
        })
        .count();
    let kept = fits.max(1).min(total);
    rows.truncate(kept);
    let withheld = total - kept;
    if withheld == 0 {
        return;
    }
    page["truncated"] = json!(true);
    page["returned"] = json!(kept);
    page["withheld"] = json!(withheld);
    page["truncation_notice"] = json!(format!(
        "{withheld} of {total} drawers were withheld to keep this list short; a `room`, \
         `wing` or `tag` filter shows others."
    ));
}

/// `method` with `args` on the daemon at `socket`, outside [`PROMPTS_ROOM`].
///
/// Why: #14051 — the daemon leaves that room out of recall only.
/// What: any method but `memory_list` and `memory_forget` is called as it
/// stands. For those two the daemon is first asked to leave the room out
/// ([`probe_args`], #14324).
///
/// - It did: a list is sent with the exclusion. A forget is sent only for a
///   drawer in the palace's whole list without the room, retired drawers and
///   every wing included; an absent id is refused with [`NOT_IN_PALACE`].
/// - It did not, or that list failed, was cut, is unreadable or has no echo:
///   the room's drawers in the call's palace are read ([`lookup_args`]; a
///   failed, cut or unreadable lookup is the call's error). A forget of one of
///   them is refused with [`NOT_IN_PALACE`] and never sent; a list is sent
///   [`widened`] and answered without them ([`drop_prompts`]).
///
/// So with a daemon that has the exclusion a forget fails for size only when
/// both the palace without the room and the room itself pass the reply limit.
/// The exclusion holds in every wing; the lookup names no wing, which the
/// daemon reads as the default wing's room only, so on that path a `prompts`
/// room of another wing is not recognised, as before #14324.
///
/// Test: `prompts_room_tests` and `exclude_room_tests` — the whole modules.
pub(super) async fn rpc_outside_prompts(
    socket: &Path,
    method: &str,
    args: Value,
    timeout: Duration,
) -> anyhow::Result<Value> {
    use crate::memory::checked_rpc::call_with_timeout as rpc;
    if !matches!(method, "memory_list" | "memory_forget") {
        return rpc(socket, method, args, timeout).await;
    }
    let palace = args.get("palace").cloned().unwrap_or(Value::Null);
    let mut lookup = match rpc(socket, "memory_list", probe_args(&palace), timeout).await {
        Err(e) if refused_exclusion(&format!("{e:#}")) => None,
        probe => Some(probe?),
    };
    if lookup.as_mut().is_some_and(left_out) {
        // #14324: nothing below reads the room unless this answer is unusable.
        lookup = None;
        if method == "memory_forget" {
            // No `hide_retired`: a retired drawer stays forgettable.
            let all = json!({ "palace": palace, "limit": u64::MAX, "full": true });
            if let Ok(mut own) = rpc(socket, "memory_list", without_prompts(all), timeout).await
                && left_out(&mut own)
                && let Ok(ids) = prompt_ids(&own)
            {
                let id = args.get("drawer_id").and_then(Value::as_str).unwrap_or("");
                anyhow::ensure!(
                    ids.contains(&drawer_key(id)),
                    "{NOT_IN_PALACE}: no such drawer was found outside the write-only \
                     {PROMPTS_ROOM} room; nothing was deleted"
                );
                return rpc(socket, method, args, timeout).await;
            }
        } else if let Ok(mut page) =
            rpc(socket, method, without_prompts(args.clone()), timeout).await
            && left_out(&mut page)
        {
            return Ok(page);
        }
    }
    let lookup = match lookup {
        Some(reply) => reply,
        None => rpc(socket, "memory_list", lookup_args(&palace), timeout).await?,
    };
    let excluded = prompt_ids(&lookup).map_err(anyhow::Error::msg)?;
    if method == "memory_forget" {
        let id = args.get("drawer_id").and_then(Value::as_str).unwrap_or("");
        anyhow::ensure!(
            !excluded.contains(&drawer_key(id)),
            "{NOT_IN_PALACE}: it is in the write-only {PROMPTS_ROOM} room, which an assistant \
             never forgets"
        );
        return rpc(socket, method, args, timeout).await;
    }
    let (args, asked) = widened(args, excluded.len());
    let mut page = rpc(socket, method, args, timeout).await?;
    drop_prompts(&mut page, &excluded, &asked).map_err(anyhow::Error::msg)?;
    Ok(page)
}

/// Whether `e`, the error of a `method` call under `policy`, is the daemon's
/// "palace not found" for the own palace itself.
///
/// Why: #14052 — the own palace is created on the first save, so a list or
/// recall before it is "nothing saved yet", as the ask's MCP reads already
/// answer (#13470); the bound tools reported it as a read failure.
/// What: true only for a single-palace read (`memory_list`, `memory_recall`,
/// `memory_recall_deep`) whose error chain holds a daemon error with code
/// `CODE_NOT_FOUND` naming the own namespace, or the id it reached
/// ([`crate::ask::memory_read::is_own_palace_missing`]), or
/// [`NotHeld::Missing`], which only the own palace gives. Another palace's
/// absence, another code, or any other error is false.
/// Test: `missing_palace_tests::a_read_of_an_own_palace_not_yet_created_finds_nothing_saved`,
/// `missing_palace_tests::only_the_own_palace_not_found_reads_as_nothing_saved`.
pub(super) fn own_palace_missing(policy: &MemoryPolicy, method: &str, e: &anyhow::Error) -> bool {
    use crate::ask::memory_read::is_own_palace_missing;
    use trusty_common::memory_rpc::{CODE_NOT_FOUND, MemoryRpcError};
    let own = [Some(policy.namespace.as_str()), policy.reached.as_deref()];
    matches!(
        method,
        "memory_list" | "memory_recall" | "memory_recall_deep"
    ) && e.chain().any(|cause| {
        // #13892: the own palace is not listed, so the read was not sent.
        matches!(cause.downcast_ref::<NotHeld>(), Some(NotHeld::Missing(_)))
            || cause.downcast_ref::<MemoryRpcError>().is_some_and(|rpc| {
                rpc.code == CODE_NOT_FOUND
                    && own
                        .iter()
                        .flatten()
                        .any(|own| is_own_palace_missing(&rpc.message, own))
            })
    })
}

/// Why a save, list or forget of the own palace was not sent (#13892).
#[derive(Debug, thiserror::Error)]
pub(super) enum NotHeld {
    /// The checked palace has no store of its own.
    #[error("palace not found: {0}")]
    Missing(String),
    /// The checked palace could not be created under its own id.
    #[error("refused: the own memory palace could not be created ({0}); nothing was saved")]
    NotCreated(String),
}

/// `args` of `method`, sent to the palace id the sharing check approved.
///
/// Why: #13892 — the daemon resolves a name through its alias file at each
/// call, so a name re-pointed after the check reaches another palace. It never
/// redirects an id that has a store of its own.
/// What: for a save, a list or a forget of `policy`'s own palace, `palace`
/// becomes `policy.reached` (the namespace itself when no check ran), once
/// `palace_list` lists that id. An unlisted one is created for a save
/// ([`create_palace`]) and is [`NotHeld::Missing`] for the others. Any other
/// call is returned as it stands.
/// Test: `crate::tools::assistant_memory::m47_tests::a_save_list_and_forget_reach_the_checked_palace_after_its_name_moved`,
/// `crate::tools::assistant_memory::m47_tests::a_list_or_forget_of_a_palace_without_a_store_is_not_sent`.
pub(super) async fn held_to_checked(
    socket: &Path,
    policy: &MemoryPolicy,
    method: &str,
    mut args: Value,
) -> anyhow::Result<Value> {
    use crate::memory::checked_rpc::call_with_timeout as rpc;
    let own = args.get("palace").and_then(Value::as_str) == Some(policy.namespace.as_str());
    let save = method == "memory_remember";
    if !own || !(save || matches!(method, "memory_list" | "memory_forget")) {
        return Ok(args);
    }
    let id = policy.reached.as_deref().unwrap_or(&policy.namespace);
    let list = rpc(socket, "palace_list", json!({}), PROVISION_TIMEOUT).await?;
    let palaces = list
        .get("palaces")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Invalid memory palace catalogue"))?;
    if !palaces.iter().any(|p| p.as_str() == Some(id)) {
        if !save {
            return Err(NotHeld::Missing(id.to_string()).into());
        }
        create_palace(socket, policy, id).await?;
    }
    args["palace"] = json!(id);
    Ok(args)
}

/// The limit of each call [`held_to_checked`] makes.
const PROVISION_TIMEOUT: Duration = Duration::from_secs(30);

/// Create palace `id` for the first save of `policy`'s assistant.
///
/// Why: #13892 — a save sent to an id without a store follows an alias of that
/// name, so the store must be there first.
/// What: `Ok` only when the daemon answers `created` or `exists` for `id` and
/// names no alias. An error, an alias, and an answer without a status, as from
/// an older daemon, are [`NotHeld::NotCreated`].
/// Test: `crate::tools::assistant_memory::m47_tests::a_first_save_needs_a_palace_created_under_its_own_id`.
async fn create_palace(socket: &Path, policy: &MemoryPolicy, id: &str) -> Result<(), NotHeld> {
    let args = json!({
        "name": id,
        "description": format!("Durable memory for assistant {}", policy.assistant_id),
        "force": true,
    });
    let made = crate::memory::checked_rpc::call_with_timeout(
        socket,
        "palace_create",
        args,
        PROVISION_TIMEOUT,
    )
    .await
    .map_err(|e| NotHeld::NotCreated(format!("{e:#}")))?;
    let stands = matches!(made["status"].as_str(), Some("created" | "exists"));
    let same = made["palace_id"].is_null() || made["palace_id"] == id;
    if stands && same && made["alias_of"].is_null() {
        Ok(())
    } else {
        Err(NotHeld::NotCreated(format!("the daemon answered {made}")))
    }
}

#[cfg(test)]
#[path = "assistant_memory_prompts_tests.rs"]
mod prompts_room_tests;

// #14324: the daemon leaves the room out; its own file, #14051's is unchanged.
#[cfg(test)]
#[path = "assistant_memory_exclude_room_tests.rs"]
mod exclude_room_tests;

// #14052: an own palace not created yet reads as nothing saved.
#[cfg(test)]
#[path = "assistant_memory_missing_palace_tests.rs"]
mod missing_palace_tests;
