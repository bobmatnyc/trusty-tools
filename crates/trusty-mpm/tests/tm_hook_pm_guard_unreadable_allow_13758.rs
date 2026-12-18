//! `tm hook --pm-guard` lets a PM or agent session's unreadable payload run,
//! and logs why (#13758).
//!
//! Why (#13758): the guard stops refusing stdin it cannot read (GP-001: empty,
//! unreadable, truncated or not a JSON object) and lets the call run with a
//! log line, in PM and agent sessions only; a session stamped as the Architect
//! keeps refusing.
//! What: drives the real binary with each GP-001 input in a `pm`-stamped PM
//! session, a `pm`-stamped agent session, a session with no PM stamp and the
//! Architect's two stamps. A PM
//! or agent run must exit 0 with an empty stdout and exactly one stderr line
//! naming GP-001 and the input state, and no payload byte in that line. The
//! Architect and unstamped runs must print the GP-001 deny and no allow line,
//! and so must a PM run whose stderr cannot take the line. A payload that
//! parsed but names no tool call (GP-002) must still deny in a PM or agent
//! session.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_unreadable_allow_13758::`.

use crate::common;

use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Nothing listens on port 1, so a deny's audit POST fails fast.
const UNREACHABLE_DAEMON: &str = "http://127.0.0.1:1";

/// A marker no state name contains, so its presence on stderr means the
/// payload itself was logged.
const PAYLOAD_MARKER: &str = "SECRET-MARKER-13758";

/// Which session the guard runs in, by its launch environment.
#[derive(Clone, Copy, Debug)]
enum Session {
    /// A PM session: the `pm` profile stamp, no sub-agent marker.
    Pm,
    /// An agent thread of a PM session.
    Agent,
    /// The Architect, under its current or legacy profile stamp.
    Architect(&'static str),
    /// No profile stamp, with or without the sub-agent marker.
    Unstamped { agent: bool },
    /// A stamp that names no known profile.
    Unknown(&'static str),
}

/// What one guard run printed.
struct Run {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// A `tm hook --pm-guard` command for `session`, every escape hatch stripped.
fn guard_command(cwd: &std::path::Path, session: Session) -> Command {
    let mut command = common::tm_command_in(common::tm_spawn_home());
    common::socket::aim(&mut command, UNREACHABLE_DAEMON);
    command
        .args(["hook", "--pm-guard"])
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match session {
        Session::Pm => {
            command.env("TRUSTY_MPM_SESSION_PROFILE", "pm");
        }
        Session::Unstamped { agent } => {
            command.env_remove("TRUSTY_MPM_SESSION_PROFILE");
            if agent {
                command.env("CLAUDE_MPM_SUB_AGENT", "1");
            }
        }
        Session::Agent => {
            command
                .env("TRUSTY_MPM_SESSION_PROFILE", "pm")
                .env("CLAUDE_MPM_SUB_AGENT", "1");
        }
        Session::Architect(stamp) | Session::Unknown(stamp) => {
            command.env("TRUSTY_MPM_SESSION_PROFILE", stamp);
        }
    }
    command
}

/// Run the guard in `session` with `stdin` as its standard input.
fn run_with_stdin(session: Session, stdin: Stdio) -> Run {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = guard_command(dir.path(), session)
        .stdin(stdin)
        .output()
        .expect("run tm hook --pm-guard");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Run the guard in `session` with `bytes` on a piped stdin that is then closed.
fn run_with_bytes(session: Session, bytes: &[u8]) -> Run {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut child = guard_command(dir.path(), session)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn tm hook --pm-guard");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(bytes)
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for the guard");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The stderr lines that record a GP-001 allow.
fn allow_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|l| l.contains("GP-001") && l.contains("the call runs"))
        .collect()
}

/// Assert `run` allowed with exactly one log line naming GP-001 and `state`.
fn assert_allowed_and_logged(run: &Run, state: &str, case: &str) {
    assert!(
        run.status.success(),
        "{case}: exit 0 expected, status={:?} stderr={}",
        run.status,
        run.stderr
    );
    assert!(
        run.stdout.trim().is_empty(),
        "{case}: an unreadable payload in a PM or agent session must ALLOW (empty stdout), got: {}",
        run.stdout
    );
    let lines = allow_lines(&run.stderr);
    assert_eq!(
        lines.len(),
        1,
        "{case}: exactly one allow log line expected, stderr: {}",
        run.stderr
    );
    assert!(
        lines[0].contains(&format!("stdin {state}")),
        "{case}: the log line must name the state {state:?}: {}",
        lines[0]
    );
    assert!(
        !run.stderr.contains(PAYLOAD_MARKER) && !run.stderr.contains("rm -rf"),
        "{case}: the log must never carry payload content: {}",
        run.stderr
    );
}

/// Assert `run` printed the GP-001 deny and logged no allow.
fn assert_refused(run: &Run, case: &str) {
    assert!(run.status.success(), "{case}: status={:?}", run.status);
    common::assert_pm_guard_refusals_prefixed(&run.stdout);
    let parsed: serde_json::Value = serde_json::from_str(run.stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "{case}: stdout must be one deny object ({e}): {}",
            run.stdout
        )
    });
    let out = &parsed["hookSpecificOutput"];
    assert_eq!(out["permissionDecision"], "deny", "{case}: {}", run.stdout);
    let reason = out["permissionDecisionReason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("stdin payload") && reason.contains("GP-001"),
        "{case}: the deny must be the GP-001 refusal, got: {reason}"
    );
    assert!(
        allow_lines(&run.stderr).is_empty(),
        "{case}: a refusal must log no allow line: {}",
        run.stderr
    );
}

/// Each GP-001 input that closes its stdin, with the state the log must name.
fn closed_stdin_cases() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    vec![
        ("empty stdin", b"".to_vec(), "empty"),
        ("whitespace-only stdin", b" \n\t".to_vec(), "empty"),
        (
            "non-UTF-8 stdin",
            b"{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"rm -rf /\xff\"}}".to_vec(),
            "unreadable",
        ),
        (
            "truncated payload",
            format!(
                r#"{{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{{"command":"rm -rf / {PAYLOAD_MARKER}"#
            )
            .into_bytes(),
            "truncated",
        ),
        (
            "garbage text",
            format!("garbage {PAYLOAD_MARKER}\n").into_bytes(),
            "not-a-json-object",
        ),
        ("a JSON array", b"[]".to_vec(), "not-a-json-object"),
        (
            "a JSON string",
            br#""PreToolUse""#.to_vec(),
            "not-a-json-object",
        ),
    ]
}

