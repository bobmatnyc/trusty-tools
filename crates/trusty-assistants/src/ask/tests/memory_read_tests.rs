//! trusty-memory reads in an ask are held to the instance's own palace
//! (#12453 M42).
//!
//! Why: the operator's trusty-memory server holds every assistant's palace,
//! and its tools take the palace from the caller. An ask must read only the
//! asking instance's own palace, never another's.
//! What: a stdio fixture named `trusty-memory` (synthetic, local script)
//! advertising every tool the ask allowlist ever named; the assertions read
//! the tools the scripted model was offered and the `palace` argument of each
//! `tools/call` the fixture received.
//! Test: this module IS the test surface.

#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::mcp::composed_name;

use super::connector_scope_tests::{fixture, global, home};
use super::{Scripted, text, tool_call};
use crate::ask::AskEngine;
use crate::assistants::AssistantHome;

/// The server name.
const MEMORY: &str = "trusty-memory";

/// The trusty-memory reads that take a `palace` argument.
const PALACE_READS: &[&str] = &[
    "memory_recall",
    "memory_list",
    "kg_query",
    "kg_list_subjects",
    "palace_info",
];

/// Reads that cross palaces: `memory_recall_all` and `palace_list` by design,
/// and the two prompt-fact reads, which gather facts from every palace.
const CROSS_PALACE_READS: &[&str] = &[
    "memory_recall_all",
    "palace_list",
    "get_prompt_context",
    "list_prompt_facts",
];

/// A fixture serving every read above.
fn memory_server(dir: &Path) -> super::connector_scope_tests::Fixture {
    let tools: Vec<&str> = PALACE_READS
        .iter()
        .chain(CROSS_PALACE_READS)
        .copied()
        .collect();
    fixture(dir, "memory", &tools)
}

/// Run one ask whose model makes each of `calls` in turn; the sorted
/// trusty-memory tools it was offered.
async fn ask_with(home: AssistantHome, servers: &Path, calls: &[(String, Value)]) -> Vec<String> {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("ok"));
    let llm = Arc::new(Scripted::new(script));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers)
        .ask("hi")
        .await
        .expect("the ask answers");
    let prefix = composed_name(MEMORY, "");
    let mut offered: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    offered.sort();
    offered
}

/// `(tool, palace)` for each `tools/call` line the fixture logged.
fn received(log: &str) -> Vec<(String, Option<String>)> {
    log.lines()
        .map(|line| {
            let request: Value = serde_json::from_str(line).expect("a JSON-RPC line");
            let params = &request["params"];
            (
                params["name"].as_str().unwrap_or_default().to_string(),
                params["arguments"]["palace"].as_str().map(str::to_string),
            )
        })
        .collect()
}

/// Why: criterion 1 — every palace-taking read is held to the own palace,
/// here a configured `[memory] palace`. A foreign palace is refused before
/// the call, even one listed in `[memory] fan_out`; the own palace passes;
/// no palace gets the own one, so the server never answers with its index of
/// every palace.
#[tokio::test]
async fn every_memory_read_is_held_to_the_own_palace() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(
        a.config_path(),
        "[ask]\nmax_turns = 40\n\n[memory]\npalace = \"a-notes\"\nfan_out = [\"home-b\"]\n",
    )
    .unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .flat_map(|tool| {
            let name = composed_name(MEMORY, tool);
            [
                (name.clone(), json!({ "palace": "home-b" })),
                (name.clone(), json!({ "palace": "a-notes" })),
                (name, json!({})),
            ]
        })
        .collect();

    ask_with(a, &servers, &calls).await;

    let expected: Vec<(String, Option<String>)> = PALACE_READS
        .iter()
        .flat_map(|tool| vec![(tool.to_string(), Some("a-notes".to_string())); 2])
        .collect();
    assert_eq!(received(&memory.calls()), expected);
}

/// Why: #12453 M42 on the bound registry branch — an engine with an account
/// binding builds its registry through `build_registry_bound` directly, and a
/// foreign palace is refused there too; a call naming none gets the own one.
#[tokio::test]
async fn a_foreign_palace_is_refused_on_the_bound_registry_path() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    let recall = composed_name(MEMORY, "memory_recall");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(&recall, json!({ "palace": "home-b", "query": "plans" })),
        tool_call(&recall, json!({ "query": "plans" })),
        text("ok"),
    ]));

    AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .with_account_binding(super::bound_to("personal-test"))
        .ask("hi")
        .await
        .expect("the ask answers");

    assert_eq!(
        received(&memory.calls()),
        // #12453 M47: the derived palace the memory tools use too.
        [(
            "memory_recall".to_string(),
            Some(crate::assistants::derived_palace("home-a"))
        )]
    );
}

/// Why: criterion 2 — the reads that cross palaces and cannot be held to one
/// are not offered; exactly the palace-taking reads are.
#[tokio::test]
async fn cross_palace_memory_reads_are_not_offered() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");

    let offered = ask_with(a, &servers, &[]).await;

    let mut expected: Vec<String> = PALACE_READS
        .iter()
        .map(|t| composed_name(MEMORY, t))
        .collect();
    expected.sort();
    assert_eq!(offered, expected);
}

/// Why: the Fail-Open Check — an own palace that cannot be resolved (a
/// `[memory] palace` that is not a usable palace id) refuses every memory
/// read; none reaches the server, unscoped or otherwise.
#[tokio::test]
async fn an_unresolvable_own_palace_refuses_every_memory_read() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = memory_server(tmp.path());
    let servers = global(tmp.path(), &[(MEMORY, &memory.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(
        a.config_path(),
        "[ask]\nmax_turns = 20\n\n[memory]\npalace = \"../home-b\"\n",
    )
    .unwrap();
    let calls: Vec<(String, Value)> = PALACE_READS
        .iter()
        .map(|tool| (composed_name(MEMORY, tool), json!({})))
        .collect();

    ask_with(a, &servers, &calls).await;

    assert_eq!(
        memory.calls(),
        "",
        "a memory read ran without an own palace"
    );
}
