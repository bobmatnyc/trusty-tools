//! Tests for the `tm prompt` child runner (#9879), with `sh` as a fake `claude`.

use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::ExitStatus;
use std::time::Duration;

use super::*;

const SUCCESS: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"PONG","session_id":"s-1","total_cost_usd":0.25,"duration_ms":1200}"#;

fn sh(script: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(script);
    cmd
}

fn never() -> std::future::Pending<i32> {
    std::future::pending()
}

async fn run(script: &str, timeout: Duration) -> RunEnd {
    run_child(sh(script), "the prompt\n", timeout, never())
        .await
        .expect("run_child")
}

fn success_result() -> PromptResult {
    PromptResult::parse(SUCCESS).expect("parse")
}

fn exited(code: i32, result: Option<PromptResult>) -> RunEnd {
    RunEnd::Exited {
        status: ExitStatus::from_raw(code << 8),
        result,
        stderr_tail: String::new(),
    }
}

/// `pid` is gone (or a zombie init has not reaped yet) within two seconds.
fn assert_gone(pid: i32) {
    for _ in 0..40 {
        if nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A reparented zombie still answers kill(0); it holds no resources.
    let stat = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&stat.stdout);
    assert!(
        stat.trim().is_empty() || stat.starts_with('Z'),
        "pid {pid} still alive: {stat}"
    );
}

