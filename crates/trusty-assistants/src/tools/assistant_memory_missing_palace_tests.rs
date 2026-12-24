//! #14052: a bound read of an own palace not yet created finds nothing saved.
//!
//! Why: the ta tool path answered a `memory_list` or `memory_recall` before
//! the first save with a read failure, while the ask's MCP reads answer
//! "Nothing is saved in memory yet" (#13470).
//! What: a `uds_mock` daemon answering every read with one JSON-RPC error,
//! driven through `run_in_policy` (the ta tool path) and `execute_in_palace`
//! (the ask's own-palace tools). The Fail-Open Check: only `palace not found`
//! for the own palace maps; every other error stays an error.
//! Test: this module IS the test surface.

use super::super::{Replaces, ToolResult, execute_in_palace, run_in_policy};
use super::*;
use crate::ask::memory_read::NO_MEMORIES_YET;
use crate::uds_mock::{self, RpcError};

/// The own palace.
const PALACE: &str = "home-a-notes";

/// A daemon whose every call fails with `code` and `message`.
async fn refusing(code: i64, message: &str) -> uds_mock::MockMemoryDaemon {
    let message = message.to_string();
    uds_mock::spawn(move |_: &str, _: Value| {
        let message = message.clone();
        Box::pin(async move { Err(RpcError::new(code, message)) })
    })
    .await
}

/// The bound policy of own palace [`PALACE`], reaching `reached`.
fn policy(reached: Option<&str>, cross_palace_query: bool) -> MemoryPolicy {
    MemoryPolicy {
        assistant_id: "home-a".into(),
        namespace: PALACE.into(),
        revision: "r".into(),
        cross_palace_query,
        reached: reached.map(str::to_string),
    }
}

/// `tool` with `args` under `policy` on both paths: the bound result, then
/// the ask's own-palace result.
async fn both(
    daemon: &uds_mock::MockMemoryDaemon,
    policy: &MemoryPolicy,
    tool: &str,
    args: Value,
) -> [ToolResult; 2] {
    let bound = run_in_policy(
        daemon.socket(),
        policy,
        tool,
        args.clone(),
        Replaces::Refused,
    )
    .await;
    let ask = execute_in_palace(daemon.socket(), "home-a", PALACE, tool, args).await;
    [bound, ask]
}

/// Why: #14052 criteria 1 and 2 — a list or a recall of the own palace before
/// its first save answers "Nothing is saved in memory yet" on the ta tool
/// path and the ask's own-palace tools, the text the MCP reads answer, also
/// when the daemon names the id the own palace reached.
#[tokio::test]
async fn a_read_of_an_own_palace_not_yet_created_finds_nothing_saved() {
    let reads = [
        ("memory_list", json!({})),
        ("memory_recall", json!({ "query": "my plans" })),
    ];
    for (missing, reached) in [(PALACE, None), ("a-real", Some("a-real"))] {
        let daemon = refusing(-32004, &format!("palace not found: {missing}")).await;
        for (tool, args) in &reads {
            let policy = policy(reached, false);
            let results = both(&daemon, &policy, tool, args.clone()).await;
            // The ask's own-palace tools carry no reached id: bound path only.
            let paths = if reached.is_some() { 1 } else { 2 };
            for (n, result) in results.iter().enumerate().take(paths) {
                assert!(
                    matches!(result, ToolResult::Success(text) if text == NO_MEMORIES_YET),
                    "{tool} {missing} path {n}: {result:?}"
                );
            }
        }
    }
}

/// Why: #14052 Fail-Open Check — only the daemon's `palace not found` for the
/// own palace reads as nothing saved. A longer palace name, another palace,
/// the same words under another code, any other error, another palace named
/// by a cross-palace read, and a forget all stay errors.
#[tokio::test]
async fn only_the_own_palace_not_found_reads_as_nothing_saved() {
    let cases: &[(i64, &str)] = &[
        (-32004, "palace not found: home-a-notes-archive"),
        (-32004, "palace not found: home-b"),
        (-32603, "internal error: palace not found: home-a-notes"),
        (-32603, "internal error: the drawer store is locked"),
    ];
    let reads = [
        ("memory_list", json!({})),
        ("memory_recall", json!({ "query": "my plans" })),
        ("memory_forget", json!({ "drawer_id": "d-1" })),
    ];
    for (code, message) in cases {
        let daemon = refusing(*code, message).await;
        for (tool, args) in &reads {
            for result in both(&daemon, &policy(None, false), tool, args.clone()).await {
                assert!(
                    matches!(&result, ToolResult::Error { .. }),
                    "{tool} {message}: {result:?}"
                );
            }
        }
    }
    // The own palace's absence does not turn a forget into a success either.
    let daemon = refusing(-32004, "palace not found: home-a-notes").await;
    let forget = json!({ "drawer_id": "d-1" });
    for result in both(&daemon, &policy(None, false), "memory_forget", forget).await {
        assert!(matches!(&result, ToolResult::Error { .. }), "{result:?}");
    }
    // A cross-palace read of another palace that does not exist keeps its error.
    let daemon = refusing(-32004, "palace not found: home-b").await;
    let foreign = json!({ "palace": "home-b", "query": "plans" });
    let result = run_in_policy(
        daemon.socket(),
        &policy(None, true),
        "memory_recall",
        foreign,
        Replaces::Refused,
    )
    .await;
    assert!(matches!(&result, ToolResult::Error { .. }), "{result:?}");
}
