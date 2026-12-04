//! MCP startup before an ask's first model request (#12655).
//!
//! Why: the first ask per daemon waited about 10 s before its first model
//! request, because the ask waited for every MCP server's handshake, and one
//! server that never answered held the request for the whole handshake bound.
//! What: real stdio fake servers from a temp `servers.toml` — one that answers
//! at once, one that answers after a short delay, one that never answers — and
//! a scripted adapter that records when the first request goes out and which
//! tools it lists. The wedged server's bound is ten seconds, so the timing
//! assertion has seconds of margin on either side and does not depend on a
//! fast host.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Scripted, instance, text};
use crate::ask::AskEngine;

/// A server script that answers `initialize` and advertises `tool`, after
/// sleeping `delay_secs`. Ids follow a fresh client: `initialize`=1,
/// `tools/list`=2.
fn answering_server(tool: &str, delay_secs: u32) -> String {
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

/// A server that starts and never speaks MCP: the cold trusty-search shape.
const WEDGED_SERVER: &str = "#!/bin/sh\nexec sleep 3600\n";

/// Write `scripts` (server name, script body) as executables and a
/// `servers.toml` naming them; returns the `servers.toml` path.
fn servers_toml(dir: &Path, scripts: &[(&str, String)]) -> std::path::PathBuf {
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

/// Ask once against `servers`; returns how long after the ask started the
/// first model request went out, and the tool names that request listed.
async fn first_request(servers: &[(&str, String)]) -> (Duration, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let toml = servers_toml(tmp.path(), servers);
    let sent: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let hook = Arc::clone(&sent);
    let llm = Arc::new(Scripted::new(vec![text("ok")]).on_call(move || {
        hook.lock().expect("lock").get_or_insert_with(Instant::now);
    }));
    let started = Instant::now();
    AskEngine::new(home, llm.clone())
        .with_mcp_config(toml)
        .ask("hi")
        .await
        .expect("the ask answers");
    let at = sent
        .lock()
        .expect("lock")
        .expect("a model request went out");
    let tools = serde_json::to_string(&llm.requests()[0].tools).expect("serialise tools");
    (at.duration_since(started), tools)
}

/// #12655: a server that never answers must not hold the first model request
/// for the 10 s handshake bound, and the ready server's tool is still listed.
/// The bound is 6 s: the 1.5 s startup grace (`MCP_STARTUP_GRACE`) plus
/// 4.5 s for the ready server to start on a loaded host. Before the fix the
/// request waited 10 s or more.
#[cfg(unix)]
#[tokio::test]
async fn a_wedged_server_does_not_hold_the_first_request() {
    let (elapsed, tools) = first_request(&[
        ("trusty-memory", answering_server("memory_recall", 0)),
        ("trusty-search", WEDGED_SERVER.to_string()),
    ])
    .await;
    assert!(
        elapsed < Duration::from_secs(6),
        "the first model request waited {elapsed:?} on a server that never answers",
    );
    assert!(
        tools.contains("mcp__trusty-memory__memory_recall"),
        "the ready server's tool must be in the first request: {tools}",
    );
}

/// #12655: a server that answers one second after a ready one is still in the
/// first request; the startup grace leaves out only a server still silent
/// after it. Passes before and after the fix.
#[cfg(unix)]
#[tokio::test]
async fn a_server_ready_within_the_grace_is_listed_in_the_first_request() {
    let (_, tools) = first_request(&[
        ("trusty-memory", answering_server("memory_recall", 0)),
        ("trusty-search", answering_server("search", 1)),
    ])
    .await;
    assert!(
        tools.contains("mcp__trusty-memory__memory_recall"),
        "the ready server's tool is listed: {tools}",
    );
    assert!(
        tools.contains("mcp__trusty-search__search"),
        "a server ready within the grace is listed: {tools}",
    );
}

/// [`answering_server`] that first appends one line to `spawns`, so a test
/// counts how many times the server was started.
fn counting_server(spawns: &Path, tool: &str, delay_secs: u32) -> String {
    let body = answering_server(tool, delay_secs);
    let body = body.trim_start_matches("#!/bin/sh\n");
    format!("#!/bin/sh\necho spawned >> '{}'\n{body}", spawns.display())
}

/// How many times the server logging to `spawns` was started.
fn spawn_count(spawns: &Path) -> usize {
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
