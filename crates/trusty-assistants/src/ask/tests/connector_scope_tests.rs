//! An instance-scoped connector in an ask: `trusty-things` (#12453 M39).
//!
//! Why: a connector defined in one instance's `[mcp]` table must reach that
//! instance only, offer only its read tools, and an MCP scope that cannot be
//! resolved must refuse the ask, never fall back to the global servers.
//! What: a stdio fixture server (local shell script, synthetic tool names
//! only) advertising the nine read tools plus one control tool, wired into
//! one instance's `config.toml` or into the global `servers.toml`. The
//! assertions read the tools the scripted model was offered, the fixture's
//! start marker and its `tools/call` log; nothing reaches a live connector.
//! Test: this module IS the test surface.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use trusty_code::mcp::composed_name;

use super::{Scripted, text, tool_call};
use crate::ask::threads::THREADS_DIR;
use crate::ask::{AskEngine, AskError, Origin, SharedMcp, ThreadRef};
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// The connector's server name.
const SERVER: &str = "trusty-things";

/// The nine read tools the staged connector proxies.
const NINE_READS: &[&str] = &[
    "locations_list",
    "rooms_list",
    "devices_list",
    "device_get",
    "devices_active",
    "devices_battery",
    "scenes_list",
    "rules_list",
    "routines_list",
];

/// A control tool the upstream service also has; never offered.
const CONTROL: &str = "device_command";

/// A stdio MCP server. `{STARTED}` is created on `initialize`; each
/// `tools/call` request line is appended to `{CALLS}`. Every reply echoes the
/// request id, read with parameter expansion so no request spawns a process.
// #14051: a `memory_list` of the `prompts` room is the read wrapper's own
// lookup, never a model call; it answers no drawer and is not logged.
const SERVER_SCRIPT: &str = r#"#!/bin/sh
while IFS= read -r line; do
  rest=${line#*\"id\":}
  id=${rest%%[!0-9]*}
  case "$line" in
    *'"method":"initialize"'*)
      : > '{STARTED}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{TOOLS}]}}\n' "$id"
      ;;
    *'"name":"palace_list"'*)
      printf '%s\n' "$line" >> '{CALLS}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"palaces\\":[{PALACES}]}"}]}}\n' "$id"
      ;;
    *'"room":"prompts"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"drawers\\":[]}"}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '%s\n' "$line" >> '{CALLS}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"fixture ok"}]}}\n' "$id"
      ;;
  esac
done
"#;

/// One fixture server on disk.
pub(super) struct Fixture {
    pub(super) script: PathBuf,
    pub(super) started: PathBuf,
    calls: PathBuf,
}

impl Fixture {
    /// The `tools/call` lines the server received.
    pub(super) fn calls(&self) -> String {
        std::fs::read_to_string(&self.calls).unwrap_or_default()
    }
}

/// Write a fixture named `tag` under `dir` serving `tools`, and run it once
/// with no input so a new executable's first launch is paid outside the MCP
/// handshake bound.
pub(super) fn fixture(dir: &Path, tag: &str, tools: &[&str]) -> Fixture {
    fixture_listing(dir, tag, tools, &[])
}

/// [`fixture`] whose `palace_list`, when served, lists `palaces` (#13892).
pub(super) fn fixture_listing(dir: &Path, tag: &str, tools: &[&str], palaces: &[&str]) -> Fixture {
    let script = dir.join(format!("{tag}.sh"));
    let started = dir.join(format!("{tag}.started"));
    let calls = dir.join(format!("{tag}.calls"));
    let listed: Vec<String> = tools
        .iter()
        .map(|t| {
            format!(
                r#"{{"name":"{t}","description":"fixture tool","inputSchema":{{"type":"object","properties":{{}}}}}}"#
            )
        })
        .collect();
    let body = SERVER_SCRIPT
        .replace("{STARTED}", &started.display().to_string())
        .replace("{CALLS}", &calls.display().to_string())
        .replace("{TOOLS}", &listed.join(","))
        .replace("{PALACES}", &quoted_ids(palaces));
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&script, &body).expect("write fixture");
    std::process::Command::new(&script)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("warm the fixture");
    Fixture {
        script,
        started,
        calls,
    }
}