fn read_pid(path: &Path) -> i32 {
    for _ in 0..40 {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no pid in {}", path.display());
}

#[test]
fn parse_reads_a_result_event_and_skips_others() {
    assert_eq!(
        PromptResult::parse(r#"{"type":"system","subtype":"init"}"#),
        None
    );
    assert_eq!(PromptResult::parse("not json"), None);
    let r = success_result();
    assert_eq!(r.result, "PONG");
    assert!(!r.is_error);
    assert_eq!(r.cost_usd, Some(0.25));
    assert_eq!(r.session_id.as_deref(), Some("s-1"));
    assert_eq!(r.duration_ms, Some(1200));
    assert_eq!(r.subtype, "success");
    let legacy = PromptResult::parse(r#"{"type":"result","cost_usd":0.5}"#).expect("legacy");
    assert_eq!(legacy.cost_usd, Some(0.5));
}

#[tokio::test]
async fn a_success_result_is_read_from_stream_json() {
    let script = format!(
        "cat >/dev/null; echo '{{\"type\":\"system\",\"subtype\":\"init\"}}'; echo '{SUCCESS}'"
    );
    let end = run(&script, Duration::from_secs(10)).await;
    let rep = report(&end, false);
    assert_eq!(rep.code, 0, "{rep:?}");
    assert_eq!(rep.stdout.as_deref(), Some("PONG"));
    assert_eq!(rep.stderr, None);
}

#[tokio::test]
async fn the_prompt_reaches_the_child_stdin() {
    let script = r#"read p; printf '{"type":"result","subtype":"success","is_error":false,"result":"got %s"}\n' "$p""#;
    let end = run(script, Duration::from_secs(10)).await;
    assert_eq!(
        report(&end, false).stdout.as_deref(),
        Some("got the prompt")
    );
}

#[tokio::test]
async fn an_error_result_exits_nonzero_and_prints_no_result() {
    let script = r#"cat >/dev/null; echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"it broke"}'; exit 1"#;
    let rep = report(&run(script, Duration::from_secs(10)).await, true);
    assert_eq!(rep.code, EXIT_FAILED);
    assert_eq!(rep.stdout, None);
    let err = rep.stderr.expect("reason");
    assert!(
        err.contains("error_during_execution") && err.contains("it broke"),
        "{err}"
    );
}

#[tokio::test]
async fn a_nonzero_exit_without_result_reports_stderr() {
    let rep = report(
        &run("echo boom >&2; exit 3", Duration::from_secs(10)).await,
        false,
    );
    assert_eq!(rep.code, EXIT_FAILED);
    assert_eq!(rep.stdout, None);
    let err = rep.stderr.expect("reason");
    assert!(
        err.contains("without a result event") && err.contains("boom"),
        "{err}"
    );
}

#[tokio::test]
async fn a_hung_child_is_killed_and_reaped_on_timeout() {
    let dir = tempfile::tempdir().expect("tmp");
    let (sh_pid, sleep_pid) = (dir.path().join("sh"), dir.path().join("sleep"));
    let script = format!(
        "echo $$ > {}; sleep 300 & echo $! > {}; wait",
        sh_pid.display(),
        sleep_pid.display()
    );
    let started = std::time::Instant::now();
    let end = run(&script, Duration::from_millis(500)).await;
    assert!(matches!(end, RunEnd::TimedOut(_, None)), "{end:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    // The leader was reaped by run_child; the grandchild died with the group.
    assert_gone(read_pid(&sh_pid));
    assert_gone(read_pid(&sleep_pid));
    let rep = report(&end, false);
    assert_eq!((rep.code, rep.stdout), (EXIT_TIMEOUT, None));
}

#[tokio::test]
async fn a_signal_kills_and_reaps_the_child() {
    let dir = tempfile::tempdir().expect("tmp");
    let pid_file = dir.path().join("pid");
    let script = format!("echo $$ > {}; exec sleep 300", pid_file.display());
    let shutdown = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        libc::SIGTERM
    };
    let end = run_child(sh(&script), "", Duration::from_secs(60), shutdown)
        .await
        .expect("run_child");
    assert!(
        matches!(end, RunEnd::Signalled(libc::SIGTERM, None)),
        "{end:?}"
    );
    assert_gone(read_pid(&pid_file));
    let rep = report(&end, false);
    assert_eq!((rep.code, rep.stdout), (128 + libc::SIGTERM, None));
}

#[test]
fn report_success_prints_the_result_only() {
    let rep = report(&exited(0, Some(success_result())), false);
    assert_eq!(
        rep,
        Report {
            code: 0,
            stdout: Some("PONG".into()),
            stderr: None
        }
    );
}

/// Fail-Open Check: no failing end prints a result or exits 0.
#[test]
fn report_never_prints_a_result_on_failure() {
    let mut error = success_result();
    error.is_error = true;
    let mut max_turns = success_result();
    max_turns.subtype = "error_max_turns".into();
    let ends = [
        exited(1, Some(success_result())),
        exited(0, Some(error)),
        exited(0, Some(max_turns)),
        exited(0, None),
        RunEnd::TimedOut(Duration::from_secs(1), None),
        RunEnd::Signalled(libc::SIGINT, Some("s-9879".into())),
    ];
    for end in &ends {
        for json in [false, true] {
            let rep = report(end, json);
            assert_ne!(rep.code, 0, "{end:?}");
            assert_eq!(rep.stdout, None, "{end:?}");
            assert!(rep.stderr.is_some(), "{end:?}");
        }
    }
}

#[test]
fn json_output_has_the_documented_shape() {
    let rep = report(&exited(0, Some(success_result())), true);
    let v: serde_json::Value = serde_json::from_str(&rep.stdout.expect("json")).expect("valid");
    let mut keys: Vec<_> = v.as_object().expect("object").keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "cost_usd",
            "duration_ms",
            "is_error",
            "result",
            "session_id"
        ]
    );
    assert_eq!(v["result"], "PONG");
    assert_eq!(v["is_error"], false);
    assert_eq!(v["cost_usd"], 0.25);
    assert_eq!(v["session_id"], "s-1");
    assert_eq!(v["duration_ms"], 1200);
}

/// #9879: the `system/init` session id of a run tm killed rides on its end,
/// so `tm prompt` can end that run's record; an exited run carries none.
#[tokio::test]
async fn the_init_session_id_rides_on_a_killed_end() {
    let script = r#"echo '{"type":"system","subtype":"init","session_id":"s-init"}'; echo '{"type":"system","subtype":"other","session_id":"s-other"}'; exec sleep 300"#;
    let end = run(script, Duration::from_millis(1500)).await;
    assert!(matches!(end, RunEnd::TimedOut(..)), "{end:?}");
    assert_eq!(end.killed_session_id(), Some("s-init"));
    assert_eq!(exited(0, Some(success_result())).killed_session_id(), None);
}
