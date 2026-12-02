//! Tests for the #12199 by-name process kill floor (`process_name_kill.rs`).

use super::*;

/// The hook payload's session id in every row.
const SESSION: &str = "9f1c2b-session";

fn verdict(command: &str) -> Option<String> {
    evaluate_name_kill(command, Some(SESSION))
}

/// 🔴 REGRESSION (#12199): the logged apex-companion command, which ended
/// PR 7107's code-intelligence gate, is refused and names the pid form.
#[test]
fn the_logged_incident_command_is_refused() {
    let reason = verdict("pkill -x make").expect("`pkill -x make` must be refused");
    assert!(reason.contains("pkill -x make"), "{reason}");
    assert!(reason.contains("pid you recorded"), "{reason}");
    // The full logged line: an own-worktree path, then the bare name.
    let logged = "pkill -f '/Users/me/wt/.venv/bin/python' ; pkill -x make";
    assert!(verdict(logged).is_some(), "{logged}");
}

/// #12199: `killall <name>`, a bare `pkill -f` pattern and a plain `pkill`
/// name are refused, wrapped or chained.
#[test]
fn bare_name_kills_are_refused() {
    for command in [
        "killall make",
        "killall -9 cargo",
        "killall -- make",
        "pkill -f 'cargo test -p trusty-mpm'",
        "pkill -f \"sleep 30\"",
        "pkill make",
        "pkill -9 -x make",
        "pkill -SIGKILL -fx make",
        "sudo pkill -x make",
        "timeout 5 pkill -x make",
        "cd /tmp && pkill -x make",
        "bash -c 'pkill -x make'",
        // An absolute path outside the session's own temp dir.
        "pkill -f /usr/bin/make",
        // Another session's scratchpad.
        "pkill -f /private/tmp/claude-502/proj/other-session/scratchpad/run.sh",
        // One bare alternative is enough.
        "pkill -f '/private/tmp/claude-502/proj/9f1c2b-session/scratchpad/a.sh|make'",
    ] {
        assert!(verdict(command).is_some(), "must refuse: {command}");
    }
}

/// #12199: a kill of the agent's own recorded pid or process group, and a
/// `pkill -f` on an absolute path under its own temp dir, run.
#[test]
fn own_pid_group_and_temp_path_kills_are_allowed() {
    for command in [
        "kill 4242",
        "kill -9 \"$PID\"",
        "kill -- -4242",
        "kill -TERM -- -\"$PGID\"",
        "pkill -g 4242",
        "pkill -P \"$PID\"",
        "pkill -F /private/tmp/claude-502/proj/9f1c2b-session/scratchpad/server.pid",
        "pkill -f /private/tmp/claude-502/proj/9f1c2b-session/scratchpad/run.sh",
        "pkill -f '^/tmp/9f1c2b-session/serve.py'",
        "pkill -f \"$SCRATCH/run.sh\"",
        // Not a kill: text and readers.
        "pgrep -x make",
        "echo 'never pkill -x make'",
        "grep -n 'killall make' notes.md",
        "killall -l",
    ] {
        assert_eq!(verdict(command), None, "must allow: {command}");
    }
}

/// #12199: with no session id the own-temp allowance cannot be placed.
#[test]
fn a_temp_path_with_no_session_id_is_refused() {
    let command = "pkill -f /private/tmp/claude-502/proj/9f1c2b-session/scratchpad/run.sh";
    assert!(evaluate_name_kill(command, None).is_some());
    let escape = "pkill -f /private/tmp/9f1c2b-session/../other/run.sh";
    assert!(verdict(escape).is_some(), "{escape}");
}
