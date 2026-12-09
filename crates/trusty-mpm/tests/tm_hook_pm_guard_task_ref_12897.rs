//! #12897, end to end: GP-057 on the live PM `Agent` dispatch path.
//!
//! Why: the rule only matters if the built hook applies it after the dispatch
//! roster check, in the mode `[pm] task_ref_mode` names.
//! What: spawns `tm hook --pm-guard` with a scratch `$HOME` (disk threshold
//! 100%, repository content staged, an optional `config.toml`), a working
//! directory that is not a git checkout (so no worktree grant), and an
//! unreachable daemon. Warn mode (no key, and a malformed file, whose fault
//! the context names) allows a dispatch with no `Task:` line with exactly one
//! context object; a dotted-key `refuse` counts; refuse mode
//! denies it naming GP-057; a ledger task line passes in refuse mode; a
//! subagent's own dispatch is never read by this rule.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_task_ref_12897::`.

use crate::common;

use std::io::Write;
use std::process::Stdio;

use serde_json::{Value, json};
use trusty_mpm::core::guard_policy;

/// Run the guard on a PM `Agent` dispatch of `prompt`, with `config` (if any)
/// as the framework `config.toml`, and `env` set on the child.
fn dispatch(prompt: Value, config: Option<&str>, env: &[(&str, &str)]) -> String {
    let home = tempfile::tempdir().expect("home");
    let work = tempfile::tempdir().expect("work");
    common::write_disk_threshold(home.path(), 100);
    common::stage_repo_content(home.path());
    if let Some(config) = config {
        let root = trusty_mpm::core::config_base::framework_root_under(home.path());
        std::fs::create_dir_all(&root).expect("mkdir framework root");
        std::fs::write(root.join("config.toml"), config).expect("write config.toml");
    }
    let agents = work.path().join(".claude").join("agents");
    std::fs::create_dir_all(&agents).expect("mkdir agents");
    std::fs::write(
        agents.join("rust-engineer.md"),
        "---\nname: rust-engineer\nrole: engineer\n---\nbody\n",
    )
    .expect("rust-engineer");
    let payload = json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-12897",
        "cwd": work.path().display().to_string(),
        "tool_name": "Agent",
        "tool_input": { "subagent_type": "rust-engineer", "model": "opus", "prompt": prompt },
    })
    .to_string();
    let mut command = common::tm_command_in(home.path());
    command
        .args(["--url", "http://127.0.0.1:1", "hook", "--pm-guard"])
        .current_dir(work.path())
        .env_remove("CLAUDE_CODE_SUBAGENT_MODEL")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TRUSTY_MPM_SESSION_PROFILE")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn `tm hook --pm-guard`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "the guard exits 0: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

const REFUSE: &str = "[pm]\ntask_ref_mode = \"refuse\"\n";

/// Assert `stdout` is exactly one warn-mode context object.
fn assert_one_warning(stdout: &str) {
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "exactly one stdout object: {stdout:?}");
    let parsed: Value = serde_json::from_str(lines[0]).expect("one JSON object");
    let hso = &parsed["hookSpecificOutput"];
    assert!(hso.get("permissionDecision").is_none(), "{stdout}");
    let context = hso["additionalContext"]
        .as_str()
        .expect("additionalContext");
    assert!(context.contains("Task: <id>"), "{context}");
}

// #12897: warn is the default; the dispatch runs with one notice.
#[test]
fn warn_mode_allows_a_dispatch_with_no_task_line_with_one_notice() {
    assert_one_warning(&dispatch(json!("Fix it."), None, &[]));
}

// #12897: a config.toml the hook cannot use falls back to warn, never to
// refuse, and the context names the fault instead of claiming the file says
// "warn".
#[test]
fn a_malformed_config_names_the_fault_in_the_context() {
    for config in ["[pm\nnot toml", "[pm]\ntask_ref_mode = \"Refuse\"\n"] {
        let stdout = dispatch(json!("Fix it."), Some(config), &[]);
        assert_one_warning(&stdout);
        assert!(stdout.contains("could not be used"), "{config}: {stdout}");
        assert!(
            !stdout.contains("task_ref_mode is \\\"warn\\\""),
            "{config}: the mode was not read from the file: {stdout}"
        );
    }
}

// #12897: a dotted-key `refuse` is the same setting as the `[pm]` table form.
#[test]
fn a_dotted_key_refuse_denies() {
    let stdout = dispatch(
        json!("Fix it."),
        Some("pm.task_ref_mode = \"refuse\"\n"),
        &[],
    );
    assert!(stdout.contains("\"deny\""), "{stdout}");
}

// #12897: refuse mode denies, naming GP-057 and the `Task:` line.
#[test]
fn refuse_mode_denies_a_dispatch_with_no_task_line() {
    for prompt in [json!("Fix it."), json!(7), json!("Task: ti-G01\nFix it.")] {
        let stdout = dispatch(prompt.clone(), Some(REFUSE), &[]);
        assert!(stdout.contains("\"deny\""), "{prompt}: {stdout}");
        assert!(stdout.contains(&guard_policy::TASK_REF.tag()), "{stdout}");
        assert!(stdout.contains("Task: <id>"), "{stdout}");
    }
}

// #12897: a ledger task line passes refuse mode, with today's empty stdout.
#[test]
fn refuse_mode_allows_a_ledger_task_line_unchanged() {
    for prompt in ["Task: zz-T0x@0101\nFix it.", "Task: zz-T0x\nFix it."] {
        let stdout = dispatch(json!(prompt), Some(REFUSE), &[]);
        assert_eq!(stdout.trim(), "", "{prompt}: {stdout}");
    }
}

// #12897: a subagent's own dispatch is the fan-out rule's, not this one's.
#[test]
fn a_subagent_dispatch_is_not_read_by_the_rule() {
    let stdout = dispatch(
        json!("Fix it."),
        Some(REFUSE),
        &[("CLAUDE_MPM_SUB_AGENT", "1")],
    );
    assert!(
        !stdout.contains(&guard_policy::TASK_REF.tag()),
        "a subagent dispatch must not meet GP-057: {stdout}"
    );
}