/// 🔴 REGRESSION (#13758): a PM session's unreadable payload runs, logged.
#[test]
fn a_pm_session_allows_and_logs_each_unreadable_payload_13758() {
    for (case, bytes, state) in closed_stdin_cases() {
        let run = run_with_bytes(Session::Pm, &bytes);
        assert_allowed_and_logged(&run, state, case);
    }
    let run = run_with_stdin(Session::Pm, Stdio::null());
    assert_allowed_and_logged(&run, "empty", "stdin at /dev/null");
    // A directory as fd 0: `read(2)` returns `EISDIR`.
    let dir = tempfile::tempdir().expect("tempdir");
    let as_stdin = std::fs::File::open(dir.path()).expect("open a directory for reading");
    let run = run_with_stdin(Session::Pm, Stdio::from(as_stdin));
    assert_allowed_and_logged(&run, "unreadable", "directory as stdin");
}

/// 🔴 REGRESSION (#13758): an agent thread's unreadable payload runs, logged.
#[test]
fn an_agent_session_allows_and_logs_each_unreadable_payload_13758() {
    for (case, bytes, state) in closed_stdin_cases() {
        let run = run_with_bytes(Session::Agent, &bytes);
        assert_allowed_and_logged(&run, state, case);
    }
}

/// 🔴 REGRESSION (#13758): a PM stdin held open past the read deadline runs,
/// logged, and the guard exits while stdin is still open.
#[test]
fn a_pm_session_allows_and_logs_a_stdin_held_open_13758() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut child = guard_command(dir.path(), Session::Pm)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn tm hook --pm-guard");
    let mut stdin = child.stdin.take().expect("child stdin");
    stdin
        .write_all(br#"{"hook_event_name":"PreToolUse","tool_name":"Bash""#)
        .expect("write stdin");
    stdin.flush().expect("flush stdin");
    let mut child_stdout = child.stdout.take().expect("child stdout");
    let mut child_stderr = child.stderr.take().expect("child stderr");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let mut err = String::new();
        let _ = child_stdout.read_to_string(&mut out);
        let _ = child_stderr.read_to_string(&mut err);
        let _ = tx.send((out, err));
    });
    // Past the 5 s guard read deadline, short of the 10 s hook timeout.
    let streams = rx.recv_timeout(std::time::Duration::from_secs(9));
    drop(stdin);
    let status = child.wait().expect("wait for the guard");
    let (stdout, stderr) = streams.expect("the guard must exit while stdin is still open");
    let run = Run {
        status,
        stdout,
        stderr,
    };
    assert_allowed_and_logged(&run, "unreadable", "stdin held open");
}

