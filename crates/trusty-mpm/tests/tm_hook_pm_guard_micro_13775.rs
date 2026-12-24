//! End-to-end proof that `tm hook --pm-guard` judges a Trusty Code micro-mode
//! command as a delegated writer's (#13775).
//!
//! Why: trusty-code cannot depend on this crate, so its own tests run a fake
//! `tm`. They pin what they send to one fixture file; this module feeds the
//! same file to the real guard.
//! What: fills in `crates/trusty-code/tests/fixtures/micro_pm_guard_payload.json`
//! for a main checkout, spawns the built `tm` against an unreachable daemon URL,
//! and asserts DENY (one JSON line) or ALLOW (empty stdout).
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_micro_13775::`.

use crate::common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;

/// Nothing listens on port 1, so a deny's best-effort audit POST fails fast.
const UNREACHABLE_DAEMON: &str = "http://127.0.0.1:1";
const SESSION: &str = "7c1f1c1e-2f0b-4f57-9a53-0d7b1a5f6b11";

/// A main checkout and a scratch `$HOME`.
struct Fixture {
    _dir: tempfile::TempDir,
    main: PathBuf,
    home: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical tempdir");
    let main = root.join("repo");
    std::fs::create_dir_all(main.join("src")).expect("mkdir src");
    std::fs::write(main.join("src/lib.rs"), "// original\n").expect("write lib.rs");
    let status = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main", "."])
        .current_dir(&main)
        .status()
        .expect("git init");
    assert!(status.success(), "git init");
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    common::write_disk_threshold(&home, 100);
    Fixture {
        _dir: dir,
        main,
        home,
    }
}

/// The payload trusty-code sends for `command`, from its own test fixture.
fn micro_payload(project: &Path, command: &str) -> Value {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../trusty-code/tests/fixtures/micro_pm_guard_payload.json");
    let text =
        std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
    let mut payload: Value = serde_json::from_str(&text).expect("JSON fixture");
    payload["agent_id"] = format!("micro-{SESSION}").into();
    payload["cwd"] = project.display().to_string().into();
    payload["session_id"] = SESSION.into();
    payload["tool_input"]["command"] = command.into();
    payload
}

/// Runs the real guard over `payload` as trusty-code does; returns stdout.
fn guard(fx: &Fixture, payload: &Value) -> String {
    let mut child = common::tm_command_in(&fx.home)
        .args(["--url", UNREACHABLE_DAEMON, "hook", "--pm-guard"])
        .current_dir(&fx.main)
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .env("TM_MANAGED_SESSION_ID", SESSION)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --pm-guard`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait");
    assert!(
        output.status.success(),
        "tm hook --pm-guard must exit 0: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    common::assert_pm_guard_refusals_prefixed(&stdout);
    stdout
}

/// Asserts `stdout` is one deny line; returns its reason.
fn denied(stdout: &str, command: &str) -> String {
    assert_eq!(stdout.lines().count(), 1, "`{command}`: {stdout:?}");
    let parsed: Value = serde_json::from_str(stdout.trim()).expect("deny is JSON");
    let output = &parsed["hookSpecificOutput"];
    assert_eq!(
        output["permissionDecision"], "deny",
        "`{command}`: {stdout}"
    );
    output["permissionDecisionReason"]
        .as_str()
        .expect("a reason")
        .to_owned()
}

#[test]
fn pm_guard_refuses_a_micro_agents_destructive_and_main_checkout_commands() {
    let fx = fixture();
    let absolute = format!("echo changed > {}/src/lib.rs", fx.main.display());
    for (command, marker) in [
        ("rm -rf .git", "4031"),
        ("echo changed > src/lib.rs", "ADR-0044"),
        (absolute.as_str(), "ADR-0044"),
    ] {
        let stdout = guard(&fx, &micro_payload(&fx.main, command));
        let reason = denied(&stdout, command);
        assert!(reason.contains(marker), "`{command}`: {reason}");
    }
}

/// The payload's agent identity decides: the guard refuses a build to a
/// session's own shell and allows it to a delegated agent.
#[test]
fn pm_guard_judges_a_micro_command_as_a_delegated_agents() {
    let fx = fixture();
    let command = "make build";
    let mut payload = micro_payload(&fx.main, command);

    assert_eq!(guard(&fx, &payload), "", "a delegated agent may run it");

    let fields = payload.as_object_mut().expect("an object");
    for field in ["agent_id", "agent_type"] {
        assert!(fields.remove(field).is_some(), "no {field}");
    }
    denied(&guard(&fx, &payload), command);
}
