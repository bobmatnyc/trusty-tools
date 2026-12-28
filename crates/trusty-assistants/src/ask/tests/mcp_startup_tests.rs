//! MCP startup before an ask's first model request (#12655).
//!
//! Why: each ask spawned every MCP server again, so the first ask per daemon
//! waited about 10 s for a cold server, and a startup grace that left a slow
//! server out made the tool list differ between requests.
//! What: real stdio fake servers from a temp `servers.toml` that log each
//! start to a file, and a scripted adapter that records every request. The
//! assertions read those counters and the recorded tool lists, never a clock.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use super::{Scripted, instance, text};
use crate::ask::{AskEngine, SharedMcp};

/// A server script that answers `initialize` and advertises `tool`, after
/// sleeping `delay_secs`. Ids follow a fresh client: `initialize`=1,
/// `tools/list`=2.
pub(super) fn answering_server(tool: &str, delay_secs: u32) -> String {
    format!(
        r#"#!/bin/sh
sleep {delay_secs}
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}},"serverInfo":{{"name":"fake","version":"0.1.0"}}}}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"{tool}","description":"fake","inputSchema":{{"type":"object","properties":{{}}}}}}]}}}}\n'
      ;;
  esac
done
"#
    )
}

/// Write `scripts` (server name, script body) as executables and a
/// `servers.toml` naming them; returns the `servers.toml` path.
pub(super) fn servers_toml(dir: &Path, scripts: &[(&str, String)]) -> std::path::PathBuf {
    let mut toml = String::new();
    for (name, body) in scripts {
        let script = dir.join(format!("{name}.sh"));
        // #10248: no write fd to the stub in this process.
        trusty_common::exec_stub::write_executable(&script, body).expect("write stub");
        toml.push_str(&format!(
            "[[servers]]\nname = {name:?}\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            script.display().to_string()
        ));
    }
    let path = dir.join("servers.toml");
    std::fs::write(&path, toml).expect("write servers.toml");
    path
}

/// [`answering_server`] that first appends one line to `spawns`, so a test
/// counts how many times the server was started.
pub(super) fn counting_server(spawns: &Path, tool: &str, delay_secs: u32) -> String {
    let body = answering_server(tool, delay_secs);
    let body = body.trim_start_matches("#!/bin/sh\n");
    format!("#!/bin/sh\necho spawned >> '{}'\n{body}", spawns.display())
}

/// How many times the server logging to `spawns` was started.
pub(super) fn spawn_count(spawns: &Path) -> usize {
    std::fs::read_to_string(spawns).map_or(0, |s| s.lines().count())
}

/// #12655: a server that is slow to start but healthy is in the FIRST model
/// request, every request of the engine carries the same tool list, and each
/// server is started once across two asks. The slow server answers 4 s after
/// it starts: past any short startup grace, well inside the 10 s handshake
/// bound. Asserted on counters and the recorded requests, not on timing.
#[cfg(unix)]
#[tokio::test]
async fn a_slow_server_is_in_every_request_and_spawned_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fast_log = tmp.path().join("trusty-memory.spawns");
    let slow_log = tmp.path().join("trusty-search.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[
            (
                "trusty-memory",
                counting_server(&fast_log, "memory_recall", 0),
            ),
            ("trusty-search", counting_server(&slow_log, "search", 4)),
        ],
    );
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let engine = AskEngine::new(home, llm.clone()).with_mcp_config(toml);
    engine.ask("first").await.expect("the first ask answers");
    engine.ask("second").await.expect("the second ask answers");

    let requests = llm.requests();
    assert_eq!(requests.len(), 2, "one model request per ask");
    let first = serde_json::to_string(&requests[0].tools).expect("serialise tools");
    let second = serde_json::to_string(&requests[1].tools).expect("serialise tools");
    assert!(
        first.contains("mcp__trusty-search__search"),
        "a slow but healthy server must be in the first request: {first}",
    );
    assert!(
        first.contains("mcp__trusty-memory__memory_recall"),
        "the fast server is in the first request: {first}",
    );
    assert_eq!(first, second, "every request carries the same tool list");
    assert_eq!(spawn_count(&fast_log), 1, "trusty-memory is spawned once");
    assert_eq!(spawn_count(&slow_log), 1, "trusty-search is spawned once");
}

/// #12655: engines sharing one [`SharedMcp`], as a daemon's per-ask engines
/// do, start each server once. [`AskEngine::start_mcp`] pays the cold start
/// before any ask, so no ask spawns a server, and both requests carry the
/// same tool list with the slow server in it.
#[cfg(unix)]
#[tokio::test]
async fn engines_sharing_the_set_spawn_each_server_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fast_log = tmp.path().join("trusty-memory.spawns");
    let slow_log = tmp.path().join("trusty-search.spawns");
    let toml = servers_toml(
        tmp.path(),
        &[
            (
                "trusty-memory",
                counting_server(&fast_log, "memory_recall", 0),
            ),
            ("trusty-search", counting_server(&slow_log, "search", 2)),
        ],
    );
    let shared = SharedMcp::default();
    let llm = Arc::new(Scripted::new(vec![text("one"), text("two")]));
    let engine = || {
        AskEngine::new(home.clone(), llm.clone())
            .with_mcp_config(toml.clone())
            .with_shared_mcp(shared.clone())
    };

    engine().start_mcp().await;
    assert_eq!(
        (spawn_count(&fast_log), spawn_count(&slow_log)),
        (1, 1),
        "start_mcp starts every server before any ask",
    );
    engine().ask("first").await.expect("the first ask answers");
    engine()
        .ask("second")
        .await
        .expect("the second ask answers");

    let requests = llm.requests();
    assert_eq!(requests.len(), 2, "one model request per ask");
    let first = serde_json::to_string(&requests[0].tools).expect("serialise tools");
    let second = serde_json::to_string(&requests[1].tools).expect("serialise tools");
    assert!(
        first.contains("mcp__trusty-search__search"),
        "the slow server is in the first request: {first}",
    );
    assert_eq!(first, second, "every request carries the same tool list");
    assert_eq!(
        (spawn_count(&fast_log), spawn_count(&slow_log)),
        (1, 1),
        "no ask spawned a server again",
    );
}