/// 🔴 #13758 scope: the Architect, under either stamp, still refuses GP-001.
#[test]
fn an_architect_session_still_refuses_unreadable_input_13758() {
    for stamp in ["architect", "supervisor"] {
        for (case, bytes, _) in closed_stdin_cases() {
            let run = run_with_bytes(Session::Architect(stamp), &bytes);
            assert_refused(&run, &format!("{stamp}: {case}"));
        }
        let run = run_with_stdin(Session::Architect(stamp), Stdio::null());
        assert_refused(&run, &format!("{stamp}: stdin at /dev/null"));
    }
}

/// 🔴 REGRESSION (#13758): a missing stamp names no PM or agent session, so
/// the GP-001 deny stays; so does an unknown or empty one.
#[test]
fn a_session_with_no_pm_stamp_refuses_unreadable_input_13758() {
    for session in [
        Session::Unstamped { agent: false },
        Session::Unstamped { agent: true },
        Session::Unknown(""),
        Session::Unknown("other"),
    ] {
        for (case, bytes, _) in closed_stdin_cases() {
            let run = run_with_bytes(session, &bytes);
            assert_refused(&run, &format!("{session:?}: {case}"));
        }
    }
}

/// Run the PM-stamped guard on garbage stdin, with `prepare` applied to its
/// command, and return what it printed.
fn run_pm_with_stderr(prepare: impl FnOnce(&mut Command)) -> Run {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut command = guard_command(dir.path(), Session::Pm);
    prepare(&mut command);
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn tm hook --pm-guard");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(b"garbage\n")
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for the guard");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// 🔴 REGRESSION (#13758 criterion 2): with fd 2 closed at exec, as the shell's
/// `2>&-` leaves it, the line goes nowhere, so the call is refused.
#[test]
fn a_pm_session_with_stderr_closed_refuses_unreadable_input_13758() {
    use std::os::unix::process::CommandExt;
    let run = run_pm_with_stderr(|command| {
        // SAFETY: runs in the forked child before exec and calls only
        // `close`, which is async-signal-safe; nothing there uses fd 2 after.
        unsafe {
            command.pre_exec(|| match libc::close(2) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
    });
    assert_refused(&run, "stderr closed (2>&-)");
}

/// 🔴 REGRESSION (#13758 criterion 2): the other stderrs that lose the line.
#[test]
fn a_pm_session_with_an_unwritable_stderr_refuses_unreadable_input_13758() {
    let run = run_pm_with_stderr(|command| {
        command.stderr(Stdio::null());
    });
    assert_refused(&run, "stderr discarded");
    // Every write to a read-only fd 2 fails with `EBADF`.
    let read_only = tempfile::NamedTempFile::new().expect("temp file");
    let read_only = std::fs::File::open(read_only.path()).expect("open read-only");
    let run = run_pm_with_stderr(|command| {
        command.stderr(Stdio::from(read_only));
    });
    assert_refused(&run, "stderr read-only");
}

/// 🔴 #13758 preserve: a payload the guard READ but cannot classify (GP-002)
/// still denies in a PM and an agent session, and logs no GP-001 allow.
#[test]
fn gp_002_still_denies_in_a_pm_or_agent_session_13758() {
    for session in [Session::Pm, Session::Agent] {
        for payload in [
            r#"{"hook_event_name":"PreToolUse","tool_name":42}"#,
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#,
        ] {
            let run = run_with_bytes(session, payload.as_bytes());
            let case = format!("{session:?}: {payload}");
            assert!(run.status.success(), "{case}: status={:?}", run.status);
            common::assert_pm_guard_refusals_prefixed(&run.stdout);
            let parsed: serde_json::Value = serde_json::from_str(run.stdout.trim())
                .unwrap_or_else(|e| panic!("{case}: GP-002 must still deny ({e}): {}", run.stdout));
            let out = &parsed["hookSpecificOutput"];
            assert_eq!(out["permissionDecision"], "deny", "{case}");
            let reason = out["permissionDecisionReason"].as_str().unwrap_or_default();
            assert!(reason.contains("GP-002"), "{case}: got {reason}");
            assert!(
                allow_lines(&run.stderr).is_empty(),
                "{case}: {}",
                run.stderr
            );
        }
    }
}
