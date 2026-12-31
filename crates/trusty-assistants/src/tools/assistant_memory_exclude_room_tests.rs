//! #14324: list and forget through the daemon's own `prompts` exclusion.
//!
//! Why: reading the whole `prompts` room before each list or forget fails once
//! that room passes the reply limit, 32 MiB on the daemon's socket.
//! What: a `uds_mock` daemon whose `memory_list` honours `exclude_room` in
//! every wing and echoes it, or behaves as an older or failing one ([`Kind`]),
//! driven through `run_in_policy` (the ta tool path) and `execute_in_palace`
//! (the ask's own-palace tools). Replies cross the real socket client, so an
//! oversized one fails there as in production.
//! Test: this module IS the test surface.

use super::super::{Replaces, ToolResult, execute_in_palace, run_in_policy};
use super::*;
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};
use std::sync::{Arc, Mutex};

const PALACE: &str = "owner-profile";
const FACT: &str = "Prefers short replies";
/// One row's text in a room or palace past the reply limit; 34 rows pass it.
const MIB: usize = 1024 * 1024;

/// How the mock treats `exclude_room`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Applies it and echoes the value.
    Excludes,
    /// An older daemon: ignores it.
    Older,
    /// Ignores it and echoes another room.
    OtherEcho,
    /// Has it, and cannot read its room records.
    Refuses,
    /// Applies it, and cuts every unscoped list whatever `full` says.
    Cuts,
}

#[derive(Clone)]
struct Row {
    id: String,
    room: &'static str,
    wing: &'static str,
    retired: bool,
    text: String,
}

/// Drawer `n` of `room` in the default wing.
fn row(n: u64, room: &'static str, text: String) -> Row {
    Row {
        id: id(n),
        room,
        wing: "default",
        retired: false,
        text,
    }
}

fn id(n: u64) -> String {
    format!("7b0c1f2e-0000-4000-8000-{n:012x}")
}

/// Drawers 0.. in `prompts`, `size` bytes each.
fn prompts(count: u64, size: usize) -> Vec<Row> {
    let text = |n| format!("tm prompt {n} {}", "x".repeat(size));
    (0..count).map(|n| row(n, PROMPTS_ROOM, text(n))).collect()
}

type Rows = Arc<Mutex<Vec<Row>>>;
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A daemon of `kind` over `rows`, with every `(method, params)` it received.
async fn daemon(kind: Kind, rows: Vec<Row>) -> (MockMemoryDaemon, Rows, Calls) {
    let (rows, calls): (Rows, Calls) = (Arc::new(Mutex::new(rows)), Arc::default());
    let (held, seen) = (Arc::clone(&rows), Arc::clone(&calls));
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        // #13892: asked before each call; the counts below are of the calls.
        let listing = method == "palace_list";
        if !listing {
            seen.lock()
                .expect("calls")
                .push((method.to_string(), params.clone()));
        }
        let reply = match listing {
            true => Ok(json!({ "palaces": [PALACE] })),
            false => answer(kind, &mut held.lock().expect("rows"), method, &params),
        };
        Box::pin(async move { reply })
    })
    .await;
    (daemon, rows, calls)
}

fn answer(
    kind: Kind,
    rows: &mut Vec<Row>,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    if method == "memory_forget" {
        let id = drawer_key(params["drawer_id"].as_str().unwrap_or_default());
        let before = rows.len();
        rows.retain(|r| r.id != id);
        let gone = rows.len() < before;
        let status = if gone { "deleted" } else { "not_found" };
        return Ok(json!({ "status": status, "drawer_id": id }));
    }
    if method != "memory_list" {
        return Err(RpcError::method_not_found(method, &[]));
    }
    let asked = params["exclude_room"].as_str();
    if kind == Kind::Refuses && asked.is_some() {
        return Err(RpcError::internal(
            "memory_list: exclude_room: 1 room record(s) could not be read",
        ));
    }
    let excluded = asked.filter(|_| matches!(kind, Kind::Excludes | Kind::Cuts));
    let room = params["room"].as_str();
    let hide = params["hide_retired"] == json!(true);
    let limit = params["limit"].as_u64().unwrap_or(50);
    let drawers: Vec<Value> = rows
        .iter()
        // A `room` with no wing is the default wing's, as the daemon reads it.
        .filter(|r| room.is_none_or(|room| r.room == room && r.wing == "default"))
        .filter(|r| excluded.is_none_or(|room| r.room != room))
        .filter(|r| !(hide && r.retired))
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .map(|r| json!({ "drawer_id": r.id, "content": r.text }))
        .collect();
    let mut out = json!({ "palace": params["palace"], "drawers": drawers });
    if hide {
        out["hide_retired"] = json!(true);
    }
    match (kind, excluded) {
        (Kind::OtherEcho, _) => out["exclude_room"] = json!("general"),
        (_, Some(room)) => out["exclude_room"] = json!(room),
        _ => {}
    }
    let mut capped = params.clone();
    if kind == Kind::Cuts && room.is_none() {
        capped["full"] = json!(false);
    }
    Ok(uds_mock::byte_capped(&capped, out))
}

