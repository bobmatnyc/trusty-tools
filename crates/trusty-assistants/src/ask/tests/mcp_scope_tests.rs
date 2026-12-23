//! The instance's `[mcp]` table scopes what an ask spawns (#12453).
//!
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use trusty_mcp::config::{McpConfigFile, McpServerConfig, McpTransport};

use super::{Scripted, instance, text};
use crate::ask::AskEngine;
use crate::ask::mcp_scope::{ask_wants, scoped_servers};
use crate::assistants::McpOverrides;

fn stdio(name: &str, command: &Path) -> McpServerConfig {
    McpServerConfig::new(
        name,
        McpTransport::Stdio {
            command: command.display().to_string(),
            args: vec!["serve".to_string()],
            env: Default::default(),
        },
    )
}

#[test]
fn slack_is_wanted_only_where_the_instance_lists_it() {
    let none = McpOverrides::default();
    let listed = McpOverrides {
        servers: vec![stdio("slack-mcp", Path::new("slack-mcp"))],
        disabled: Vec::new(),
    };
    assert!(!ask_wants("slack-mcp", &none));
    assert!(ask_wants("slack-mcp", &listed));
    assert!(ask_wants("trusty-search", &none));
    assert!(!ask_wants("granola-notes", &listed));
}

#[test]
fn a_disabled_server_is_not_spawned() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("servers.toml");
    McpConfigFile::new(vec![
        stdio("trusty-search", Path::new("trusty-search")),
        stdio("trusty-memory", Path::new("trusty-memory")),
    ])
    .save(&global)
    .unwrap();
    let overrides = McpOverrides {
        servers: Vec::new(),
        disabled: vec!["trusty-search".to_string()],
    };

    let scoped = scoped_servers(&global, &overrides).unwrap();
    let file = McpConfigFile::load(scoped.path()).unwrap();
    let enabled: Vec<&str> = file
        .servers
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(enabled, ["trusty-memory"]);
    let path = scoped.path().to_path_buf();
    drop(scoped);
    assert!(!path.exists(), "the scoped file is removed after the load");
}

/// A server stub that leaves `marker` when it starts.
#[cfg(unix)]
fn stub(dir: &Path, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let marker = dir.join(format!("{name}.started"));
    let script = dir.join(format!("{name}.sh"));
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(
        &script,
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    (script, marker)
}

/// Run one ask for `home` against `global`; the tool names the model saw.
#[cfg(unix)]
async fn offered_tools(home: crate::assistants::AssistantHome, global: &Path) -> Vec<String> {
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(global)
        .ask("hi")
        .await
        .unwrap();
    llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect()
}

/// Why: an instance that does not list `slack-mcp` in `[mcp]` must not get
/// it, even when the global file enables it; the instance that lists it
/// does, from its own entry.
#[cfg(unix)]
#[tokio::test]
async fn another_instance_gets_no_slack_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let (global_script, global_marker) = stub(tmp.path(), "global-slack");
    let (own_script, own_marker) = stub(tmp.path(), "own-slack");
    let global = tmp.path().join("servers.toml");
    McpConfigFile::new(vec![stdio("slack-mcp", &global_script)])
        .save(&global)
        .unwrap();

    let other_root = tempfile::tempdir().unwrap();
    let offered = offered_tools(instance(&other_root), &global).await;
    assert!(
        !global_marker.exists(),
        "slack-mcp started for an instance that does not list it"
    );
    assert!(offered.iter().all(|t| !t.contains("slack")), "{offered:?}");

    let own_root = tempfile::tempdir().unwrap();
    let home = instance(&own_root);
    std::fs::write(
        home.config_path(),
        format!(
            "[[mcp.servers]]\nname = \"slack-mcp\"\n[mcp.servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            own_script.display().to_string()
        ),
    )
    .unwrap();
    offered_tools(home, &global).await;
    assert!(
        own_marker.exists(),
        "the listing instance starts its own slack-mcp entry"
    );
    assert!(!global_marker.exists());
}
