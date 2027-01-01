//! #13006 D2: the proof verdict on the `architect_send` queue line, against
//! stub verifiers in a tempdir. The no-proof bytes are also pinned by the
//! `serve-send*` recordings.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::Deps;
use super::tools::send;
use super::verify::{Cause, Claim, MALFORMED, UNAVAILABLE, verdict};
use crate::clock::FakeClock;
use crate::exec_stub;
use crate::inbox::cursor::Inbox;
use crate::pyjson_load::loads;

const NOW: f64 = 1_795_784_400.0;
/// Serializes this file's verifier runs, one at a time. It does not cover
/// [`stub`] writes or forks elsewhere in the test binary; [`stub`] is safe on
/// its own (#13053).
static SPAWN: Mutex<()> = Mutex::new(());

fn no_env(_: &str) -> Option<String> {
    None
}

fn nonce() -> io::Result<String> {
    Ok("00000001".to_owned())
}

/// A `/bin/sh` verifier in `dir` that logs argv and stdin, then runs `body`.
/// #13053: installed by a `cp` child, so no write fd to it lives in this
/// process for a sibling thread's fork to inherit (ETXTBSY on exec).
fn stub(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("ta");
    let d = dir.display();
    let script = format!("#!/bin/sh\necho \"$@\" >> '{d}/calls'\ncat > '{d}/stdin'\n{body}\n");
    exec_stub::write_executable(&path, script).unwrap();
    path
}

/// Sends `args` with `verifier`; returns the parsed queue line.
fn send_with(dir: &Path, verifier: Option<PathBuf>, args: &str) -> serde_json::Value {
    send_logged(dir, verifier, args).0
}

/// [`send_with`], also returning what the send wrote to the server's stderr.
fn send_logged(dir: &Path, verifier: Option<PathBuf>, args: &str) -> (serde_json::Value, String) {
    let _g = SPAWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    send_held(dir, verifier, args)
}

/// [`send_logged`] and how long the send took once it held [`SPAWN`].
// #14595: an escaped holder now keeps a verifier run to its 5 s bound, so a
// clock started before the lock also counts the runs queued ahead.
fn send_timed(
    dir: &Path,
    verifier: Option<PathBuf>,
    args: &str,
) -> (serde_json::Value, String, Duration) {
    let _g = SPAWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let start = Instant::now();
    let (v, log) = send_held(dir, verifier, args);
    (v, log, start.elapsed())
}

/// The body of [`send_logged`], for a caller holding [`SPAWN`].
fn send_held(dir: &Path, verifier: Option<PathBuf>, args: &str) -> (serde_json::Value, String) {
    let clock = FakeClock::new(NOW);
    let d = Deps {
        env: &no_env,
        checkout: Some(dir.to_path_buf()),
        status: Vec::new(),
        clock: &clock,
        nonce: &nonce,
        verifier,
    };
    let inbox = Inbox::locate(&no_env, Some(dir)).unwrap();
    let mut err = Vec::new();
    let out = send(&loads(args).unwrap(), None, &d, &inbox, &mut err);
    assert!(out.is_ok(), "the send is queued: {out:?}");
    let q = std::fs::read_to_string(dir.join("inbox/pm-messages.jsonl")).unwrap();
    let last = q.lines().last().unwrap();
    let log = String::from_utf8(err).unwrap();
    (serde_json::from_str(last).unwrap(), log)
}

/// Asserts `log` is exactly one cause line for `want`, named `keyword`.
fn assert_cause(log: &str, want: Cause, keyword: &str, verifier: Option<&Path>) {
    assert_eq!(want.keyword(), keyword);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "one cause line: {log:?}");
    assert!(lines[0].contains(&format!("cause={keyword}")), "{log}");
    let head = |l: &str| {
        l.split(" elapsed_ms=")
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let expected = want.log_line(verifier, Duration::ZERO);
    assert_eq!(head(lines[0]), head(&expected));
}