/// `tool` with `args` on the ta tool path and on the ask's own-palace tools;
/// `Err` holds an error's message.
async fn both(
    daemon: &MockMemoryDaemon,
    tool: &str,
    args: Value,
) -> [(&'static str, Result<String, String>); 2] {
    let policy = MemoryPolicy {
        assistant_id: "assistant".into(),
        namespace: PALACE.into(),
        revision: "r".into(),
        cross_palace_query: false,
        reached: None,
    };
    let socket = daemon.socket();
    let bound = run_in_policy(socket, &policy, tool, args.clone(), Replaces::Refused).await;
    let ask = execute_in_palace(socket, "assistant", PALACE, tool, args).await;
    [("bound", bound), ("ask", ask)].map(|(path, result)| {
        let result = match result {
            ToolResult::Success(text) => Ok(text),
            ToolResult::Error { message, .. } => Err(message),
        };
        (path, result)
    })
}

/// The `drawer_id`s the tool result `text` lists.
fn listed(text: &str) -> Vec<String> {
    let reply: Value = serde_json::from_str(text).expect("json");
    let rows = reply["result"]["drawers"].as_array().expect("drawers");
    rows.iter()
        .filter_map(|r| r["drawer_id"].as_str().map(str::to_string))
        .collect()
}

/// A forget of `id` on each path is refused as not in the palace.
async fn refused(daemon: &MockMemoryDaemon, id: &str) {
    for (path, result) in both(daemon, "memory_forget", json!({ "drawer_id": id })).await {
        let error = result.expect_err("a forget that must be refused");
        assert!(error.contains(NOT_IN_PALACE), "{path} {id}: {error}");
    }
}

/// A forget of `id`: the first path deletes it, the second finds it gone.
async fn forgotten(daemon: &MockMemoryDaemon, rows: &Rows, id: &str) {
    let [(_, first), (_, second)] = both(daemon, "memory_forget", json!({ "drawer_id": id })).await;
    assert!(first.is_ok(), "{id}: {first:?}");
    assert!(second.is_err(), "{id}: {second:?}");
    let key = drawer_key(id);
    assert!(rows.lock().expect("rows").iter().all(|r| r.id != key));
}

/// How many deletes `calls` holds.
fn deletes(calls: &Calls) -> usize {
    let calls = calls.lock().expect("calls");
    calls.iter().filter(|c| c.0 == "memory_forget").count()
}

/// A `prompts` room past the reply limit, one prompt in another wing, and own
/// drawers: current, retired, and in another wing.
fn oversized_room() -> Vec<Row> {
    let mut rows = prompts(34, MIB);
    rows.push(Row {
        wing: "engineer",
        ..row(50, PROMPTS_ROOM, "tm prompt in another wing".into())
    });
    rows.push(row(100, "general", FACT.into()));
    rows.push(Row {
        retired: true,
        ..row(101, "general", "an earlier version".into())
    });
    rows.push(Row {
        wing: "engineer",
        ..row(102, "general", "own fact in another wing".into())
    });
    rows
}

/// Why: #14324 — with the room past the reply limit the plain lookup fails,
/// and so did every list. The list shows the current own drawers of every
/// wing, no prompt of any wing, and no echo field.
#[tokio::test]
async fn a_list_past_the_frame_limit_shows_the_own_drawers() {
    let (daemon, _, calls) = daemon(Kind::Excludes, oversized_room()).await;
    let lookup = crate::memory::checked_rpc::call_with_timeout(
        daemon.socket(),
        "memory_list",
        lookup_args(&json!(PALACE)),
        Duration::from_secs(30),
    )
    .await;
    assert!(lookup.is_err(), "the room must not fit one reply");
    calls.lock().expect("calls").clear();

    for (path, result) in both(&daemon, "memory_list", json!({})).await {
        let text = result.expect("a list");
        assert_eq!(listed(&text), [id(100), id(102)], "{path}: {text}");
        assert!(!text.contains("exclude_room"), "{path}: {text}");
    }
    let calls = calls.lock().expect("calls");
    assert_eq!(calls.len(), 4, "two calls per list");
    assert!(calls.iter().all(|c| c.1["exclude_room"] == "prompts"));
}

/// Why: #14324 — the same room failed every forget. Own drawers, a retired
/// one, one in another wing and one named by another spelling are forgotten;
/// a prompt of any wing and an unknown id are refused with no delete sent.
#[tokio::test]
async fn a_forget_past_the_frame_limit_deletes_own_drawers_only() {
    let (daemon, rows, calls) = daemon(Kind::Excludes, oversized_room()).await;
    for n in [0, 33, 50, 999] {
        refused(&daemon, &id(n)).await;
    }
    assert_eq!(deletes(&calls), 0);
    for (_, unknown) in both(&daemon, "memory_forget", json!({ "drawer_id": id(999) })).await {
        let error = unknown.expect_err("an unknown id");
        assert!(error.contains("nothing was deleted"), "{error}");
    }
    let respelled = id(100).replace('-', "").to_uppercase();
    for id in [respelled, id(101), id(102)] {
        forgotten(&daemon, &rows, &id).await;
    }
    assert_eq!(rows.lock().expect("rows").len(), 35, "every prompt stays");
}

/// Why: #14324 — a palace with few prompts and many own drawers: the list
/// without the prompts passes the reply limit, or is cut, while the lookup of
/// the room still works. An own drawer is forgotten and a prompt is refused.
#[tokio::test]
async fn a_forget_whose_own_list_is_unusable_falls_back_to_the_lookup() {
    for (kind, size) in [(Kind::Excludes, MIB), (Kind::Cuts, 4_096)] {
        let mut all = prompts(2, 10);
        all.extend((100..134).map(|n| row(n, "general", "y".repeat(size))));
        let (daemon, rows, calls) = daemon(kind, all).await;
        refused(&daemon, &id(1)).await;
        assert_eq!(deletes(&calls), 0, "{kind:?}");
        let [(_, first), _] = both(&daemon, "memory_forget", json!({ "drawer_id": id(133) })).await;
        assert!(first.is_ok(), "{kind:?}: {first:?}");
        let rows = rows.lock().expect("rows");
        assert_eq!(rows.len(), 35, "{kind:?}");
        assert!(rows.iter().all(|r| r.id != id(133)), "{kind:?}");
    }
}

/// Why: #14324 — with both reads past the limit nothing tells a prompt from an
/// own drawer, so the forget is an error and nothing is deleted.
#[tokio::test]
async fn a_forget_with_both_reads_oversized_deletes_nothing() {
    let mut all = prompts(34, MIB);
    all.extend((100..134).map(|n| row(n, "general", "y".repeat(MIB))));
    let (daemon, rows, calls) = daemon(Kind::Excludes, all).await;
    for n in [0, 100] {
        for (path, result) in both(&daemon, "memory_forget", json!({ "drawer_id": id(n) })).await {
            let error = result.expect_err("no read classified the drawer");
            assert!(!error.contains(NOT_IN_PALACE), "{path} {n}: {error}");
        }
    }
    assert_eq!(deletes(&calls), 0);
    assert_eq!(rows.lock().expect("rows").len(), 68);
}

/// Why: #14324 — a daemon that ignores the argument, or echoes another room,
/// is never trusted: list and forget read the room, in as many calls as
/// before, and drop or refuse its drawers here.
#[tokio::test]
async fn a_daemon_without_the_echo_is_read_as_before() {
    for kind in [Kind::Older, Kind::OtherEcho] {
        let mut all = prompts(2, 10);
        all.push(row(100, "general", FACT.into()));
        let (daemon, rows, calls) = daemon(kind, all).await;
        for (path, result) in both(&daemon, "memory_list", json!({ "limit": 1 })).await {
            let text = result.expect("a list");
            assert_eq!(listed(&text), [id(100)], "{kind:?} {path}: {text}");
        }
        assert_eq!(calls.lock().expect("calls").len(), 4, "{kind:?}");
        refused(&daemon, &id(0)).await;
        assert_eq!(calls.lock().expect("calls").len(), 6, "{kind:?}");
        assert_eq!(deletes(&calls), 0, "{kind:?}");
        forgotten(&daemon, &rows, &id(100)).await;
    }
}

/// Why: #14324 — an older daemon with the room past the limit fails as before:
/// an error, never a list with prompts or a delete.
#[tokio::test]
async fn an_older_daemon_with_an_oversized_room_is_an_error() {
    let (daemon, _, calls) = daemon(Kind::Older, oversized_room()).await;
    for (tool, args) in [
        ("memory_list", json!({})),
        ("memory_forget", json!({ "drawer_id": id(100) })),
    ] {
        for (path, result) in both(&daemon, tool, args).await {
            assert!(result.is_err(), "{path} {tool}");
        }
    }
    assert_eq!(deletes(&calls), 0);
}

/// Why: #14324 — a daemon that cannot read its room records refuses the
/// exclusion; the plain lookup, which worked before, still serves both.
#[tokio::test]
async fn a_refused_exclusion_falls_back_to_the_lookup() {
    let mut all = prompts(2, 10);
    all.push(row(100, "general", FACT.into()));
    let (daemon, rows, _) = daemon(Kind::Refuses, all).await;
    for (path, result) in both(&daemon, "memory_list", json!({})).await {
        let text = result.expect("a list");
        assert_eq!(listed(&text), [id(100)], "{path}: {text}");
    }
    refused(&daemon, &id(1)).await;
    forgotten(&daemon, &rows, &id(100)).await;
}
