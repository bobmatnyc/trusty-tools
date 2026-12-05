//! End-to-end proof of the stale-MCP-server notice (#12715).
//!
//! Why: only the built binary proves the prompt hook records the launch
//! version, re-probes the installed binary on the next prompt, and tells the
//! session when the binary was replaced under its running server.
//! What: a scratch `$HOME`, a `CLAUDE_CONFIG_DIR` whose `.claude.json` names a
//! `trusty-browser` stdio server, and a fake `trusty-fake-mcp` on `PATH` whose
//! `--version` the test replaces between two `tm hook --turn-task` prompts.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_mcp_drift_12715::`.

use crate::common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Install (by rename) a `trusty-fake-mcp` whose `--version` prints `version`.
fn install(bin: &Path, version: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = bin.join(".new");
    std::fs::write(
        &tmp,
        format!("#!/bin/sh\necho 'trusty-browser-mcp {version}'\n"),
    )
    .expect("write fake server");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::rename(&tmp, bin.join("trusty-fake-mcp")).expect("rename");
}

/// The scratch layout: home, bin dir, config dir with the server, project.
struct Fixture {
    home: tempfile::TempDir,
    bin: PathBuf,
    config: PathBuf,
    project: PathBuf,
}

fn fixture() -> Fixture {
    let home = tempfile::tempdir().expect("home");
    let bin = home.path().join("bin");
    let config = home.path().join("claude-config");
    let project = home.path().join("project");
    for d in [&bin, &config, &project] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    let user = serde_json::json!({"mcpServers": {
        "trusty-browser": {"type": "stdio", "command": "trusty-fake-mcp", "args": []}
    }});
    std::fs::write(config.join(".claude.json"), user.to_string()).expect("write config");
    Fixture {
        home,
        bin,
        config,
        project,
    }
}

/// One prompt through `tm hook --turn-task`; returns stdout. Asserts exit 0.
fn prompt(f: &Fixture) -> String {
    let path = format!(
        "{}:{}",
        f.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = common::tm_command_in(f.home.path());
    cmd.args(["hook", "--turn-task"])
        .current_dir(&f.project)
        .env("PATH", path)
        .env("CLAUDE_CONFIG_DIR", &f.config)
        .env("CLAUDE_PROJECT_DIR", &f.project)
        .env_remove("TRUSTY_MPM_CONFIG_DIR")
        .env_remove("TMUX_PANE")
        .env_remove("DATG_SESSION")
        .env_remove("DBATG_SESSION")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT");
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --turn-task`");
    let payload = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "s-12715",
        "cwd": f.project,
        "prompt": "open a tab",
    });
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "the hook exits 0: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

#[test]
fn a_server_older_than_the_installed_binary_gets_a_notice_at_the_next_prompt() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    assert_eq!(prompt(&f).trim(), "", "the launch prompt only records");
    let record = f
        .home
        .path()
        .join(".trusty-tools/trusty-mpm/mcp-launch-versions/s-12715.json");
    assert!(record.is_file(), "launch record at {}", record.display());
    install(&f.bin, "0.11.0");
    let stdout = prompt(&f);
    let out: serde_json::Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout:?}"));
    let text = out["systemMessage"].as_str().expect("systemMessage");
    for needle in [
        "trusty-browser",
        "running 0.7.0",
        "0.11.0 is installed",
        "`/mcp`",
    ] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
    assert_eq!(out["hookSpecificOutput"]["additionalContext"], text);
}

#[test]
fn equal_versions_get_no_notice() {
    let f = fixture();
    install(&f.bin, "0.11.0");
    assert_eq!(prompt(&f).trim(), "");
    install(&f.bin, "0.11.0");
    assert_eq!(prompt(&f).trim(), "", "same version, no notice");
}