/// `ids` as the items of a JSON array inside a JSON string, escaped for the
/// fixture's `printf` format: `\\"a\\",\\"b\\"` (#13892).
fn quoted_ids(ids: &[&str]) -> String {
    ids.iter()
        .map(|id| format!(r#"\\"{id}\\""#))
        .collect::<Vec<_>>()
        .join(",")
}

/// The nine reads plus the control tool.
pub(super) fn things_tools() -> Vec<&'static str> {
    let mut tools = NINE_READS.to_vec();
    tools.push(CONTROL);
    tools
}

/// One `[[servers]]` / `[[mcp.servers]]` stdio entry naming `script`.
fn entry(prefix: &str, name: &str, script: &Path) -> String {
    format!(
        "[[{prefix}servers]]\nname = \"{name}\"\n[{prefix}servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n\n",
        script.display().to_string()
    )
}

/// A global `servers.toml` under `dir` holding `entries` (`(name, script)`).
pub(super) fn global(dir: &Path, entries: &[(&str, &Path)]) -> PathBuf {
    let path = dir.join("servers.toml");
    let body: String = entries
        .iter()
        .map(|(name, script)| entry("", name, script))
        .collect();
    std::fs::write(&path, body).expect("write servers.toml");
    path
}

/// A provisioned home for instance `id` under `root`.
pub(super) fn home(root: &Path, id: &str) -> AssistantHome {
    let id = AssistantInstanceId::new(id).expect("valid id");
    let home = AssistantHome::under(root.join("trusty-agents"), id);
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), "You answer home questions.\n")
        .expect("write instructions");
    home
}

/// Give `home` an `[mcp]` table defining `trusty-things` as `script`.
pub(super) fn define_things(home: &AssistantHome, script: &Path) {
    std::fs::write(home.config_path(), entry("mcp.", SERVER, script)).expect("write config.toml");
}

/// Run one ask whose model first calls each of `calls`; the sorted
/// `trusty-things` tools the model was offered on its first request.
async fn offered_things(home: AssistantHome, servers: &Path, calls: &[&str]) -> Vec<String> {
    let mut script: Vec<_> = calls
        .iter()
        .map(|name| tool_call(name, json!({})))
        .collect();
    script.push(text("ok"));
    let llm = Arc::new(Scripted::new(script));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers)
        .ask("hi")
        .await
        .expect("the ask answers");
    let prefix = composed_name(SERVER, "");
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

/// The nine composed read names, sorted.
fn nine_composed() -> Vec<String> {
    let mut names: Vec<String> = NINE_READS
        .iter()
        .map(|t| composed_name(SERVER, t))
        .collect();
    names.sort();
    names
}

/// Why: (a) an instance whose own `[mcp]` table defines `trusty-things` is
/// offered its read tools, and a read call reaches the server.
#[tokio::test]
async fn an_instance_defining_trusty_things_reads_through_it() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = global(tmp.path(), &[]);
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);

    let read = composed_name(SERVER, "devices_list");
    let offered = offered_things(a, &servers, &[&read]).await;

    assert_eq!(offered, nine_composed());
    assert!(
        own.calls().contains(r#""name":"devices_list""#),
        "the read never reached the server: {:?}",
        own.calls()
    );
}

