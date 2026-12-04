//! Assembling the set and registering it (#5428).

use tempfile::tempdir;

use super::support::{global_file, one_stdio_server};
use crate::mcp::{McpToolSet, register_configured_tools};
use crate::tools::registry::ToolRegistry;

/// Why: nothing configured must be an empty set with no findings — the
/// no-op case every machine without a `servers.toml` takes.
#[tokio::test]
async fn an_unconfigured_run_registers_nothing_and_reports_nothing() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");

    let set = McpToolSet::load_at(&home.path().join("servers.toml"), project.path()).await;
    let mut registry = ToolRegistry::new();
    let diagnostics = register_configured_tools(&mut registry, &set);

    assert!(set.is_empty());
    assert!(diagnostics.statuses.is_empty());
    assert!(diagnostics.issues.is_empty());
    assert_eq!(diagnostics.usable_count(), 0);
}

/// Why: the isolation contract. Two servers, both unstartable — each must be
/// reported on its own and neither may abort the load or panic.
#[tokio::test]
async fn a_failed_server_does_not_stop_the_others() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let mut text = one_stdio_server("ghost-a", "/nonexistent/mcp/a-5428");
    text.push_str(&one_stdio_server("ghost-b", "/nonexistent/mcp/b-5428"));
    let global = global_file(home.path(), &text);

    let set = McpToolSet::load_at(&global, project.path()).await;
    let diagnostics = set.diagnostics();

    assert_eq!(diagnostics.statuses.len(), 2, "both are reported");
    assert!(diagnostics.statuses.iter().all(|s| !s.usable));
    assert!(
        diagnostics.statuses[1]
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("b-5428")),
        "the second server was still attempted: {:?}",
        diagnostics.statuses[1],
    );
    assert!(set.tool_names().is_empty());
}

/// Why: a malformed global file must reach the caller as a finding, not as a
/// quiet empty catalog — the Fail-Open Check, asserted at the level the two
/// registration sites actually see.
#[tokio::test]
async fn a_malformed_global_file_reaches_the_diagnostics() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "not = = toml [[[");

    let set = McpToolSet::load_at(&global, project.path()).await;
    let mut registry = ToolRegistry::new();
    let diagnostics = register_configured_tools(&mut registry, &set);

    assert!(diagnostics.tools.is_empty());
    assert!(
        !diagnostics.issues.is_empty(),
        "a broken file MUST be reported, never read as an empty catalog",
    );
    diagnostics.log();
}

/// Why: `load` is the only path that reads the OPERATOR's real
/// `~/.trusty-tools/mcp/servers.toml`, and a `cargo test` run must never spawn
/// their actual daemons as a side effect — the same production-state refusal
/// `trusty_common::running_under_test_harness` gates the search-index writes
/// with (#4255). Without it, every full-pipeline test in this crate starts the
/// developer's whole MCP fleet and blows its deadline.
#[tokio::test]
async fn the_live_path_loads_nothing_under_a_test_harness() {
    let project = tempdir().expect("tempdir");

    let set = McpToolSet::load(project.path()).await;

    assert!(set.is_empty());
    assert!(set.diagnostics().statuses.is_empty());
}

/// Why: #11650 — `load_at_only` must not spawn a server the caller did not
/// ask for. Each server is a script that leaves a marker when it starts, so
/// "not spawned" is observed directly, not inferred from the diagnostics.
#[cfg(unix)]
#[tokio::test]
async fn an_unwanted_server_is_never_spawned() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let script = |name: &str| {
        let marker = home.path().join(format!("{name}.started"));
        let path = home.path().join(format!("{name}.sh"));
        // #10248: no write fd to the stub in this process.
        trusty_common::exec_stub::write_executable(
            &path,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .expect("write script");
        (path, marker)
    };
    let (wanted_cmd, wanted_marker) = script("wanted");
    let (other_cmd, other_marker) = script("other");
    let mut text = one_stdio_server("wanted", &wanted_cmd.display().to_string());
    text.push_str(&one_stdio_server("other", &other_cmd.display().to_string()));
    let global = global_file(home.path(), &text);

    let set = McpToolSet::load_at_only(
        &global,
        project.path(),
        &|name: &str| name == "wanted",
        None,
    )
    .await;

    assert!(wanted_marker.exists(), "the wanted server was started");
    assert!(
        !other_marker.exists(),
        "the unwanted server must never start"
    );
    let names: Vec<&str> = set
        .diagnostics()
        .statuses
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["wanted"], "only the wanted server is reported");
}

/// #12655: with a grace, a server still silent after it is reported unusable
/// with the grace in its reason, and the ready server's tool is kept. The
/// silent server's 10 s handshake bound is never waited out.
#[cfg(unix)]
#[tokio::test]
async fn a_server_silent_past_the_grace_is_reported_with_a_reason() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let ready = home.path().join("ready.sh");
    let silent = home.path().join("silent.sh");
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&ready, READY_SERVER).expect("write ready");
    trusty_common::exec_stub::write_executable(&silent, "#!/bin/sh\nexec sleep 3600\n")
        .expect("write silent");
    let mut text = one_stdio_server("ready", &ready.display().to_string());
    text.push_str(&one_stdio_server("silent", &silent.display().to_string()));
    let global = global_file(home.path(), &text);
    let grace = std::time::Duration::from_millis(200);

    let started = std::time::Instant::now();
    let set = McpToolSet::load_at_only(&global, project.path(), &|_: &str| true, Some(grace)).await;

    assert!(
        started.elapsed() < crate::mcp::spawn::HANDSHAKE_TIMEOUT / 2,
        "the silent server's handshake bound was waited out: {:?}",
        started.elapsed(),
    );
    assert_eq!(set.tool_names(), ["mcp__ready__echo"]);
    let statuses = &set.diagnostics().statuses;
    assert!(statuses[0].usable, "{:?}", statuses[0]);
    assert!(!statuses[1].usable);
    assert_eq!(
        statuses[1].detail.as_deref(),
        Some(crate::mcp::spawn::left_out_reason(grace).as_str()),
    );
}

/// A stdio server that answers `initialize` and lists one tool, `echo`.
#[cfg(unix)]
const READY_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fake","version":"0.1.0"}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"fake","inputSchema":{"type":"object","properties":{}}}]}}\n'
      ;;
  esac
done
"#;