/// The cause [`verdict`] returns for `verifier`, called directly.
fn cause_of(verifier: Option<&Path>) -> Cause {
    let _g = SPAWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let claim = Claim {
        proof: "p.1",
        text: "hi",
        sender: "codex",
        kind: "question",
        urgent: true,
    };
    verdict(verifier, &claim).unwrap_err()
}

const PROOF: &str =
    r#"{"text": "hi", "sender": "codex", "kind": "question", "urgent": true, "proof": "p.1"}"#;

fn calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("calls")).unwrap_or_default()
}

#[test]
fn send_without_proof_queues_todays_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let ta = stub(dir.path(), "echo ok");
    let v = send_with(dir.path(), Some(ta), r#"{"text": "hi", "sender": "codex"}"#);
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    let want = ["kind", "nonce", "sender", "session", "source", "text", "ts"];
    assert_eq!(keys, want, "no proof field");
    assert_eq!(calls(dir.path()), "", "the verifier never runs");
}

#[test]
fn send_proof_ok_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ta = stub(dir.path(), "echo ok");
    let (v, log) = send_logged(dir.path(), Some(ta), PROOF);
    assert_eq!(v["proof"], "ok");
    assert_eq!(log, "", "an ok verdict logs no cause");
    assert_eq!(calls(dir.path()), "handoff verify\n", "exactly one run");
    let stdin = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    let got: serde_json::Value = serde_json::from_str(&stdin).unwrap();
    let want = serde_json::json!({"contract": 1, "aud": "architect", "proof": "p.1",
        "text": "hi", "sender": "codex", "kind": "question", "urgent": 1});
    assert_eq!(got, want);
}

#[test]
fn send_proof_fail_reason_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ta = stub(dir.path(), "echo 'fail replay'; exit 1");
    let (v, log) = send_logged(dir.path(), Some(ta), PROOF);
    assert_eq!(v["proof"], "fail:replay");
    assert_eq!(v["text"], "hi", "the message is still queued");
    assert_eq!(log, "", "a clean refusal logs no cause");
}

#[test]
fn send_proof_missing_binary_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent/ta");
    let (v, log) = send_logged(dir.path(), Some(absent.clone()), PROOF);
    assert_eq!(v["proof"], UNAVAILABLE);
    assert_cause(
        &log,
        Cause::SpawnFailed,
        "spawn_failed",
        Some(absent.as_path()),
    );
    assert_eq!(cause_of(Some(absent.as_path())), Cause::SpawnFailed);
    let none = tempfile::tempdir().unwrap();
    let (v, log) = send_logged(none.path(), None, PROOF);
    assert_eq!(v["proof"], UNAVAILABLE);
    assert_cause(&log, Cause::NoVerifier, "no_verifier", None);
    assert!(log.contains("verifier=none"), "{log}");
    assert_eq!(cause_of(None), Cause::NoVerifier);
}

#[test]
fn send_proof_relative_verifier_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let rel = PathBuf::from("ta");
    let (v, log) = send_logged(dir.path(), Some(rel.clone()), PROOF);
    assert_eq!(v["proof"], UNAVAILABLE);
    assert_cause(
        &log,
        Cause::RelativePath,
        "relative_path",
        Some(rel.as_path()),
    );
    assert_eq!(cause_of(Some(rel.as_path())), Cause::RelativePath);
}

#[test]
fn send_proof_timeout_fails_closed_and_kills_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let ta = stub(
        dir.path(),
        &format!("sleep 30 & echo $! > '{d}/gc'\nwait\necho ok"),
    );
    let (v, log, took) = send_timed(dir.path(), Some(ta.clone()), PROOF);
    assert!(
        took < Duration::from_secs(10),
        "bounded at 5 s, took {took:?}"
    );
    assert_eq!(v["proof"], UNAVAILABLE);
    assert_cause(&log, Cause::Timeout, "timeout", Some(ta.as_path()));
    assert_gone(read_pid(dir.path()));
}

/// The pid the stub wrote to `gc`.
fn read_pid(dir: &Path) -> i32 {
    let s = std::fs::read_to_string(dir.join("gc")).unwrap();
    s.trim().parse().unwrap()
}

