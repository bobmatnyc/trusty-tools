//! The daemon side of a bound memory operation (#14051, #14052).
//!
//! Why: split from `assistant_memory.rs` for the 500-SLOC cap. trusty-memory
//! keeps the write-only `prompts` room out of recall only; its `memory_list`
//! and `memory_forget` still reach it, and an assistant whose own palace is
//! the prompt-capture palace could list or forget tm's captured prompts.
//! What: [`rpc_outside_prompts`] runs a list or a forget with the prompts
//! room's drawers looked up first, then left out of the list or refused for
//! the forget. The pure helpers serve the ask's MCP reads
//! (`crate::ask::memory_read`) too. [`ensure_palace`] provisions the own
//! palace before a first write. #14052: [`own_palace_missing`] reads a list
//! or recall of an own palace not created yet as nothing saved.
//! Test: `prompts_room_tests`, `crate::ask::tests::prompts_room_tests`,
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

/// Most prompts-room drawers one lookup reads; a lookup that fills it fails
/// closed, since a drawer past it could not be left out.
const LOOKUP_LIMIT: u64 = 10_000;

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
pub(crate) fn lookup_args(palace: &Value) -> Value {
    json!({ "palace": palace, "room": PROMPTS_ROOM, "limit": LOOKUP_LIMIT })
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

/// The drawer ids a [`lookup_args`] `reply` lists.
///
/// What: an error, never an empty set, when the reply has no row list, a row
/// has no string `drawer_id`, or the rows fill [`LOOKUP_LIMIT`].
/// Test: `prompts_room_tests::an_unreadable_prompts_lookup_lists_nothing`.
pub(crate) fn prompt_ids(reply: &Value) -> Result<HashSet<String>, String> {
    let rows = rows(reply).ok_or("refused: the prompts-room lookup has no drawer list")?;
    if rows.len() as u64 >= LOOKUP_LIMIT {
        return Err("refused: the prompts room holds too many drawers to leave out".into());
    }
    rows.iter()
        .map(|row| {
            row["drawer_id"]
                .as_str()
                .map(drawer_key)
                .ok_or_else(|| "refused: a prompts-room drawer has no id".to_string())
        })
        .collect()
}

/// List `args` with its limit raised by `excluded`, so the page still holds
/// the asked number of rows once the excluded ones are dropped; and that
/// asked limit.
pub(crate) fn widened(mut args: Value, excluded: usize) -> (Value, u64) {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(DAEMON_LIST_LIMIT);
    if let Some(map) = args.as_object_mut() {
        let wide = limit.saturating_add(excluded as u64);
        map.insert("limit".into(), json!(wide));
    }
    (args, limit)
}

/// `page` without the rows whose drawer is in `excluded`, cut to `limit`.
/// A row with no string `drawer_id` is dropped too: it cannot be checked.
/// An empty `excluded` leaves `page` as the daemon sent it.
/// Test: `prompts_room_tests::a_list_never_returns_a_prompts_drawer_whatever_its_arguments`.
pub(crate) fn drop_prompts(page: &mut Value, excluded: &HashSet<String>, limit: u64) {
    if excluded.is_empty() {
        return;
    }
    for key in ["drawers", "results"] {
        if let Some(rows) = page.get_mut(key).and_then(Value::as_array_mut) {
            rows.retain(|row| {
                row["drawer_id"]
                    .as_str()
                    .is_some_and(|id| !excluded.contains(&drawer_key(id)))
            });
            rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        }
    }
}

/// `method` with `args` on the daemon at `socket`, outside [`PROMPTS_ROOM`].
///
/// Why: #14051 — the daemon leaves that room out of recall only.
/// What: any method but `memory_list` and `memory_forget` is called as it
/// stands. Those two first read the room's drawers in the call's palace
/// ([`lookup_args`]; a failed or unreadable lookup is the call's error). A
/// forget of one of them is refused with [`NOT_IN_PALACE`] and never sent; a
/// list is sent [`widened`] and answered without them ([`drop_prompts`]).
/// Test: `prompts_room_tests` — the whole module.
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
    let lookup = rpc(socket, "memory_list", lookup_args(&palace), timeout).await?;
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
    let (args, limit) = widened(args, excluded.len());
    let mut page = rpc(socket, method, args, timeout).await?;
    drop_prompts(&mut page, &excluded, limit);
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
/// ([`crate::ask::memory_read::is_own_palace_missing`]). Another palace's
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
        cause.downcast_ref::<MemoryRpcError>().is_some_and(|rpc| {
            rpc.code == CODE_NOT_FOUND
                && own
                    .iter()
                    .flatten()
                    .any(|own| is_own_palace_missing(&rpc.message, own))
        })
    })
}

/// Create `policy`'s own palace when the daemon does not list it, without
/// resetting an existing palace's metadata.
pub(crate) async fn ensure_palace(socket: &Path, policy: &MemoryPolicy) -> anyhow::Result<()> {
    use crate::memory::checked_rpc::call_with_timeout as rpc;
    let timeout = Duration::from_secs(30);
    // Serialize first-write provision within this assistant, without resetting existing metadata.
    let list = rpc(socket, "palace_list", json!({}), timeout).await?;
    let palaces = list
        .get("palaces")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("Invalid memory palace catalogue"))?;
    if !palaces
        .iter()
        .any(|p| p.as_str() == Some(&policy.namespace))
    {
        rpc(socket,"palace_create",json!({"name":policy.namespace,"description":format!("Durable memory for assistant {}",policy.assistant_id),"force":true}),timeout).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "assistant_memory_prompts_tests.rs"]
mod prompts_room_tests;

// #14052: an own palace not created yet reads as nothing saved.
#[cfg(test)]
#[path = "assistant_memory_missing_palace_tests.rs"]
mod missing_palace_tests;
