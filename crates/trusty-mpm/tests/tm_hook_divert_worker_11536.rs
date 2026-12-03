//! #11536: the divert worker's narrower hook variable through the real binary.
//!
//! Why: a divert worker used to carry `TRUSTY_MPM_DISABLE_HOOKS`, which turns
//! the #7684 project-rules carrier off with the rest of the hook. Its own
//! variable, `TRUSTY_MPM_DIVERT_WORKER`, lifts pm-guard enforcement and every
//! other tm hook the same way but keeps the carrier.
//! What: pipes payloads into `tm hook --pm-guard` and `tm hook` under
//! `TRUSTY_MPM_DIVERT_WORKER=1`, alone and beside the operator hatches. The
//! home stages no content, so an enforcing pm-guard refuses every dispatch
//! (#9011); a carrier with no permission decision proves enforcement is off.
//! Every child runs in its own process, so no test touches this process's
//! environment.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_divert_worker_11536`.

use crate::common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Nothing listens on port 1, so no audit POST reaches a daemon.
const UNREACHABLE_DAEMON: &str = "http://127.0.0.1:1";

/// The heading the carrier appends; kept literal so a renamed const fails here.
const HEADING: &str = "## Project rules (from CLAUDE.md)";

/// The rule text the project's `CLAUDE.md` carries.
const RULE: &str = "run cargo test -p x --no-fail-fast";

/// The divert worker's variable, kept literal so a renamed const fails here.
const DIVERT_WORKER: &str = "TRUSTY_MPM_DIVERT_WORKER";

/// The env vars a test strips before setting its own.
const SCRUB: &[&str] = &[
    "TRUSTY_MPM_DISABLE_HOOKS",
    "TRUSTY_MPM_PM_UNRESTRICTED",
    DIVERT_WORKER,
    "CLAUDE_MPM_SUB_AGENT",
    "TRUSTY_MPM_PM_DENY_BY_DEFAULT",
    "TRUSTY_MPM_SESSION_PROFILE",
];

/// A project directory, with the one-rule `CLAUDE.md` when `rules` is true.
fn project(rules: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("project dir");
    if rules {
        std::fs::write(dir.path().join("CLAUDE.md"), RULE).expect("write CLAUDE.md");
    }
    dir
}

/// A home with an empty `~/.trusty-mpm/config.toml` and no content staged.
fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("home dir");
    let root = dir.path().join(".trusty-mpm");
    std::fs::create_dir_all(&root).expect("mkdir .trusty-mpm");
    std::fs::write(root.join("config.toml"), "").expect("write config");
    dir
}

/// An `Agent` dispatch payload rooted at `cwd`.
fn dispatch(cwd: &Path) -> String {
    serde_json::json!({
        "session_id": "s-11536",
        "hook_event_name": "PreToolUse",
        "cwd": cwd,
        "tool_name": "Agent",
        "tool_input": {"subagent_type": "research", "prompt": "look"},
    })
    .to_string()
}

/// Run `tm hook <args>` in `cwd` over `stdin` and return its stdout.
fn run(args: &[&str], home: &Path, cwd: &Path, stdin: &str, env: &[(&str, &str)]) -> String {
    let mut command: Command = common::tm_command_in(home);
    command
        .args(["--url", UNREACHABLE_DAEMON, "hook"])
        .args(args)
        .env("TRUSTY_DATA_DIR_OVERRIDE", cwd)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in SCRUB {
        command.env_remove(key);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn tm hook");
    let mut pipe = child.stdin.take().expect("child stdin");
    let _ = pipe.write_all(stdin.as_bytes());
    drop(pipe);
    let output = child.wait_with_output().expect("wait for tm hook");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("utf-8 stdout")
}

/// A divert worker's dispatch is not refused and carries the project rules.
/// Fails before the fix: the variable is unknown, so the enforcing pm-guard
/// refuses the dispatch (no content staged) and prints a deny object.
#[test]
fn a_divert_worker_dispatch_carries_the_rules_11536() {
    let project = project(true);
    let home = home();
    let data = tempfile::tempdir().expect("data dir");
    let out = run(
        &["--pm-guard"],
        home.path(),
        data.path(),
        &dispatch(project.path()),
        &[(DIVERT_WORKER, "1")],
    );
    let v: serde_json::Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("no carrier object ({e}): {out:?}"));
    let hso = &v["hookSpecificOutput"];
    assert!(hso.get("permissionDecision").is_none(), "{out}");
    let prompt = hso["updatedInput"]["prompt"]
        .as_str()
        .unwrap_or_else(|| panic!("no rewritten prompt: {out}"));
    assert!(prompt.starts_with("look"), "{prompt}");
    assert!(prompt.contains(HEADING), "{prompt}");
    assert!(prompt.ends_with(RULE), "{prompt}");
}

/// Error arm: with no `CLAUDE.md` the carrier has nothing to add, and the
/// worker's dispatch is still allowed silently, never refused.
/// Fails before the fix: the enforcing pm-guard prints a deny object.
#[test]
fn a_divert_worker_dispatch_without_rules_is_allowed_silently_11536() {
    let project = project(false);
    let home = home();
    let data = tempfile::tempdir().expect("data dir");
    let out = run(
        &["--pm-guard"],
        home.path(),
        data.path(),
        &dispatch(project.path()),
        &[(DIVERT_WORKER, "1")],
    );
    assert_eq!(out.trim(), "", "no rules and no enforcement: print nothing");
}

/// Criterion 2: either operator hatch still means hooks off, and wins over the
/// divert worker's variable when both are set — no carrier, no output.
#[test]
fn an_operator_hatch_beside_the_divert_worker_prints_nothing_11536() {
    let project = project(true);
    let home = home();
    for var in ["TRUSTY_MPM_DISABLE_HOOKS", "TRUSTY_MPM_PM_UNRESTRICTED"] {
        let data = tempfile::tempdir().expect("data dir");
        let out = run(
            &["--pm-guard"],
            home.path(),
            data.path(),
            &dispatch(project.path()),
            &[(var, "1"), (DIVERT_WORKER, "1")],
        );
        assert_eq!(out.trim(), "", "{var}: the operator hatch prints nothing");
    }
}

/// The observability hook stays off inside a divert worker, as it was under
/// `TRUSTY_MPM_DISABLE_HOOKS`: no `cargo test` rewrite is printed.
/// Fails before the fix: the variable is unknown and the hook prints the
/// compression rewrite.
#[test]
fn a_divert_worker_observability_hook_stays_silent_11536() {
    let home = home();
    let data = tempfile::tempdir().expect("data dir");
    let payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-11536",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"},
    })
    .to_string();
    let out = run(
        &[],
        home.path(),
        data.path(),
        &payload,
        &[(DIVERT_WORKER, "1")],
    );
    assert_eq!(out.trim(), "", "a divert worker's hook prints nothing");
}
