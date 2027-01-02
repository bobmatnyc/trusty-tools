//! #12897 AC3, end to end: the task-id warning with `[pm_guard] enabled = false`.
//!
//! Why: with pm-guard off the launch writer registers no `tm hook --pm-guard`
//! entry, so a PM dispatch with no `Task: <id>` line went unwarned. The
//! always-installed `tm hook --egress-guard` carries the warning instead,
//! warn only, and stays silent while pm-guard is on, which warns itself.
//! What: pipes a PM `Agent`/`Task` dispatch into `tm hook --egress-guard` with
//! a scratch `$HOME` whose `config.toml` sets the pm-guard switch, a working
//! directory with no `CLAUDE.md` (no rules carrier) unless a case writes one,
//! and an unreachable daemon. Each child runs in its own process.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_egress_task_ref_12897::`.

use crate::common;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};

/// Nothing listens on port 1, so the warning's audit POST reaches no daemon.
const UNREACHABLE_DAEMON: &str = "http://127.0.0.1:1";

/// The framework config that turns pm-guard off (owner ruling 307, #9024).
const OFF: &str = "[pm_guard]\nenabled = false\n";

/// The opening of `DISPATCH_WARNING`; kept literal so a reworded notice fails here.
const WARNING: &str = "Task-id warning (#12897)";

/// The pm-guard-off path's own sentence (ruling B); literal, as [`WARNING`].
const GUARD_OFF: &str = "The guard hook is off ([pm_guard] enabled = false), so this path only warns; it never refuses.";

/// The env vars stripped so the child is a PM main thread, unbypassed.
const SCRUB: &[&str] = &[
    "TRUSTY_MPM_DISABLE_HOOKS",
    "TRUSTY_MPM_PM_UNRESTRICTED",
    "CLAUDE_MPM_SUB_AGENT",
    "TRUSTY_MPM_PM_DENY_BY_DEFAULT",
    "TRUSTY_MPM_SESSION_PROFILE",
    "CLAUDE_PROJECT_DIR",
    "CLAUDE_CONFIG_DIR",
    "TRUSTY_NO_BUG_CAPTURE",
];

/// A scratch home whose framework `config.toml` is `config`.
fn home(config: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("home dir");
    let root = trusty_mpm::core::config_base::framework_root_under(dir.path());
    std::fs::create_dir_all(&root).expect("mkdir framework root");
    std::fs::write(root.join("config.toml"), config).expect("write config.toml");
    dir
}

/// Run `tm hook --egress-guard` on a `tool` dispatch of `prompt` rooted at
/// `work`, with `env` set on the child; returns its stdout.
fn dispatch(home: &Path, work: &Path, tool: &str, prompt: &str, env: &[(&str, &str)]) -> String {
    let data = tempfile::tempdir().expect("data dir");
    let payload = json!({
        "session_id": "s-12897-egress",
        "hook_event_name": "PreToolUse",
        "cwd": work.display().to_string(),
        "tool_name": tool,
        "tool_input": { "subagent_type": "research", "prompt": prompt },
    })
    .to_string();
    let mut command = common::tm_command_in(home);
    command
        .args(["--url", UNREACHABLE_DAEMON, "hook", "--egress-guard"])
        .env("TRUSTY_DATA_DIR_OVERRIDE", data.path())
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in SCRUB {
        command.env_remove(key);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn `tm hook --egress-guard`");
    let mut pipe = child.stdin.take().expect("child stdin");
    let _ = pipe.write_all(payload.as_bytes());
    drop(pipe);
    let out = child.wait_with_output().expect("wait for the guard");
    assert!(out.status.success(), "the guard exits 0: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

/// The one stdout object's `hookSpecificOutput`, with no permission decision.
fn one_allow_object(stdout: &str) -> Value {
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "exactly one stdout object: {stdout:?}");
    let parsed: Value = serde_json::from_str(lines[0]).expect("one JSON object");
    let hso = parsed["hookSpecificOutput"].clone();
    assert!(
        hso.get("permissionDecision").is_none(),
        "warn only: {stdout}"
    );
    hso
}

/// Fails against 193ce0f2ab: with pm-guard off the egress guard printed
/// nothing for a dispatch with no rules to carry, so no warning reached the PM.
#[test]
fn pm_guard_off_warns_a_pm_dispatch_with_no_task_line() {
    let home = home(OFF);
    let work = tempfile::tempdir().expect("work dir");
    for tool in ["Agent", "Task"] {
        let stdout = dispatch(home.path(), work.path(), tool, "Fix it.", &[]);
        let hso = one_allow_object(&stdout);
        let context = hso["additionalContext"].as_str().unwrap_or_default();
        assert!(context.starts_with(WARNING), "{tool}: {stdout}");
        assert!(context.contains("Task: <id>"), "{tool}: {stdout}");
        assert!(context.contains(GUARD_OFF), "{tool}: {stdout}");
        // #13308: no `[pm] task_ref_mode` key means refuse is in force, so the
        // notice must not claim a "warn" mode; it carries the goal-id note.
        assert!(!context.contains("in force is"), "{tool}: {stdout}");
        assert!(
            context.contains("is not accepted as a task id"),
            "{tool}: {stdout}"
        );
    }
}

/// A dispatch naming its ledger task is not warned: today's empty stdout.
#[test]
fn pm_guard_off_is_silent_for_a_dispatch_with_a_task_line() {
    let home = home(OFF);
    let work = tempfile::tempdir().expect("work dir");
    for prompt in ["Task: zz-T0x@0101\nFix it.", "Task: zz-T0x\nFix it."] {
        let stdout = dispatch(home.path(), work.path(), "Agent", prompt, &[]);
        assert_eq!(stdout.trim(), "", "{prompt}: {stdout}");
    }
}

/// The #7684 rules carrier's `updatedInput` survives beside the warning.
#[test]
fn pm_guard_off_keeps_the_rules_carrier_beside_the_warning() {
    let home = home(OFF);
    let work = tempfile::tempdir().expect("work dir");
    std::fs::write(work.path().join("CLAUDE.md"), "run the tests").expect("write CLAUDE.md");
    let stdout = dispatch(home.path(), work.path(), "Agent", "Fix it.", &[]);
    let hso = one_allow_object(&stdout);
    let prompt = hso["updatedInput"]["prompt"].as_str().unwrap_or_default();
    assert!(prompt.starts_with("Fix it."), "{stdout}");
    assert!(prompt.ends_with("run the tests"), "{stdout}");
    let context = hso["additionalContext"].as_str().unwrap_or_default();
    assert!(context.starts_with(WARNING), "{stdout}");
}

/// With pm-guard on, that hook warns, so the egress guard adds nothing:
/// one warning per dispatch.
#[test]
fn pm_guard_on_leaves_the_warning_to_pm_guard() {
    let home = home("");
    let work = tempfile::tempdir().expect("work dir");
    let stdout = dispatch(home.path(), work.path(), "Agent", "Fix it.", &[]);
    assert_eq!(stdout.trim(), "", "{stdout}");
}

/// Only the PM is warned; a subagent's own dispatch is not.
#[test]
fn pm_guard_off_never_warns_a_subagent_dispatch() {
    let home = home(OFF);
    let work = tempfile::tempdir().expect("work dir");
    let stdout = dispatch(
        home.path(),
        work.path(),
        "Agent",
        "Fix it.",
        &[("CLAUDE_MPM_SUB_AGENT", "1")],
    );
    assert!(!stdout.contains(WARNING), "{stdout}");
}
