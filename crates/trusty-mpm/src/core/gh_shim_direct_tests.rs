//! Tests for #13083's unbuffered gh child: a tty, `--watch` or failed-`mktemp`
//! call runs gh as a child the shim reaps instead of `exec`. Signals reach gh,
//! no gh is orphaned, the shim's parent sees what it saw under `exec`, and
//! exactly one call-log line is written. Fake gh, tempdirs only.

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::Duration;

use super::gh_shim_cooldown_tests::{call_logs, session};
use super::{
    SHIM_EXIT_AFTER_REAP, gone_within, holds_within, pid_written_to, spawn_past_etxtbsy,
    write_script,
};

/// The one call-log line under `root`, split on tabs.
fn only_log_line(root: &Path) -> Vec<String> {
    let logs = call_logs(root);
    assert_eq!(logs.len(), 1, "{logs:?}");
    let text = std::fs::read_to_string(&logs[0]).expect("log");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "exactly one log line: {text:?}");
    lines[0].split('\t').map(str::to_string).collect()
}

/// Spawn `<dir>/gh <args>` with every stdio on `/dev/null` and `TMPDIR` set.
fn spawn_shim(dir: &Path, args: &[&str], tmpdir: &Path) -> std::process::Child {
    let mut cmd = std::process::Command::new(dir.join("gh"));
    cmd.args(args)
        .env("TMPDIR", tmpdir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    spawn_past_etxtbsy(&mut cmd)
}

/// Wait up to [`SHIM_EXIT_AFTER_REAP`] for `shim`, KILLing it after that.
fn reap(shim: &mut std::process::Child) -> std::process::ExitStatus {
    if !holds_within(SHIM_EXIT_AFTER_REAP, || {
        shim.try_wait().expect("try_wait").is_some()
    }) {
        shim.kill().expect("KILL the shim");
    }
    shim.wait().expect("the shim is reaped")
}

/// Send `signal` to `shim`'s pid alone.
fn signal_shim(shim: &std::process::Child, signal: libc::c_int) {
    let pid = libc::pid_t::try_from(shim.id()).expect("pid fits");
    // SAFETY: plain kill(2) on the shim pid this test spawned.
    unsafe { libc::kill(pid, signal) };
}

/// 🔴 #13083 critic item 4: TERM or HUP to the shim of a `--watch` call reaches
/// a slow gh, which is gone afterwards (no orphan). The shim's parent sees it
/// die by that same signal, as it would have seen gh die under `exec`, and the
/// call is logged once with gh's wait status.
#[test]
fn a_term_or_hup_to_a_watch_call_reaps_gh_and_the_shim_dies_by_it() {
    for (signal, logged) in [(libc::SIGTERM, "143"), (libc::SIGHUP, "129")] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pid_file = tmp.path().join("gh.pid");
        let call = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
        let dir = session(tmp.path(), "a", "exit 1", &call);
        let mut shim = spawn_shim(&dir, &["pr", "checks", "9", "--watch"], tmp.path());
        let gh = pid_written_to(&pid_file);
        signal_shim(&shim, signal);
        let gh_gone = gone_within(gh, Duration::from_secs(7));
        let status = reap(&mut shim);
        assert!(gh_gone, "signal {signal}: gh pid {gh} was orphaned");
        assert_eq!(status.signal(), Some(signal), "signal {signal}: {status:?}");
        let line = only_log_line(tmp.path());
        assert_eq!(&line[1..], &["octo", "graphql", logged], "signal {signal}");
    }
}

/// 🔴 #13083 critic item 2: INT to the shim alone, with a gh that does not act
/// on INT (it starts with INT ignored, as every background child of `sh`
/// does), escalates to TERM after the grace. gh is gone, and the shim dies by
/// INT — so a calling shell loop stops, as it did under `exec`.
#[test]
fn an_int_to_a_watch_call_reaps_gh_and_the_shim_dies_by_int() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid_file = tmp.path().join("gh.pid");
    let call = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let dir = session(tmp.path(), "a", "exit 1", &call);
    let mut shim = spawn_shim(&dir, &["run", "watch", "7"], tmp.path());
    let gh = pid_written_to(&pid_file);
    signal_shim(&shim, libc::SIGINT);
    let gh_gone = gone_within(gh, Duration::from_secs(9));
    let status = reap(&mut shim);
    assert!(gh_gone, "gh pid {gh} was orphaned");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert_eq!(only_log_line(tmp.path()).len(), 4);
}

/// 🔴 #13083 critic item 3: on INT the shim sends gh nothing during its grace,
/// so a gh whose own INT handler is finishing (restoring the terminal after
/// `run watch`) is never raced by a TERM. Here gh finishes on its own just
/// after the INT and exits 0: no TERM reached it, and the shim exits 0.
#[test]
fn an_int_leaves_gh_its_grace_and_no_term_races_its_handler() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid_file = tmp.path().join("gh.pid");
    let marker = tmp.path().join("term");
    let go = tmp.path().join("go");
    let call = format!(
        "trap 'echo term >> \"{}\"; exit 143' TERM; echo $$ > '{}'; \
         while [ ! -e '{}' ]; do sleep 0.05; done; exit 0",
        marker.display(),
        pid_file.display(),
        go.display()
    );
    let dir = session(tmp.path(), "a", "exit 1", &call);
    let mut shim = spawn_shim(&dir, &["pr", "checks", "--watch"], tmp.path());
    let gh = pid_written_to(&pid_file);
    signal_shim(&shim, libc::SIGINT);
    std::fs::write(&go, "").expect("let gh finish");
    let gh_gone = gone_within(gh, Duration::from_secs(5));
    let status = reap(&mut shim);
    assert!(gh_gone, "gh pid {gh} was orphaned");
    assert!(!marker.exists(), "a TERM raced gh's own INT handling");
    assert_eq!(status.code(), Some(0), "{status:?}");
    assert_eq!(only_log_line(tmp.path())[3], "0");
}

/// 🔴 #13083 critic item 2: a gh that dies by a signal on its own, with no
/// signal sent to the shim, still makes the shim die by that signal — on the
/// `--watch` path and on the failed-`mktemp` path — as under `exec`. A fake
/// `mktemp` that fails is first on `PATH`: macOS `mktemp` falls back to the
/// system temp dir when `TMPDIR` is missing, so a bad `TMPDIR` cannot fail it.
#[test]
fn a_gh_killed_by_a_signal_makes_the_shim_die_by_the_same_signal() {
    let cases: [(&str, &[&str], bool); 2] = [
        ("watch", &["pr", "checks", "--watch"], false),
        ("failed mktemp", &["api", "user"], true),
    ];
    for (name, args, fail_mktemp) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = session(tmp.path(), "a", "exit 1", "kill -TERM $$");
        let mut cmd = std::process::Command::new(dir.join("gh"));
        cmd.args(args)
            .env("TMPDIR", tmp.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if fail_mktemp {
            let bin = tmp.path().join("failing-bin");
            write_script(&bin.join("mktemp"), "#!/bin/sh\nexit 1\n");
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            cmd.env(
                "PATH",
                crate::core::gh_session_shim::prefixed_path(bin.as_os_str(), Some(&inherited)),
            );
        }
        let mut shim = spawn_past_etxtbsy(&mut cmd);
        let status = reap(&mut shim);
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{name}: {status:?}");
        assert_eq!(only_log_line(tmp.path())[3], "143", "{name}");
    }
}