/// Whether `pid` has stopped running. A zombie counts as stopped: a killed
/// orphan stays a zombie under a PID 1 that does not reap.
#[cfg(target_os = "linux")]
fn stopped(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    // The state is the first field after the parenthesised command name.
    let state = stat
        .rsplit_once(')')
        .map_or("", |(_, rest)| rest.trim_start());
    state.starts_with('Z') || state.starts_with('X')
}

/// Whether `pid` has stopped running; launchd reaps orphans on macOS.
#[cfg(not(target_os = "linux"))]
fn stopped(pid: i32) -> bool {
    // SAFETY: signal 0 only probes whether the pid exists.
    unsafe { libc::kill(pid, 0) != 0 }
}

/// Waits up to 3 s for `pid` to stop; fails the test otherwise.
fn assert_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !stopped(pid) {
        assert!(Instant::now() < deadline, "descendant {pid} still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// #13006: a verifier that exits 0 with `ok` but leaves `sleep 30` holding
/// its stdout. Proof is `ok`: the verdict reads the verifier's own exit and
/// output, and the group kill closes the pipe so that output is read to EOF.
#[test]
fn send_proof_descendant_holding_stdout_is_bounded_and_killed() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let ta = stub(
        dir.path(),
        &format!("sleep 30 & echo $! > '{d}/gc'\necho ok"),
    );
    let (v, log, took) = send_timed(dir.path(), Some(ta), PROOF);
    assert!(took < Duration::from_secs(10), "bounded, took {took:?}");
    assert_eq!(v["proof"], "ok");
    assert_eq!(log, "", "an ok verdict logs no cause");
    assert_gone(read_pid(dir.path()));
}

/// Runs each `(stub body, cause, keyword)` through a send and through
/// [`verdict`] directly; the queue value is [`UNAVAILABLE`] for every one.
fn assert_cases(cases: &[(&str, Cause, &str)]) {
    for &(body, want, keyword) in cases {
        let dir = tempfile::tempdir().unwrap();
        let ta = stub(dir.path(), body);
        let (v, log) = send_logged(dir.path(), Some(ta.clone()), PROOF);
        assert_eq!(v["proof"], UNAVAILABLE, "{body}");
        assert_cause(&log, want, keyword, Some(ta.as_path()));
        assert_eq!(cause_of(Some(ta.as_path())), want, "{body}");
    }
}

#[test]
fn send_proof_unknown_exit_fails_closed() {
    assert_cases(&[
        (
            "echo ok; exit 3",
            Cause::ExitCode(3),
            "unexpected_exit_code",
        ),
        (
            "echo 'fail replay'; exit 3",
            Cause::ExitCode(3),
            "unexpected_exit_code",
        ),
        ("kill -9 $$", Cause::Signal(9), "killed_by_signal"),
    ]);
}

#[test]
fn send_proof_unparseable_output_fails_closed() {
    assert_cases(&[
        (
            "echo ok; exit 1",
            Cause::ExitMismatch,
            "exit_stdout_mismatch",
        ),
        (
            "echo 'fail replay'",
            Cause::ExitMismatch,
            "exit_stdout_mismatch",
        ),
        (
            "echo 'fail Bad-Reason'; exit 1",
            Cause::ReasonPattern,
            "reason_pattern",
        ),
        (
            "echo 'fail abcdefghijklmnopqrstuvwxyzabcdefg'; exit 1",
            Cause::ReasonPattern,
            "reason_pattern",
        ),
        (
            "printf 'ok\\nok\\n'",
            Cause::StdoutMultiline,
            "stdout_multiline",
        ),
        ("echo ' ok'", Cause::StdoutUnparseable, "stdout_unparseable"),
        ("exit 0", Cause::StdoutEmpty, "stdout_empty"),
        (r"printf '\377'", Cause::StdoutNotUtf8, "stdout_not_utf8"),
    ]);
}

#[test]
fn send_proof_not_a_string_is_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let ta = stub(dir.path(), "echo ok");
    let args = r#"{"text": "hi", "sender": "codex", "proof": 5}"#;
    let (v, log) = send_logged(dir.path(), Some(ta.clone()), args);
    assert_eq!(v["proof"], MALFORMED);
    assert_eq!(calls(dir.path()), "", "no verifier run");
    assert_cause(
        &log,
        Cause::MalformedProof,
        "proof_not_string",
        Some(ta.as_path()),
    );
}

