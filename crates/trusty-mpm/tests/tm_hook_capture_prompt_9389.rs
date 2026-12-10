//! End-to-end proof that `tm hook --capture-prompt` exits 0 with the daemon
//! down (#9389).
//!
//! Why: only the built binary proves the exit status and an empty stdout (a
//! `UserPromptSubmit` hook's stdout becomes model context) when the palace
//! write fails; the unit suite drives `capture` in-process.
//! What: spawns the hook under a scratch `$HOME` with `TRUSTY_MEMORY_SOCKET`
//! naming a socket nothing serves, pipes a human prompt in, and reads the
//! ledger the failure was counted in.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_capture_prompt_9389::`.

use crate::common;

use std::io::Write;
use std::process::Stdio;

#[test]
fn the_hook_exits_0_and_counts_the_failure_with_the_daemon_down() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let socket = home.path().join("no-daemon.sock");
    let mut cmd = common::tm_command_in(home.path());
    cmd.args(["hook", "--capture-prompt"])
        .current_dir(project.path())
        .env("CLAUDE_PROJECT_DIR", project.path())
        .env(trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV, &socket)
        .env_remove("TMUX_PANE")
        .env_remove("TRUSTY_MPM_SESSION_PROFILE")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT");
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --capture-prompt`");
    let payload = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "s-9389",
        "prompt": "rebuild the search index tonight",
    });
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the hook exits 0: {out:?}");
    assert!(out.stdout.is_empty(), "stdout becomes context: {out:?}");
    assert!(stderr.contains("palace write failed"), "{stderr}");
    // The same install_paths resolution the hook uses, rooted at the test home.
    let root = trusty_mpm::core::paths::FrameworkPaths::try_under_home(home.path())
        .expect("the framework root resolves under the test home")
        .root;
    let ledger = trusty_mpm::core::prompt_capture::ledger_path(&root);
    let rows = std::fs::read_to_string(&ledger).expect("the failure is counted");
    assert!(rows.contains("\"outcome\":\"failed\""), "{rows}");
}
