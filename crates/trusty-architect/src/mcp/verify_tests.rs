//! #13006 D2: the proof verdict on the `architect_send` queue line, against
//! stub verifiers in a tempdir. The no-proof bytes are also pinned by the
//! `serve-send*` recordings.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Deps;
use super::tools::send;
use super::verify::{MALFORMED, UNAVAILABLE};
use crate::clock::FakeClock;
use crate::inbox::cursor::Inbox;
use crate::pyjson_load::loads;

const NOW: f64 = 1_795_784_400.0;
/// Serializes stub writes and spawns, so no fork holds a stub open for writing.
static SPAWN: Mutex<()> = Mutex::new(());

fn no_env(_: &str) -> Option<String> {
    None
}

fn nonce() -> io::Result<String> {
    Ok("00000001".to_owned())
}

/// A `/bin/sh` verifier in `dir` that logs argv and stdin, then runs `body`.
fn stub(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("ta");
    let d = dir.display();
    let script = format!("#!/bin/sh\necho \"$@\" >> '{d}/calls'\ncat > '{d}/stdin'\n{body}\n");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Sends `args` with `verifier`; returns the parsed queue line.
fn send_with(dir: &Path, verifier: Option<PathBuf>, args: &str) -> serde_json::Value {
    let _g = SPAWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let out = send(&loads(args).unwrap(), &d, &inbox, &mut err);
    assert!(out.is_ok(), "the send is queued: {out:?}");
    let q = std::fs::read_to_string(dir.join("inbox/pm-messages.jsonl")).unwrap();
    let last = q.lines().last().unwrap();
    serde_json::from_str(last).unwrap()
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
    let v = send_with(dir.path(), Some(ta), PROOF);
    assert_eq!(v["proof"], "ok");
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
    let v = send_with(dir.path(), Some(ta), PROOF);
    assert_eq!(v["proof"], "fail:replay");
    assert_eq!(v["text"], "hi", "the message is still queued");
}

#[test]
fn send_proof_missing_binary_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let v = send_with(dir.path(), Some(dir.path().join("absent/ta")), PROOF);
    assert_eq!(v["proof"], UNAVAILABLE);
    let none = tempfile::tempdir().unwrap();
    assert_eq!(send_with(none.path(), None, PROOF)["proof"], UNAVAILABLE);
}

#[test]
fn send_proof_relative_verifier_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let v = send_with(dir.path(), Some(PathBuf::from("ta")), PROOF);
    assert_eq!(v["proof"], UNAVAILABLE);
}

#[test]
fn send_proof_timeout_fails_closed_and_kills_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let ta = stub(
        dir.path(),
        &format!("sleep 30 & echo $! > '{d}/gc'\nwait\necho ok"),
    );
    let start = Instant::now();
    let v = send_with(dir.path(), Some(ta), PROOF);
    assert!(start.elapsed() < Duration::from_secs(10), "bounded at 5 s");
    assert_eq!(v["proof"], UNAVAILABLE);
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
    let start = Instant::now();
    let v = send_with(dir.path(), Some(ta), PROOF);
    let took = start.elapsed();
    assert!(took < Duration::from_secs(10), "bounded, took {took:?}");
    assert_eq!(v["proof"], "ok");
    assert_gone(read_pid(dir.path()));
}

#[test]
fn send_proof_unknown_exit_fails_closed() {
    for body in [
        "echo ok; exit 3",
        "echo 'fail replay'; exit 3",
        "kill -9 $$",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ta = stub(dir.path(), body);
        let v = send_with(dir.path(), Some(ta), PROOF);
        assert_eq!(v["proof"], UNAVAILABLE, "{body}");
    }
}

#[test]
fn send_proof_unparseable_output_fails_closed() {
    let cases = [
        "echo ok; exit 1",
        "echo 'fail replay'",
        "echo 'fail Bad-Reason'; exit 1",
        "echo 'fail abcdefghijklmnopqrstuvwxyzabcdefg'; exit 1",
        "printf 'ok\\nok\\n'",
        "echo ' ok'",
        "exit 0",
    ];
    for body in cases {
        let dir = tempfile::tempdir().unwrap();
        let ta = stub(dir.path(), body);
        let v = send_with(dir.path(), Some(ta), PROOF);
        assert_eq!(v["proof"], UNAVAILABLE, "{body}");
    }
}

#[test]
fn send_proof_not_a_string_is_malformed() {
    let dir = tempfile::tempdir().unwrap();
    let ta = stub(dir.path(), "echo ok");
    let args = r#"{"text": "hi", "sender": "codex", "proof": 5}"#;
    let v = send_with(dir.path(), Some(ta), args);
    assert_eq!(v["proof"], MALFORMED);
    assert_eq!(calls(dir.path()), "", "no verifier run");
}
