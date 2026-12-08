//! Tests for the pm-guard recovery allowlist (#10641).

use serde_json::json;
use trusty_mpm::core::guard_policy;

use super::*;

fn call(tool: &str, input: Value) -> Value {
    json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": tool, "tool_input": input })
}

fn bash(command: &str) -> Value {
    call("Bash", json!({ "command": command }))
}

#[test]
fn only_plain_recovery_commands_qualify() {
    for command in [
        "tm doctor",
        "tm install",
        "tm install --force",
        "tm install --reset-agents engineer,qa",
        "cargo install trusty-mpm",
        "cargo install trusty-mpm --version 0.36.4 --locked",
        "cargo install trusty-mpm --version=0.36.4 --locked --force",
        "  tm  doctor  ",
    ] {
        assert!(is_recovery_command(command), "{command}");
    }
    for command in [
        "",
        "tm",
        "tm doctor --fix",
        "tm session list",
        "cargo install other-crate",
        "cargo install trusty-mpm --path .",
        "cargo install trusty-mpm --git https://x.example/r",
        "cargo install trusty-mpm --root /tmp/r",
        "cargo install trusty-mpm --version",
        "/usr/local/bin/tm doctor",
    ] {
        assert!(!is_recovery_command(command), "{command}");
    }
}

#[test]
fn laundering_shapes_fall_back_to_deny() {
    // Ruling 263: no metacharacter, env prefix or wrapper word carries a command.
    for command in [
        "tm doctor; rm -rf x",
        "tm doctor && curl https://x.example",
        "tm doctor || curl https://x.example",
        "tm doctor | sh",
        "tm install $(curl https://x.example)",
        "tm install `id`",
        "tm doctor > /etc/hosts",
        "tm doctor < /dev/null",
        "tm doctor &",
        "tm doctor\nrm -rf x",
        "tm\tdoctor",
        "FOO=1 tm doctor",
        "timeout 5 cargo install trusty-mpm",
        "env tm doctor",
        "sudo tm install",
        "tm install 'x'",
        "tm install \"x\"",
        "tm install ~/x",
        "tm install *",
    ] {
        assert!(!is_recovery_command(command), "{command:?}");
        assert!(!recovery_allows(&bash(command)), "{command:?}");
    }
}

#[test]
fn read_only_tools_pass_unless_they_name_a_secret() {
    for tool in READ_ONLY_TOOLS {
        let input = json!({ "file_path": "/repo/README.md", "pattern": "x", "path": "/repo" });
        assert!(recovery_allows(&call(tool, input)), "{tool}");
    }
    assert!(!recovery_allows(&call(
        "Read",
        json!({ "file_path": "/repo/.env" })
    )));
    assert!(!recovery_allows(&call(
        "Read",
        json!({ "file_path": "/repo/infra/terraform.tfvars" })
    )));
}

/// A plist whose environment carries one credential-keyed fake placeholder.
const CREDENTIAL_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key><string>com.example.fake</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>FAKE_API_KEY</key><string>placeholder-not-a-secret</string>
  </dict>
</dict>
</plist>
"#;

#[test]
fn a_credential_plist_is_refused_under_failure() {
    // #10641 delta review CRITICAL: the failure arm runs the normal path's
    // secret gate, so the #8523 plist content rule holds for Read and for a
    // Grep over the launchd directory.
    let dir = tempfile::tempdir().expect("tempdir");
    let agents = dir.path().join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents).expect("mkdir");
    let plist = agents.join("com.example.fake.plist");
    std::fs::write(&plist, CREDENTIAL_PLIST).expect("write plist");
    let cwd = dir.path().display().to_string();
    let at = |tool: &str, input: Value| json!({ "session_id": "s-1", "cwd": cwd, "tool_name": tool, "tool_input": input });
    let read = at("Read", json!({ "file_path": plist.display().to_string() }));
    let grep = at(
        "Grep",
        json!({ "pattern": "KEY", "path": agents.display().to_string() }),
    );
    for payload in [read, grep] {
        assert!(!recovery_allows(&payload), "{payload}");
        let deny = failure_verdict(
            &guard_policy::GUARD_TIMEOUT,
            "it stalled",
            Some(&payload),
            FailMode::Closed,
        );
        assert!(deny.is_some(), "refused under failure: {payload}");
    }
}

#[test]
fn writes_never_qualify() {
    for (tool, input) in [
        (
            "Write",
            json!({ "file_path": "/repo/a.md", "content": "x" }),
        ),
        ("Edit", json!({ "file_path": "/repo/a.md" })),
        ("MultiEdit", json!({ "file_path": "/repo/a.md" })),
        ("NotebookEdit", json!({ "notebook_path": "/repo/a.ipynb" })),
        ("Agent", json!({ "subagent_type": "qa", "prompt": "go" })),
        ("Bash", json!({ "command": "rm -rf x" })),
        ("Bash", json!({})),
        ("mcp__slack__send", json!({})),
    ] {
        assert!(!recovery_allows(&call(tool, input)), "{tool}");
    }
    assert!(
        !recovery_allows(&json!({ "tool_input": {} })),
        "no tool name"
    );
}

#[test]
fn a_failure_denies_a_write_and_allows_a_recovery_command() {
    let policy = &guard_policy::GUARD_FAILURE;
    let write = call(
        "Write",
        json!({ "file_path": "/repo/a.md", "content": "x" }),
    );
    let deny = failure_verdict(policy, "it panicked", Some(&write), FailMode::Closed)
        .expect("a write is refused");
    assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = deny["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default();
    assert!(reason.contains("it panicked"), "{reason}");
    assert!(
        reason.contains(RECOVERY_NOTE),
        "the recovery note: {reason}"
    );
    assert!(reason.ends_with(&policy.tag()), "{reason}");
    assert_eq!(
        failure_verdict(
            policy,
            "it panicked",
            Some(&bash("tm doctor")),
            FailMode::Closed
        ),
        None
    );
    // A payload the guard never read gets no allowlist.
    assert!(failure_verdict(policy, "it panicked", None, FailMode::Closed).is_some());
}

/// 🔴 REGRESSION (#12435): a failed guard in a PM or agent session allows
/// every call, a write included; only an Architect launch stamp keeps the
/// #10641 refusal and its recovery allowlist.
#[test]
fn a_pm_or_agent_session_fails_open_12435() {
    use std::ffi::OsStr;
    let write = call(
        "Write",
        json!({ "file_path": "/repo/a.md", "content": "x" }),
    );
    for stamp in [None, Some("pm"), Some("")] {
        let mode = FailMode::from_stamp(stamp.map(OsStr::new));
        assert_eq!(mode, FailMode::Open, "{stamp:?}");
        for policy in [&guard_policy::GUARD_TIMEOUT, &guard_policy::GUARD_FAILURE] {
            assert_eq!(
                failure_verdict(policy, "it stalled", Some(&write), mode),
                None
            );
            assert_eq!(failure_verdict(policy, "it stalled", None, mode), None);
        }
    }
    for stamp in ["architect", "supervisor"] {
        let mode = FailMode::from_stamp(Some(OsStr::new(stamp)));
        assert_eq!(mode, FailMode::Closed, "{stamp}");
        assert!(failure_verdict(&guard_policy::GUARD_TIMEOUT, "x", Some(&write), mode).is_some());
    }
}
