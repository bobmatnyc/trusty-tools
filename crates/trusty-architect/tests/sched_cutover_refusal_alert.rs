//! #12301, #13844: a cutover or rollback that fails and may leave no poller
//! running writes one alert.
//!
//! Why: after such a refusal nothing wakes the fleet, and the exit code and
//! `cutover.log` reach only who ran the command.
//! What: runs the real `trusty-architect-sched` over a temp root. `tmux`, `ps`
//! and the start script are stubs: no tmux server, launchd, relay or poller is
//! used, and the stub `ps` lists only the caller and what the test names. The
//! held poll lock is tested in process, with a short wait.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod exec_stub;
mod factory_live_support;
mod sched_support;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use cycle_support::TestResult;
use factory_live_support::{set_mode, world};
use serde_json::Value;
use trusty_architect::SystemClock;
use trusty_architect::poller::PollLock;
use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::{Mode, Ops, read_mode, rollback_within};

const START: &str = "scripts/start-fleet-poll.sh";
const ITEM: &str = "local/owner-queue/items/T05.json";
/// `after` of [`stubs`] when the poller has ended: `ps` lists nothing more.
const ENDED: &str = ":";

/// A shadow root with stubs: `tmux` runs `stop`; once `stopped` exists, `ps`
/// runs `after` first. Both run in the root.
fn stubs(root: &Path, stop: &str, after: &str) -> TestResult<Layout> {
    world(root, "")?;
    set_mode(root, "shadow")?;
    fs::write(root.join(START), "touch poller-started\n")?;
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    exec_stub::write_executable(&bin.join("tmux"), format!("#!/bin/sh\n{stop}\n"))?;
    let ps = format!("#!/bin/sh\n[ -e stopped ] && {{ {after}; }}\necho \"$PPID own\"\n");
    exec_stub::write_executable(&bin.join("ps"), ps)?;
    let l = Layout::new(root, root);
    sched_support::put_default_registry(root)?;
    Ok(l)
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
    let print = row["fingerprint"].as_str().ok_or("no fingerprint")?;
    assert!(print.starts_with(&format!("{verb}-")), "{print}");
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
        // #13844: the rollback does not look for a Python poller.
        let open = "; unless a Python poller is still up, nothing wakes the fleet until";
        assert!(text.contains(open), "{text}");
    }
    Ok(())
}

/// #13844: the cutover refuses after the stop and the restart fails as well:
/// one alert for both, whatever the refusal was.
#[test]
fn cutover_that_cannot_restart_the_supervisor_writes_one_alert() -> TestResult {
    // `ps` proves the stop once, then fails: the relays cannot be read.
    let unread = "[ -e seen ] && exit 3; touch seen";
    let no_marker = "touch stopped; mkdir -p local/meta/cutover.json.tmp";
    for (stop, after, why) in [
        (no_marker, ENDED, "marker not written"),
        ("touch stopped", unread, "cannot tell whether a Python"),
    ] {
        let dir = tempfile::tempdir()?;
        let l = stubs(dir.path(), stop, after)?;
        fs::write(dir.path().join(START), "echo no tmux; exit 1\n")?;
        let stderr = refused(dir.path(), &["cutover", "--force"])?;
        let detail = only_alert(&l, "cutover")?;
        let want = "NO POLLER IS KNOWN TO RUN: cutover stopped it, then refused, and the restart \
                    failed. Repair (inbox/cutover.log), then run rollback: start-fleet-poll.sh";
        assert!(detail.starts_with(want), "{detail}");
        let log = fs::read_to_string(l.cutover_log())?;
        assert_eq!(log.lines().count(), 1, "{log}");
        let restart = "; supervisor restart: start-fleet-poll.sh failed: no tmux";
        for text in [&stderr, &log] {
            assert!(text.contains(why) && text.contains(restart), "{text}");
        }
    }
    Ok(())
}

/// #13844: the start script fails. Two such refusals, also within one second,
/// have two fingerprints, so a reader that de-duplicates keeps both.
#[test]
fn rollback_whose_start_script_fails_writes_one_alert_each_time() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = stubs(dir.path(), "exit 1", ENDED)?;
    fs::write(dir.path().join(START), "echo no tmux; exit 1\n")?;
    let stderr = refused(dir.path(), &["rollback"])?;
    let detail = only_alert(&l, "rollback")?;
    let want = "NO POLLER IS KNOWN TO RUN: mode is shadow and the start script of the rollback \
                failed. Repair (inbox/cutover.log), then run rollback again: ";
    assert!(detail.starts_with(want), "{detail}");
    let log = fs::read_to_string(l.cutover_log())?;
    for text in [&stderr, &log] {
        let why = "mode is shadow but the supervisor did not start: start-fleet-poll.sh failed";
        assert!(text.contains(why), "{text}");
    }
    refused(dir.path(), &["rollback"])?;
    let text = fs::read_to_string(l.alerts())?;
    let rows: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(rows.len(), 2, "{text}");
    assert_ne!(rows[0]["fingerprint"], rows[1]["fingerprint"], "{text}");
    Ok(())
}

/// A rollback without the lock must touch no supervisor.
struct NoOps;

impl Ops for NoOps {
    fn stop_supervisor(&self) -> Result<String, String> {
        Err("stop called".into())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        Err("start called".into())
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Err("relays read".into())
    }
}

/// #13844: no poll lock, because another poller holds it (in process, with a
/// short wait) or because it cannot be opened (the command, for its exit).
/// No text claims that nothing polls: a Python poller or the holder may.
#[test]
fn rollback_that_gets_no_poll_lock_writes_one_alert() -> TestResult {
    for held in [true, false] {
        let dir = tempfile::tempdir()?;
        let l = stubs(dir.path(), "exit 1", ENDED)?;
        let err = if held {
            let _lock = PollLock::acquire(&l.poll_lock())?;
            let got = rollback_within(
                &l,
                &NoOps,
                1_796_025_600,
                Duration::from_millis(200),
                &SystemClock,
            );
            assert_eq!(read_mode(&l)?, Mode::Shadow);
            got.err().ok_or("a held lock must fail")?.to_string()
        } else {
            fs::create_dir_all(l.poll_lock())?;
            refused(dir.path(), &["rollback"])?
        };
        let detail = only_alert(&l, "rollback")?;
        let want = "NO POLLER RUNS unless the Python one or the poll lock's holder does: rollback \
                    got no lock, started none. Repair (inbox/cutover.log), run rollback again: ";
        assert!(detail.starts_with(want), "{detail}");
        let log = fs::read_to_string(l.cutover_log())?;
        for text in [&err, &log] {
            assert!(text.contains("supervisor not started: no poll lock"));
            let open = "; unless a Python poller is still up or the lock's holder polls, nothing";
            assert!(text.contains(open), "{text}");
        }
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