/// #13006: a descendant in its own process group escapes the group kill and
/// keeps stdout open after the verifier exits; that is not a timeout.
#[test]
fn send_proof_undrained_pipes_are_their_own_cause() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    // The descendant writes its pid only after leaving the group, and the
    // verifier waits for that file, so the group kill cannot race the move.
    let body = format!(
        "perl -e 'setpgrp(0,0); open(F, \">\", \"{d}/gc\"); print F $$; close F; sleep 30' &\n\
         while [ ! -s '{d}/gc' ]; do sleep 0.05; done\necho ok"
    );
    let ta = stub(dir.path(), &body);
    let (v, log) = send_logged(dir.path(), Some(ta.clone()), PROOF);
    let pid = read_pid(dir.path());
    // SAFETY: SIGKILL to the escaped descendant this test started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(v["proof"], UNAVAILABLE);
    assert_cause(
        &log,
        Cause::Undrained,
        "pipes_not_drained",
        Some(ta.as_path()),
    );
}

/// #13006: the cause line holds no claim content and no verifier output,
/// whatever the verifier echoes back.
#[test]
fn send_proof_cause_line_carries_no_claim() {
    let args = r#"{"text": "secret-text-zq", "sender": "sender-zq", "proof": "proof-zq"}"#;
    for body in [
        "cat \"$D/stdin\"; cat \"$D/stdin\" >&2; exit 3",
        "cat \"$D/stdin\"; exit 0",
        "echo 'fail proof-zq'; exit 1",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let ta = stub(dir.path(), &format!("D='{d}'\n{body}"));
        let (v, log) = send_logged(dir.path(), Some(ta), args);
        assert_eq!(v["proof"], UNAVAILABLE, "{body}");
        assert_eq!(log.lines().count(), 1, "{log}");
        for s in ["secret-text-zq", "sender-zq", "proof-zq", "contract"] {
            assert!(!log.contains(s), "{body}: {s} in {log}");
        }
    }
}

/// #13053: stubs written by [`stub`] exec while sibling threads fork. Each
/// forked child sleeps before exec, holding every fd it inherited, so a stub
/// written with a write fd in this process would fail with `spawn_failed`.
#[test]
fn stubs_exec_while_sibling_threads_fork() {
    let stop = Arc::new(AtomicBool::new(false));
    let forkers: Vec<_> = (0..8)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut cmd = Command::new("/bin/true");
                    // SAFETY: the hook calls only usleep, which is
                    // async-signal-safe, between fork and exec.
                    unsafe {
                        cmd.pre_exec(|| {
                            libc::usleep(5_000);
                            Ok(())
                        });
                    }
                    let _ = cmd.status();
                }
            })
        })
        .collect();
    let claim = Claim {
        proof: "p.1",
        text: "hi",
        sender: "codex",
        kind: "question",
        urgent: true,
    };
    // ETXTBSY on exec is a Linux race: pre-fix, 200 rounds failed 3 runs of
    // 3 on a Linux host and 630 rounds never failed on macOS, where a round
    // is slower.
    let rounds = if cfg!(target_os = "linux") { 200 } else { 30 };
    let mut failed = Vec::new();
    for round in 0..rounds {
        let dir = tempfile::tempdir().unwrap();
        let ta = stub(dir.path(), "echo ok");
        let got = verdict(Some(ta.as_path()), &claim);
        if got != Ok("ok".to_owned()) {
            failed.push(format!("round {round}: {got:?}"));
        }
    }
    stop.store(true, Ordering::Relaxed);
    for f in forkers {
        f.join().unwrap();
    }
    assert!(failed.is_empty(), "stub exec failed: {failed:?}");
}
