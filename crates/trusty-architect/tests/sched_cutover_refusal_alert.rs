//! #12301: a cutover or rollback that refuses and leaves no poller running
//! writes one alert.
//!
//! Why: after such a refusal nothing wakes the fleet, and the exit code and
//! `cutover.log` reach only who ran the command.
//! What: runs the real `trusty-architect-sched` over a temp root. `tmux`, `ps`
//! and the start script are stubs: no tmux server, launchd, relay or poller is
//! used, and the stub `ps` lists only the caller and what the test names.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod exec_stub;
mod factory_live_support;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use cycle_support::TestResult;
use factory_live_support::{set_mode, world};
use serde_json::Value;
use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::{Mode, read_mode};

const ITEM: &str = "local/owner-queue/items/T05.json";
/// `after` of [`stubs`] when the poller has ended: `ps` lists nothing more.
const ENDED: &str = ":";

/// A shadow root with stubs: `tmux` runs `stop`; once `stopped` exists, `ps`
/// runs `after` first. Both run in the root.
fn stubs(root: &Path, stop: &str, after: &str) -> TestResult<Layout> {
    world(root, "")?;
    set_mode(root, "shadow")?;
    fs::write(
        root.join("scripts/start-fleet-poll.sh"),
        "touch poller-started\n",
    )?;
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    exec_stub::write_executable(&bin.join("tmux"), format!("#!/bin/sh\n{stop}\n"))?;
    let ps = format!("#!/bin/sh\n[ -e stopped ] && {{ {after}; }}\necho \"$PPID own\"\n");
    exec_stub::write_executable(&bin.join("ps"), ps)?;
    Ok(Layout::new(root, root))
}

/// Runs the verb, which must fail without starting a poller: its stderr.
fn refused(root: &Path, args: &[&str]) -> TestResult<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-sched"))
        .args(args)
        .arg("--root")
        .arg(root)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()?;
    let stderr = String::from_utf8(out.stderr)?;
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(!root.join("poller-started").exists(), "{stderr}");
    assert_eq!(read_mode(&Layout::new(root, root))?, Mode::Shadow);
    Ok(stderr)
}

/// The one line of `alerts.jsonl`, in the scheduler's alert shape: its detail.
fn only_alert(l: &Layout, verb: &str) -> TestResult<String> {
    let text = fs::read_to_string(l.alerts()).map_err(|e| format!("alerts.jsonl: {e}"))?;
    assert_eq!(text.lines().count(), 1, "{text}");
    let row: Value = serde_json::from_str(&text)?;
    let detail = row["detail"].as_str().ok_or("no detail")?.to_owned();
    assert_eq!(
        row["kind"], "meta_miss",
        "the parity report skips this kind"
    );
    assert_eq!(row["fingerprint"], verb);
    assert_eq!((&row["session"], &row["pane"]), (&"".into(), &"".into()));
    assert_eq!(row["display"], format!("meta_miss: {detail}"));
    assert!(row["ts"].as_str().is_some_and(|t| t.ends_with('Z')));
    Ok(detail)
}

/// The stop fails: the alert says what is known of the poller, and claims
/// neither that it ended nor, when tmux refused, that the supervisor did.
#[test]
fn cutover_that_cannot_prove_the_stop_writes_one_alert() -> TestResult {
    const STOPPED: &str = "session tm-architect-poll is stopped, nothing restarts the poller, \
                           mode as before: run cutover or rollback again once it has ended; ";
    let cases = [
        ("touch stopped", "exit 3", STOPPED, "ps failed: exit status"),
        (
            "touch stopped",
            "echo \"4242 python3 scripts/fleet-poll.py\"",
            STOPPED,
            "the Python poller still runs (pid 4242)",
        ),
        (
            "echo no; exit 1",
            ENDED,
            "the supervisor may still run, mode as before: run the cutover again once tmux \
             answers; ",
            "tmux kill-session: no",
        ),
    ];
    for (stop, after, known, why) in cases {
        let dir = tempfile::tempdir()?;
        let l = stubs(dir.path(), stop, after)?;
        let stderr = refused(dir.path(), &["cutover", "--force"])?;
        let detail = only_alert(&l, "cutover")?;
        assert!(
            detail.starts_with(&format!("cutover refused: {known}{why}")),
            "{detail}"
        );
        assert!(!detail.contains("NO POLLER RUNS"), "not known: {detail}");
        let log = fs::read_to_string(l.cutover_log())?;
        for text in [&stderr, &log] {
            assert!(text.contains(known) && text.contains(why), "{text}");
        }
    }
    Ok(())
}

/// The store breaks at the stop, so the cues cannot be judged after it.
#[test]
fn cutover_that_cannot_judge_the_cues_writes_one_alert() -> TestResult {
    let dir = tempfile::tempdir()?;
    let stop = format!("echo not json > {ITEM}; touch stopped");
    let l = stubs(dir.path(), &stop, ENDED)?;
    let stderr = refused(dir.path(), &["cutover", "--force"])?;
    let detail = only_alert(&l, "cutover")?;
    let want = "NO POLLER RUNS: cutover stopped it, then could not judge the factory cues. \
                Repair (inbox/cutover.log), then run cutover or rollback again: ";
    assert!(detail.starts_with(want), "{detail}");
    let log = fs::read_to_string(l.cutover_log())?;
    for text in [&stderr, &log] {
        assert!(text.contains("the factory cues cannot be judged"), "{text}");
    }
    Ok(())
}

/// The send records are broken: the rollback starts nothing. It does not look
/// for a running Python poller, so the alert leaves that open.
#[test]
fn rollback_that_cannot_judge_the_cues_writes_one_alert() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = stubs(dir.path(), "exit 1", ENDED)?;
    fs::write(dir.path().join("inbox/factory-send.json"), "{broken")?;
    let stderr = refused(dir.path(), &["rollback"])?;
    let detail = only_alert(&l, "rollback")?;
    let want = "NO POLLER RUNS unless the Python one was still up: rollback could not judge the \
                factory cues, started none. Repair (inbox/cutover.log), run rollback again: ";
    assert!(detail.starts_with(want), "{detail}");
    let log = fs::read_to_string(l.cutover_log())?;
    for text in [&stderr, &log] {
        assert!(text.contains("the factory cues cannot be judged"), "{text}");
    }
    Ok(())
}

/// Neither file can be written: stderr shows both failures and the refusal.
#[test]
fn a_refusal_that_cannot_write_its_alert_says_so_on_stderr() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = stubs(dir.path(), "echo no; exit 1", ENDED)?;
    fs::create_dir_all(l.alerts())?;
    fs::create_dir_all(l.cutover_log())?;
    let stderr = refused(dir.path(), &["cutover", "--force"])?;
    for text in [
        "ERROR alert not written",
        "ERROR cutover.log not written",
        "trusty-architect-sched: the supervisor may still run",
    ] {
        assert!(stderr.contains(text), "{text}: {stderr}");
    }
    Ok(())
}
