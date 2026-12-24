//! Retrying the servers that did not connect, and merging them in (#14134).
//!
//! Why: a long-lived caller folds a retry into the set it already holds; the
//! servers already connected must keep their clients.
//! What: shell-script stdio servers that log each start to a file and fail
//! their first `fails` starts by exiting before the handshake.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tempfile::tempdir;

use super::support::{global_file, one_stdio_server};
use crate::mcp::McpToolSet;

#[cfg(unix)]
/// A server that logs each start to `spawns`, exits on its first `fails`
/// starts, and otherwise answers `initialize` and advertises `tool`.
fn flaky_server(spawns: &Path, tool: &str, fails: u32) -> String {
    let log = spawns.display();
    format!(
        r#"#!/bin/sh
echo spawned >> '{log}'
n=$(wc -l < '{log}')
if [ "$n" -le {fails} ]; then exit 0; fi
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

#[cfg(unix)]
/// Write `body` as the executable `<dir>/<name>.sh` and return its path.
fn script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(format!("{name}.sh"));
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&path, body).expect("write stub");
    path.display().to_string()
}

#[cfg(unix)]
/// How many times the server logging to `spawns` was started.
fn spawn_count(spawns: &Path) -> usize {
    std::fs::read_to_string(spawns).map_or(0, |s| s.lines().count())
}

const BUDGET: Duration = Duration::from_secs(5);

/// #14134: a server that could not start is unconnected; a disabled one is
/// refused by its configuration and is not.
#[tokio::test]
async fn a_failed_spawn_is_unconnected_and_a_disabled_server_is_not() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let mut text = one_stdio_server("ghost", "/nonexistent/mcp/ghost-14134");
    text.push_str(
        "[[servers]]\nname = \"off\"\nenabled = false\n[servers.transport]\ntype = \"stdio\"\ncommand = \"/bin/echo\"\n",
    );
    let global = global_file(home.path(), &text);

    let set = McpToolSet::load_at(&global, project.path()).await;

    assert_eq!(set.unconnected(), ["ghost".to_string()]);
}

/// #14134: a retry of the unconnected server adds its tool; the connected
/// server is not started again and its tool is the same `Arc`.
#[cfg(unix)]
#[tokio::test]
async fn a_retried_server_joins_the_set_and_the_connected_one_stays() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let alpha_log = home.path().join("alpha.spawns");
    let beta_log = home.path().join("beta.spawns");
    let alpha = script(home.path(), "alpha", &flaky_server(&alpha_log, "a", 0));
    let beta = script(home.path(), "beta", &flaky_server(&beta_log, "b", 1));
    let mut text = one_stdio_server("alpha", &alpha);
    text.push_str(&one_stdio_server("beta", &beta));
    let global = global_file(home.path(), &text);
    let all = |_: &str| true;

    let set = McpToolSet::load_at_only_within(&global, project.path(), &all, BUDGET).await;
    assert_eq!(set.tool_names(), ["mcp__alpha__a"]);
    assert_eq!(set.unconnected(), ["beta".to_string()]);

    let only_beta = |name: &str| name == "beta";
    let retried =
        McpToolSet::load_at_only_within(&global, project.path(), &only_beta, BUDGET).await;
    let merged = set.merged_with(retried);

    assert_eq!(merged.tool_names(), ["mcp__alpha__a", "mcp__beta__b"]);
    assert!(
        merged.unconnected().is_empty(),
        "{:?}",
        merged.unconnected()
    );
    assert!(
        merged.diagnostics().statuses.iter().all(|s| s.usable),
        "{:?}",
        merged.diagnostics().statuses,
    );
    assert!(
        Arc::ptr_eq(&set.tools[0], &merged.tools[0]),
        "the connected server's tool is the same live client",
    );
    assert_eq!(spawn_count(&alpha_log), 1, "alpha is never started again");
    assert_eq!(
        spawn_count(&beta_log),
        2,
        "beta failed once, then connected"
    );
}

/// #14134: a server that fails its retry stays unconnected and unusable;
/// nothing reports it as connected.
#[tokio::test]
async fn a_server_that_fails_again_stays_unconnected() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(
        home.path(),
        &one_stdio_server("ghost", "/nonexistent/mcp/ghost-14134"),
    );
    let all = |_: &str| true;

    let set = McpToolSet::load_at_only_within(&global, project.path(), &all, BUDGET).await;
    let retried = McpToolSet::load_at_only_within(&global, project.path(), &all, BUDGET).await;
    let merged = set.merged_with(retried);

    assert_eq!(merged.unconnected(), ["ghost".to_string()]);
    assert!(merged.is_empty());
    assert_eq!(
        merged.diagnostics().statuses.len(),
        1,
        "one status, replaced"
    );
    assert!(!merged.diagnostics().statuses[0].usable);
}
