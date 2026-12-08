//! End-to-end proof that `tm hook --pm-guard` refuses to remove a live
//! session's project root (#12224).
//!
//! Why: on 2026-11-29 a merged-branch cleanup removed `.worktrees/ta`, the
//! project root of the live session tm-ta, with a plain `git worktree remove`.
//! Only the built binary proves the refusal reaches the PM, who was exempt from
//! every worktree-removal rule before this.
//! What: the guard runs as the PM under a scratch `$HOME` whose session store
//! holds one active record rooted at a temp worktree. No tmux server is reached:
//! the scratch home is refused host tmux (#5784), and `$TMUX`/`TMUX_TMPDIR` are
//! unset. Each removal spelling must deny and name the session.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_live_root_12224::`.

use crate::common;
use trusty_common::install_paths::MPM_DIR_NAME;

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
        "session_id": "s-12224",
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
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

/// Criteria 1, 3 and 4 end to end: the PM's `git worktree remove`, with and
/// without `--force`, and its `rm -rf` of the tree, all deny naming tm-ta.
#[test]
fn pm_guard_refuses_removing_a_live_sessions_root_12224() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let home = root.join("home");
    let repo = root.join("repo");
    let wt = repo.join(".worktrees/ta");
    std::fs::create_dir_all(repo.join(".git")).expect("mkdir repo");
    std::fs::create_dir_all(&wt).expect("mkdir worktree");
    std::fs::write(wt.join(".git"), "gitdir: /nowhere\n").expect("write .git file");
    common::write_disk_threshold(&home, 100);
    let store = home.join(MPM_DIR_NAME).join("session-manager");
    std::fs::create_dir_all(&store).expect("mkdir store");
    let id = "6dd1dcd3-1e25-4e1c-9ba0-8fe379e420a7";
    let ws = serde_json::to_string(&wt).expect("path json");
    std::fs::write(
        store.join("sessions.json"),
        format!(
            r#"{{"sessions":{{"{id}":{{"id":"{id}","task":"t","tmux_name":"tm-ta","cwd":{ws},"state":"active","created_at":"2026-11-29T16:00:00Z","workspace_path":{ws}}}}}}}"#
        ),
    )
    .expect("write store");

    for command in [
        format!("git worktree remove {}", wt.display()),
        format!("git worktree remove --force {}", wt.display()),
        "git worktree remove -f -f .worktrees/ta".to_string(),
        format!("rm -rf {}", wt.display()),
    ] {
        let stdout = guard(&home, &repo, &command);
        let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("`{command}` must deny, got {stdout:?}: {e}"));
        let out = &parsed["hookSpecificOutput"];
        assert_eq!(out["permissionDecision"], "deny", "`{command}`: {stdout}");
        let reason = out["permissionDecisionReason"].as_str().unwrap_or_default();
        assert!(
            reason.contains("tm-ta"),
            "`{command}` names the session: {reason}"
        );
    }
}
