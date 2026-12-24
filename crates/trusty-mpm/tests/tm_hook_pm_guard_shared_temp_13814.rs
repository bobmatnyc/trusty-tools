//! End-to-end proof that `tm hook --pm-guard` refuses a wildcard delete under
//! a shared temp root (#13814).
//!
//! Why: on 12-14 three agents in three sessions cleaned up with `rm` and a
//! wildcard under `/tmp` or `/var/folders/*/*/T/`, and another session lost its
//! helper files twice. Only the built binary proves the refusal reaches the
//! caller.
//! What: the guard runs as the PM under a scratch `$HOME`, against an
//! unreachable daemon URL; each command is judged, never run. The two observed
//! forms must deny and name the `mktemp -d` form; a concrete temp path and a
//! wildcard outside the shared temp roots must stay allowed.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_shared_temp_13814::`.

use crate::common;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

/// The guard's stdout for a PM Bash `command` run from `repo`.
fn guard(home: &Path, repo: &Path, command: &str) -> String {
    let mut cmd = common::tm_command_in(home);
    cmd.args(["--url", "http://127.0.0.1:1", "hook", "--pm-guard"])
        .current_dir(repo)
        .env("CLAUDE_PROJECT_DIR", repo)
        .env("TRUSTY_MPM_SESSION_PROFILE", "pm")
        .env_remove("TRUSTY_MPM_ALLOW_HOST_STATE")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .env_remove("TMUX")
        .env_remove("TMUX_TMPDIR")
        .env_remove("TMUX_PANE");
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --pm-guard`");
    let payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": "s-13814",
        "cwd": repo.display().to_string(),
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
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