/// Why: (b) a second instance with no `trusty-things` in its own table sees
/// no tool of it, even when the global file names the server; the defining
/// instance still does.
#[tokio::test]
async fn another_instance_sees_no_trusty_things_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let shared = fixture(tmp.path(), "shared", &things_tools());
    let servers = global(tmp.path(), &[(SERVER, &shared.script)]);
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);
    let b = home(tmp.path(), "home-b");

    let offered_b = offered_things(b, &servers, &[]).await;
    assert!(offered_b.is_empty(), "{offered_b:?}");
    assert!(
        !shared.started.exists(),
        "the global entry was started for home-b"
    );

    let offered_a = offered_things(a, &servers, &[]).await;
    assert_eq!(offered_a, nine_composed());
    assert!(!shared.started.exists(), "home-a uses its own entry");
}

/// Why: (c) exactly the nine reads are offered; a control tool the server
/// advertises is not, and a model call to it never reaches the server.
#[tokio::test]
async fn a_trusty_things_tool_off_the_read_list_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = global(tmp.path(), &[]);
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);

    let control = composed_name(SERVER, CONTROL);
    let offered = offered_things(a, &servers, &[&control]).await;

    assert_eq!(offered, nine_composed());
    assert!(!own.calls().contains(CONTROL), "{:?}", own.calls());
}

/// Why: the Fail-Open Check — a global file that does not parse leaves the
/// instance's merged scope unknown, so the ask is refused before any model
/// request; it never runs on the instance's servers alone or on none.
#[tokio::test]
async fn an_unresolvable_scope_refuses_the_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = tmp.path().join("servers.toml");
    std::fs::write(&servers, "[[servers]\nnot toml").unwrap();
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);

    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    let err = AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .ask("hi")
        .await
        .expect_err("an unresolvable MCP scope must refuse the ask");

    assert!(err.to_string().contains("MCP servers"), "{err}");
    assert!(llm.requests().is_empty(), "the model was asked anyway");
    assert!(!own.started.exists(), "a server started for a refused ask");
}

/// A secret-looking value on the broken line of a global servers file.
const CANARY: &str = "SECRET-CANARY";

/// Why: a refusal must not echo the servers file. The TOML parser's full
/// message quotes the offending source line, and that file holds `env` and
/// `headers` values; the refusal and the thread's `failed` record carry only
/// the parser's first line (the position).
#[tokio::test]
async fn a_refusal_never_echoes_the_servers_file() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = tmp.path().join("servers.toml");
    std::fs::write(
        &servers,
        format!("[[servers]]\nname = \"x\"\ntoken = \"{CANARY}\n"),
    )
    .unwrap();
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);

    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "k-1".into(),
    };
    let err = AskEngine::new(a.clone(), llm.clone())
        .with_mcp_config(&servers)
        .with_thread(Some(thread))
        .ask("hi")
        .await
        .expect_err("an unresolvable MCP scope must refuse the ask");

    let text = err.to_string();
    assert!(text.contains("MCP servers"), "{text}");
    assert!(
        !text.contains(CANARY),
        "the refusal echoes the file: {text}"
    );
    let records: Vec<String> = std::fs::read_dir(a.stores_dir().join(THREADS_DIR))
        .expect("thread dir")
        .map(|e| std::fs::read_to_string(e.expect("entry").path()).expect("thread file"))
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert!(records[0].contains("failed"), "{}", records[0]);
    assert!(
        !records[0].contains(CANARY),
        "the failed record echoes the file: {}",
        records[0]
    );
}

/// Why: rung 5 failure path — the daemon's `start_mcp` on an unresolvable
/// scope only warns, and the next ask on that shared set is still refused
/// with [`AskError::McpScope`] before any model request.
#[tokio::test]
async fn an_ask_after_a_failed_start_mcp_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = tmp.path().join("servers.toml");
    std::fs::write(&servers, "[[servers]\nnot toml").unwrap();
    let a = home(tmp.path(), "home-a");
    define_things(&a, &own.script);
    let shared = SharedMcp::default();
    let llm = Arc::new(Scripted::new(vec![text("ok")]));

    AskEngine::new(a.clone(), llm.clone())
        .with_mcp_config(&servers)
        .with_shared_mcp(shared.clone())
        .start_mcp()
        .await;
    let result = AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .with_shared_mcp(shared)
        .ask("hi")
        .await;

    assert!(matches!(result, Err(AskError::McpScope(_))), "{result:?}");
    assert!(llm.requests().is_empty(), "the model was asked anyway");
    assert!(!own.started.exists(), "a server started for a refused ask");
}

