//! Izzie's read-only `metro-north` MCP server in an ask (#12981).
//!
//! Why: the ask spawns only servers on the read-only allowlist, so an
//! instance whose `[mcp]` table defines `metro-north` got no train tool. The
//! allowlist row names exactly two tools; any other tool of that server must
//! still be dropped. The server is instance-scoped: a global entry reaches no
//! instance whose own table omits it.
//! What: a stdio fixture named `metro-north` (local script, synthetic tool
//! names) wired into one instance's `[mcp]` table or the global
//! `servers.toml`; the assertions read the tools the scripted model was
//! offered, the fixture's start marker and its `tools/call` log.
//! Test: this module IS the test surface.

#![cfg(unix)]

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use trusty_code::mcp::composed_name;

use super::connector_scope_tests::{fixture, global, home};
use super::{Scripted, text, tool_call};
use crate::ask::AskEngine;
use crate::assistants::AssistantHome;

/// The server name.
const SERVER: &str = "metro-north";

/// The two allowlisted reads.
const READS: &[&str] = &["metro_north_departures", "metro_north_alerts"];

/// A third tool the server may advertise; not on the allowlist.
const UNLISTED: &str = "metro_north_fares";

/// Give `home` an `[mcp]` table defining `metro-north` as `script`.
fn define_metro_north(home: &AssistantHome, script: &Path) {
    let body = format!(
        "[[mcp.servers]]\nname = \"{SERVER}\"\n[mcp.servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
        script.display().to_string()
    );
    std::fs::write(home.config_path(), body).expect("write config.toml");
}

/// Run one ask whose model first calls each of `calls`; the sorted
/// `metro-north` tools the model was offered on its first request.
async fn offered(home: AssistantHome, servers: &Path, calls: &[&str]) -> Vec<String> {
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
    let mut names: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    names.sort();
    names
}

/// The two composed read names, sorted.
fn reads_composed() -> Vec<String> {
    let mut names: Vec<String> = READS.iter().map(|t| composed_name(SERVER, t)).collect();
    names.sort();
    names
}

/// Why: #12981 — before the allowlist row the server was never spawned and
/// the model saw no train tool; now both reads are offered and a call
/// reaches the server.
#[tokio::test]
async fn an_instance_defining_metro_north_is_offered_its_two_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let own = fixture(tmp.path(), "mnr", READS);
    let servers = global(tmp.path(), &[]);
    let owner = home(tmp.path(), "owner");
    define_metro_north(&owner, &own.script);

    let read = composed_name(SERVER, "metro_north_departures");
    let names = offered(owner, &servers, &[&read]).await;

    assert_eq!(names, reads_composed());
    assert!(
        own.calls().contains(r#""name":"metro_north_departures""#),
        "the read never reached the server: {:?}",
        own.calls()
    );
}

/// Why: #12981 — the row is exact: a third tool the server advertises is
/// not offered, and a model call to it never reaches the server.
#[tokio::test]
async fn a_third_metro_north_tool_is_still_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tools = READS.to_vec();
    tools.push(UNLISTED);
    let own = fixture(tmp.path(), "mnr", &tools);
    let servers = global(tmp.path(), &[]);
    let owner = home(tmp.path(), "owner");
    define_metro_north(&owner, &own.script);

    let unlisted = composed_name(SERVER, UNLISTED);
    let names = offered(owner, &servers, &[&unlisted]).await;

    assert_eq!(names, reads_composed());
    assert!(!own.calls().contains(UNLISTED), "{:?}", own.calls());
}

/// Why: #12981 — `metro-north` is instance-scoped: a global-only entry is
/// never started for an instance whose own table omits it, so a generic
/// instance is offered no train tool.
#[tokio::test]
async fn a_global_only_metro_north_reaches_no_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = fixture(tmp.path(), "mnr-shared", READS);
    let servers = global(tmp.path(), &[(SERVER, &shared.script)]);
    let generic = home(tmp.path(), "generic");

    let names = offered(generic, &servers, &[]).await;

    assert!(names.is_empty(), "{names:?}");
    assert!(
        !shared.started.exists(),
        "the global entry was started for a generic instance"
    );
}
