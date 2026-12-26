//! End-to-end proof that `tm hook --pm-guard` and `tm hook --pm-guard-shadow`
//! refuse a wildcard delete under a shared temp root (#13814).
//!
//! Why: on 12-14 three agents in three sessions cleaned up with `rm` and a
//! wildcard under `/tmp` or `/var/folders/*/*/T/`, and another session lost its
//! helper files twice. Only the built binary proves the refusal reaches the
//! caller.
//! What: the guard runs as the PM under a scratch `$HOME`, against an
//! unreachable daemon URL; each command is judged, never run. The two observed
//! forms must deny and name the `mktemp -d` form; a concrete temp path and a
//! wildcard outside the shared temp roots must stay allowed. The shadow runs use
//! a home whose config switches the full guard off, and check the log line.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_shared_temp_13814::`.

use crate::common;
use trusty_common::install_paths::MPM_DIR_NAME;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

/// The full guard's stdout for a PM Bash `command` run from `repo`.
fn guard(home: &Path, repo: &Path, command: &str) -> String {
    hook("--pm-guard", home, repo, command, None, &[])
}

/// The stdout of `tm hook <mode>` for a Bash `command` run from `repo`;
/// `agent_id` makes the caller a subagent, `env` is set last.
fn hook(
    mode: &str,
    home: &Path,
    repo: &Path,
    command: &str,
    agent_id: Option<&str>,
    env: &[(&str, &str)],
) -> String {
    let mut cmd = common::tm_command_in(home);
    cmd.args(["--url", "http://127.0.0.1:1", "hook", mode])
        .current_dir(repo)
        .env("CLAUDE_PROJECT_DIR", repo)
        .env("TRUSTY_MPM_SESSION_PROFILE", "pm")
        .env_remove("TRUSTY_MPM_ALLOW_HOST_STATE")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("TRUSTY_MPM_DIVERT_WORKER")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .env_remove("TMUX")
        .env_remove("TMUX_TMPDIR")
        .env_remove("TMUX_PANE")
        .envs(env.iter().copied());
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the guard hook");
    let mut payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-13814",
        "cwd": repo.display().to_string(),
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
    if let Some(id) = agent_id {
        payload["agent_id"] = serde_json::json!(id);
    }
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "the guard exits 0: {out:?}");
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    common::assert_pm_guard_refusals_prefixed(&stdout);
    stdout
}

/// A scratch `$HOME` and a git repository to run the guard from.
///
/// The fixture sits under the cargo target dir, not the system temp dir: on
/// macOS that is `/var/folders/<x>/<y>/T/`, so a `$HOME` there makes
/// `/var/folders/*/*/T/tmp.*` reach the trust-anchor rule first.
fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let home = root.join("home");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("mkdir repo");
    common::write_disk_threshold(&home, 100);
    (dir, home, repo)
}

/// 🔴 REGRESSION (#13814): both observed wildcard deletes deny, and the
/// refusal names the `mktemp -d` form.
#[test]
fn pm_guard_refuses_a_wildcard_delete_under_a_shared_temp_root_13814() {
    let (_dir, home, repo) = fixture();
    let mut failures = Vec::new();
    for command in [
        "rm -f /tmp/abc-*",
        "rm -rf /var/folders/*/*/T/tmp.*",
        "rm -fr /tmp/abc-*",
        "rm -rf /var/folders/xy/abc123/T/tmp.*",
    ] {
        let stdout = guard(&home, &repo, command);
        let reason = serde_json::from_str::<serde_json::Value>(stdout.trim())
            .ok()
            .filter(|v| v["hookSpecificOutput"]["permissionDecision"] == "deny")
            .and_then(|v| {
                v["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .map(str::to_owned)
            });
        match reason {
            Some(r) if r.contains("mktemp -d") && r.contains("#13814") => {}
            other => failures.push(format!("`{command}`: {other:?} (stdout {stdout:?})")),
        }
    }
    assert!(
        failures.is_empty(),
        "must deny naming `mktemp -d`:\n{}",
        failures.join("\n")
    );
}

/// #13814: a concrete temp path, a fresh `mktemp -d` directory and a
/// wildcard outside the shared temp roots stay allowed.
#[test]
fn pm_guard_allows_concrete_temp_deletes_13814() {
    let (_dir, home, repo) = fixture();
    for command in [
        "rm -rf /tmp/tmp.AbC123",
        "rm -f /tmp/known-file",
        "d=$(mktemp -d) && rm -rf \"$d\"",
        "rm -f build/*.o",
    ] {
        let stdout = guard(&home, &repo, command);
        assert_eq!(stdout, "", "`{command}` must be allowed: {stdout}");
    }
}

/// The deny reason in a hook's stdout, or `None` when it allowed.
fn deny_reason(stdout: &str) -> Option<String> {
    let deny: serde_json::Value = serde_json::from_str(stdout.trim()).ok()?;
    let body = &deny["hookSpecificOutput"];
    assert_eq!(body["permissionDecision"], "deny", "{stdout}");
    body["permissionDecisionReason"].as_str().map(str::to_owned)
}

/// [`fixture`] with the full guard switched off in the user config.
fn guard_off_fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let (dir, home, repo) = fixture();
    let dir_path = home.join(MPM_DIR_NAME);
    std::fs::create_dir_all(&dir_path).expect("mkdir config dir");
    let off = "[pm_guard]\nenabled = false\n";
    std::fs::write(dir_path.join("config.toml"), off).expect("write config");
    (dir, home, repo)
}