/// Why: the Fail-Open Check's other arm — an `[mcp]` table that does not
/// match its schema refuses the MCP load, never loading the global servers.
/// An ask's own config read refuses such a table first, so this arm is
/// reached when the file changes between that read and the load; the test
/// calls the load directly, with the home as its project root.
#[tokio::test]
async fn a_malformed_mcp_table_refuses_the_mcp_load() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = fixture(tmp.path(), "shared", &["session_list"]);
    let servers = global(tmp.path(), &[("trusty-mpm", &shared.script)]);
    let a = home(tmp.path(), "home-a");
    std::fs::write(a.config_path(), "[mcp]\nservers = \"not-a-list\"\n").unwrap();

    let root = a.path().to_path_buf();
    let engine = AskEngine::new(a, Arc::new(Scripted::new(Vec::new()))).with_mcp_config(&servers);
    let Err(err) = engine.mcp_tools(&root).await else {
        panic!("a malformed [mcp] table must refuse the load");
    };

    assert!(matches!(err, AskError::McpScope(_)), "{err}");
    assert!(!shared.started.exists(), "the global servers were loaded");
}

/// Why: point 5 — an instance with no `[mcp]` table sees what it saw before
/// the connector: the global allowlisted servers, and no `trusty-things`
/// even when the global file names it.
#[tokio::test]
async fn an_instance_without_a_table_sees_the_global_reads_only() {
    let tmp = tempfile::tempdir().unwrap();
    let mpm = fixture(tmp.path(), "mpm", &["session_list", "session_kill"]);
    let shared = fixture(tmp.path(), "shared", &things_tools());
    let servers = global(
        tmp.path(),
        &[("trusty-mpm", &mpm.script), (SERVER, &shared.script)],
    );
    let b = home(tmp.path(), "home-b");

    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    AskEngine::new(b, llm.clone())
        .with_mcp_config(&servers)
        .ask("hi")
        .await
        .expect("the ask answers");
    let mcp: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .filter(|name| name.starts_with("mcp__"))
        .collect();

    assert_eq!(mcp, [composed_name("trusty-mpm", "session_list")]);
    assert!(!shared.started.exists());
}

/// Why: #12453 M42 — an ask reads only the asking instance's own palace. A
/// `memory_recall` naming another instance's palace is refused before the
/// call, so the server never sees that id; a recall naming no palace reaches
/// the server with the instance's own (its id, with no `[memory] palace`).
#[tokio::test]
async fn an_ask_never_forwards_another_instances_palace_id_to_trusty_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = fixture(
        tmp.path(),
        "memory",
        &["memory_recall", "memory_recall_all", "palace_list"],
    );
    let servers = global(tmp.path(), &[("trusty-memory", &memory.script)]);
    let a = home(tmp.path(), "home-a");

    let recall = composed_name("trusty-memory", "memory_recall");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(&recall, json!({ "palace": "home-b", "query": "plans" })),
        tool_call(&recall, json!({ "query": "plans" })),
        text("ok"),
    ]));
    AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .ask("hi")
        .await
        .expect("the ask answers");

    let calls = memory.calls();
    assert!(
        !calls.contains("home-b"),
        "a foreign palace reached the server: {calls}"
    );
    // #12453 M47: the own palace is the derived `assistant-<hash>`.
    let own = format!(
        r#""palace":"{}""#,
        crate::assistants::derived_palace("home-a")
    );
    assert!(calls.contains(&own), "{calls}");
    assert_eq!(calls.lines().count(), 1, "{calls}");
}