/// The lines the always-on guard logged under `home`.
fn shadow_log(home: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(home.join(MPM_DIR_NAME).join("guard/shadow.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("log line is JSON"))
        .collect()
}

/// 🔴 REGRESSION (#13814, owner ruling Dqu): with the full guard off, the
/// always-on guard refuses the wildcard deletes for the PM, the Architect and
/// a subagent, with the full guard's own reason, and logs no command text.
#[test]
fn shadow_refuses_a_wildcard_delete_with_the_full_guard_off_13814() {
    let (_dir, home, repo) = guard_off_fixture();
    let mut logged = 0;
    for command in [
        "rm -f /tmp/abc-*",
        "rm -rf /var/folders/*/*/T/tmp.*",
        "cd /tmp && rm -f abc-*",
        // Only the plain spelling names `rm`; the full guard reads it too.
        "if true; then rm -f /tmp/abc-*; fi",
    ] {
        let full = deny_reason(&guard(&home, &repo, command))
            .unwrap_or_else(|| panic!("--pm-guard must refuse `{command}`"));
        for (agent, profile) in [
            (None, "pm"),
            (None, "architect"),
            (Some("agent-13814"), "pm"),
        ] {
            let env = [("TRUSTY_MPM_SESSION_PROFILE", profile)];
            let stdout = hook("--pm-guard-shadow", &home, &repo, command, agent, &env);
            let reason = deny_reason(&stdout).unwrap_or_else(|| {
                panic!("`{command}` as {profile}/{agent:?} must be refused: {stdout:?}")
            });
            assert_eq!(reason, full, "one reason and policy label");
            assert!(reason.contains("d=$(mktemp -d)"), "{reason}");
            assert!(
                reason.contains("[policy GP-005 destructive-delete;"),
                "{reason}"
            );
            logged += 1;
            let log = shadow_log(&home);
            assert_eq!(log.len(), logged, "each refusal is recorded once");
            let line = &log[logged - 1];
            assert_eq!(line["rule"], "destructive-delete");
            assert_eq!(line["fact"]["policy"], "GP-005");
            assert_eq!(line["enforced"], true);
            let text = line.to_string();
            assert!(!text.contains("rm -") && !text.contains("abc-"), "{text}");
        }
    }
}

/// #13814: concrete temp paths, a mktemp directory, a glob inside one's own
/// temp directory, a wildcard elsewhere and the `/private/tmp` residual pass.
#[test]
fn shadow_allows_concrete_temp_deletes_13814() {
    let (_dir, home, repo) = guard_off_fixture();
    for command in [
        "rm -rf /tmp/tmp.AbC123",
        "rm -f /tmp/known-file",
        "d=$(mktemp -d) && rm -rf \"$d\"",
        "rm -rf /tmp/tmp.AbC123/*",
        "rm -f build/*.o",
        "rm -f /private/tmp/abc-*",
    ] {
        let stdout = hook("--pm-guard-shadow", &home, &repo, command, None, &[]);
        assert_eq!(stdout, "", "`{command}` must be allowed: {stdout}");
    }
}

/// #13814: only this rule moved. A delete another GP-005 rule refuses in the
/// full guard still passes the always-on guard, and rule 2 only logs it.
#[test]
fn shadow_enforces_no_other_delete_rule_13814() {
    let (_dir, home, repo) = guard_off_fixture();
    for command in ["rm -rf ~", "rm -rf .git"] {
        let full = deny_reason(&guard(&home, &repo, command))
            .unwrap_or_else(|| panic!("--pm-guard must refuse `{command}`"));
        assert!(
            full.contains("[policy GP-005 destructive-delete;"),
            "{full}"
        );
        let stdout = hook("--pm-guard-shadow", &home, &repo, command, None, &[]);
        assert_eq!(stdout, "", "`{command}` must pass here: {stdout}");
    }
    for line in shadow_log(&home) {
        assert_eq!(line["enforced"], false, "{line}");
    }
}

/// #13814: the callers the full guard exempts from this rule, a session with
/// an operator opt-out and a divert worker, are exempt in both guards.
#[test]
fn both_guards_exempt_the_same_callers_13814() {
    let (_dir, home, repo) = guard_off_fixture();
    for env in [
        ("TRUSTY_MPM_DISABLE_HOOKS", "1"),
        ("TRUSTY_MPM_DIVERT_WORKER", "1"),
        ("TRUSTY_MPM_PM_UNRESTRICTED", "1"),
    ] {
        for mode in ["--pm-guard", "--pm-guard-shadow"] {
            let stdout = hook(mode, &home, &repo, "rm -f /tmp/abc-*", None, &[env]);
            assert_eq!(deny_reason(&stdout), None, "{mode} under {env:?}");
        }
    }
}
