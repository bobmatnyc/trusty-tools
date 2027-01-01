//! #12301 wire-3f: the live factory step: what it sends, and when it sends
//! nothing.
//!
//! Why: this is the one poller step that types into a PM's pane; a read that
//! fails must end in no send, and an unconfirmed cue must not go out twice.
//! What: the step over a tempdir root with a fake relay and a scripted tmux.
//! No real relay, tmux server or store is used.
//! Test: this file.

mod cycle_support;
mod factory_live_support;
mod sched_support;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cycle_support::{TestResult, config_at};
use factory_live_support::{NOW, json_at, put_item, set_mode, step, step_with, tmux, world};
use serde_json::json;
use trusty_architect::ScriptedTmux;
use trusty_architect::poller::Config;
use trusty_architect::poller::steps::ledger_cycle::ledger_step;
use trusty_architect::poller::steps::ledger_factory_live::{RELAY_TIMEOUT, read_answer};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::sched::cli::{Deps, execute};
use trusty_architect::sched::{Engine, Layout, SystemRunner, state::SchedState};
use trusty_architect::tasks::track::factory_send::Relayed;

type Answer = io::Result<ChildOutput>;

/// Records each relay run and answers it; `sent` once the queue is empty.
#[derive(Default)]
struct Relay {
    answers: RefCell<VecDeque<Answer>>,
    calls: RefCell<Vec<(Vec<String>, PathBuf, Duration)>>,
    /// Every other child the code started.
    other: RefCell<Vec<Vec<String>>>,
}

impl Relay {
    fn answering(answers: impl IntoIterator<Item = Answer>) -> Self {
        let r = Self::default();
        r.answers.borrow_mut().extend(answers);
        r
    }

    fn sends(&self) -> usize {
        self.calls.borrow().len()
    }
}

impl Subprocess for Relay {
    fn spawn_detached(&self, argv: &[String], _: Option<&Path>) -> io::Result<u32> {
        self.other.borrow_mut().push(argv.to_vec());
        Ok(1)
    }
    fn output(&self, argv: &[String], _: Duration) -> Answer {
        self.other.borrow_mut().push(argv.to_vec());
        out(Some(0), "", "")
    }
    fn output_in(&self, argv: &[String], cwd: &Path, timeout: Duration) -> Answer {
        let call = (argv.to_vec(), cwd.to_path_buf(), timeout);
        self.calls.borrow_mut().push(call);
        let next = self.answers.borrow_mut().pop_front();
        next.unwrap_or_else(|| out(Some(0), &format!("{} sent 08:00:01Z\n", argv[2]), ""))
    }
}

fn out(code: Option<i32>, stdout: &str, stderr: &str) -> Answer {
    Ok(ChildOutput {
        code,
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
    })
}

/// The store item as its data (`version` included).
const ITEM: &str = "local/owner-queue/items/T05.json";

/// The script's argv, cwd and bound; the store updated; the record and the
/// stamp written; no key from Rust itself.
#[test]
fn factory_live_sends_a_due_cue_with_the_scripts_argv() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, "")?;
    let (relay, tmux) = (Relay::default(), tmux());
    let got = step(root, &relay, &tmux, NOW)?;
    assert_eq!(got.kinds(), ["factory_overdue"], "{got:?}");
    assert!(got.logged("factory auto-send pm-beta: sent"), "{got:?}");
    assert!(!got.failed, "{got:?}");
    let calls = relay.calls.borrow();
    assert_eq!(calls.len(), 1);
    let (argv, cwd, timeout) = &calls[0];
    let script = root.join("scripts/relay.sh").to_string_lossy().into_owned();
    assert_eq!(argv[..3], ["bash".to_owned(), script, "pm-beta".to_owned()]);
    assert_eq!(argv.len(), 4, "no flag: {argv:?}");
    assert!(
        argv[3].contains(" Architect 08:00Z] Architect answer: factory run due"),
        "{argv:?}"
    );
    assert_eq!((cwd.as_path(), *timeout), (root, RELAY_TIMEOUT));
    assert!(tmux.sends().is_empty(), "Rust types no key");
    assert_eq!(json_at(root, ITEM)?["version"], 2, "the check was applied");
    assert_eq!(
        json_at(root, "inbox/factory-check.json")?,
        json!({"ts": NOW, "overdue": ["pm-beta"], "sends": {"pm-beta": "sent"}})
    );
    let rec = &json_at(root, "inbox/factory-send.json")?["pm-beta"];
    assert_eq!((&rec["status"], &rec["sends"]), (&json!("sent"), &json!(1)));
    Ok(())
}

/// A `done` report moves the due time through the store; no cue goes out.
#[test]
fn factory_live_applies_a_reported_run_and_sends_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, "")?;
    let msg = json!({"ts": "2026-11-30T07:00:00Z", "kind": "done", "session": "pm-beta",
        "text": "factory run: 3 issues closed"});
    fs::write(root.join("inbox/pm-messages.jsonl"), format!("{msg}\n"))?;
    let relay = Relay::default();
    let got = step(root, &relay, &tmux(), NOW)?;
    assert!(got.alerts.is_empty() && !got.failed, "{got:?}");
    assert_eq!(relay.sends(), 0);
    let item = json_at(root, ITEM)?;
    assert_eq!(
        item["factory"]["next_due"], "2026-12-01T07:00:00Z",
        "{item}"
    );
    Ok(())
}

/// #12301 ruling G: only a whole-output `SKIP` with exit 1 or `BUSY` with exit
/// 4 proves nothing was typed; only `sent` with exit 0 is sent.
#[test]
fn relay_answers_are_read_fail_closed() {
    let cases = [
        (Some(0), "pm-beta sent 08:00:01Z\n", Relayed::Sent),
        (Some(1), "pm-beta SKIP box=typed\n", Relayed::Refused),
        (Some(4), "pm-beta BUSY turn running\n", Relayed::Refused),
        (Some(1), "pm-beta sent 08:00:01Z\n", Relayed::Unknown),
        (None, "pm-beta sent 08:00:01Z\n", Relayed::Unknown),
        (Some(0), "pm-betas sent 08:00:01Z\n", Relayed::Unknown),
        (Some(0), "pm-beta SKIP box=typed\n", Relayed::Unknown),
        (Some(1), "pm-beta BUSY turn running\n", Relayed::Unknown),
        (Some(4), "pm-beta SKIP box=typed\n", Relayed::Unknown),
        (Some(1), "typed\npm-beta SKIP box=typed\n", Relayed::Unknown),
        (Some(1), "pm-beta NOT-OURS box text\n", Relayed::Unknown),
        (Some(1), "pm-beta FAILED Enter\n", Relayed::Unknown),
        (Some(2), "pm-beta NO-MARKER\n", Relayed::Unknown),
        (Some(0), "", Relayed::Unknown),
    ];
    for (code, stdout, want) in cases {
        let child = ChildOutput {
            code,
            stdout: stdout.to_owned(),
            stderr: String::new(),
        };
        assert_eq!(read_answer("pm-beta", &child).0, want, "{code:?} {stdout}");
    }
}

/// A refused cue is tried once more after an hour; then one maxed alert.
#[test]
fn factory_live_retries_a_refusal_once_then_stops() -> TestResult {
    for (code, line) in [(1, "pm-beta SKIP box=typed\n"), (4, "pm-beta BUSY turn\n")] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        let relay = Relay::answering([out(Some(code), line, ""), out(Some(code), line, "")]);
        let first = step(root, &relay, &tmux(), NOW)?;
        assert!(
            first.logged("factory auto-send pm-beta: refused"),
            "{first:?}"
        );
        step(root, &relay, &tmux(), NOW + 3000.0)?;
        assert_eq!(relay.sends(), 1, "not before 3600 s");
        step(root, &relay, &tmux(), NOW + 3600.0)?;
        let last = step(root, &relay, &tmux(), NOW + 7300.0)?;
        let maxed: Vec<_> = last
            .alerts
            .iter()
            .filter(|a| a.0 == "factory_send_maxed")
            .collect();
        assert_eq!(maxed.len(), 1, "{last:?}");
        assert_eq!(maxed[0].1, "pm-beta@20787.0", "Python's fingerprint");
        step(root, &relay, &tmux(), NOW + 90_000.0)?;
        assert_eq!(relay.sends(), 2, "at most two sends");
    }
    Ok(())
}

/// #12301 rulings A and D: an answer that does not prove either way is one
/// alert naming the pane, no key (no C-u), and no second send.
#[test]
fn factory_live_unconfirmed_send_alerts_once_and_types_no_key() -> TestResult {
    let cases: [(Answer, &str); 4] = [
        (out(Some(1), "pm-beta NOT-OURS box text\n", ""), "NOT-OURS"),
        (out(Some(1), "pm-beta FAILED Enter\n", ""), "FAILED Enter"),
        (
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out after 60 seconds",
            )),
            "timed out",
        ),
        (out(None, "", "killed"), "killed"),
    ];
    for (answer, why) in cases {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        let (relay, tmux) = (Relay::answering([answer]), tmux());
        let got = step(root, &relay, &tmux, NOW)?;
        let alerts: Vec<_> = got
            .alerts
            .iter()
            .filter(|a| a.0 == "factory_send_unknown")
            .collect();
        assert_eq!(alerts.len(), 1, "{got:?}");
        let detail = &alerts[0].2;
        for text in [why, "pane =pm-beta:", "text may be left in the input box"] {
            assert!(detail.contains(text), "{text}: {detail}");
        }
        for later in [60.0, 3700.0, 90_000.0] {
            let next = step(root, &relay, &tmux, NOW + later)?;
            assert!(!next.kinds().contains(&"factory_send_unknown"), "{next:?}");
            assert!(!next.kinds().contains(&"factory_send_maxed"), "{next:?}");
        }
        assert_eq!(relay.sends(), 1, "{why}: never sent again");
        assert!(tmux.sends().is_empty(), "{why}: no key");
        assert!(relay.other.borrow().is_empty(), "{why}: no other child");
    }
    Ok(())
}

/// Breaks one read of the world.
type Break = fn(&Path) -> TestResult;

/// Every read the send rests on, broken: no send, and the failure is a
/// failed step unless the value itself says "hold".
#[test]
fn factory_live_failed_reads_send_nothing() -> TestResult {
    let cases: [(&str, Break, Option<&str>); 14] = [
        (
            "marker absent",
            |r| Ok(fs::remove_file(Layout::new(r, r).cutover())?),
            Some("mode is shadow"),
        ),
        (
            "marker shadow",
            |r| set_mode(r, "shadow"),
            Some("mode is shadow"),
        ),
        (
            "marker broken",
            |r| Ok(fs::write(Layout::new(r, r).cutover(), "{broken")?),
            Some("mode is not readable"),
        ),
        (
            "marker unknown",
            |r| set_mode(r, "both"),
            Some("mode is not readable"),
        ),
        (
            "state absent",
            |r| Ok(fs::remove_file(r.join("inbox/poll-state.json"))?),
            None,
        ),
        (
            "band absent",
            |r| Ok(fs::write(r.join("inbox/poll-state.json"), "{}")?),
            None,
        ),
        (
            "band closed",
            |r| {
                let held = r#"{"band": "hold"}"#;
                Ok(fs::write(r.join("inbox/poll-state.json"), held)?)
            },
            None,
        ),
        (
            "state broken",
            |r| Ok(fs::write(r.join("inbox/poll-state.json"), "{broken")?),
            Some("factory auto-send ERROR"),
        ),
        (
            "send state broken",
            |r| Ok(fs::write(r.join("inbox/factory-send.json"), "[]")?),
            Some("factory auto-send ERROR"),
        ),
        (
            "messages unreadable",
            |r| Ok(fs::create_dir(r.join("inbox/pm-messages.jsonl"))?),
            Some("factory tasks ERROR"),
        ),
        (
            "store broken",
            |r| Ok(fs::write(r.join(ITEM), "not json")?),
            Some("factory tasks ERROR"),
        ),
        (
            "config broken",
            |r| Ok(fs::write(r.join("local/architect.json"), "{broken")?),
            Some("factory tasks ERROR ConfigError"),
        ),
        (
            "no relay script",
            |r| Ok(fs::remove_file(r.join("scripts/relay.sh"))?),
            Some("relay.sh is missing"),
        ),
        (
            "actions dir taken",
            |r| Ok(fs::write(r.join("inbox/factory-actions"), "")?),
            Some("factory auto-send ERROR"),
        ),
    ];
    for (name, break_it, want) in cases {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        break_it(root)?;
        let (relay, tmux) = (Relay::default(), tmux());
        let got = step(root, &relay, &tmux, NOW)?;
        assert_eq!(relay.sends(), 0, "{name}: {got:?}");
        assert!(tmux.sends().is_empty(), "{name}");
        assert_eq!(got.failed, want.is_some(), "{name}: {got:?}");
        assert!(want.is_none_or(|w| got.logged(w)), "{name}: {got:?}");
    }
    Ok(())
}

/// The tmux reads: the Python poller's session under either name, an
/// unanswered listing, a busy or unreadable pane.
#[test]
fn factory_live_tmux_reads_gate_the_send() -> TestResult {
    let idle = factory_live_support::idle_screen();
    let typed = idle.replace("❯\u{a0}", "❯ a draft");
    let running = idle.replace("⏺ The run is done.", "✻ Working… (3s)");
    let sessions = |s: &str| {
        ScriptedTmux::new()
            .fallback("capture-pane", &idle)
            .fallback("list-sessions", s)
    };
    let pane = |cap: &str| {
        ScriptedTmux::new()
            .fallback("capture-pane", cap)
            .fallback("list-sessions", "pm-beta\n")
    };
    let cases: [(&str, ScriptedTmux, Option<&str>); 6] = [
        (
            "the script's session",
            sessions("pm-beta\ntm-architect-poll\n"),
            Some("session tm-architect-poll is running"),
        ),
        (
            "the configured session",
            sessions("pm-beta\nmy-poll\n"),
            Some("session my-poll is running"),
        ),
        (
            "no listing",
            ScriptedTmux::new().fallback("capture-pane", &idle),
            Some("tmux sessions are not readable"),
        ),
        (
            "no capture",
            ScriptedTmux::new().fallback("list-sessions", "pm-beta\n"),
            Some("factory idle probe pm-beta ERROR"),
        ),
        ("typed text", pane(&typed), None),
        ("a running turn", pane(&running), None),
    ];
    for (name, tmux, want) in cases {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        let mut cfg: Config = config_at(root, &[])?;
        cfg.poll_session = "my-poll".to_owned();
        let relay = Relay::default();
        let got = step_with(root, &cfg, &relay, &tmux, &[], NOW)?;
        assert_eq!(relay.sends(), 0, "{name}: {got:?}");
        assert_eq!(got.failed, want.is_some(), "{name}: {got:?}");
        assert!(want.is_none_or(|w| got.logged(w)), "{name}: {got:?}");
    }
    Ok(())
}

/// #13643: the idle probe of a dotted session reads `=<s>:`, so tmux 3.7 does
/// not take `=pm-x.y` for pane `y` of `pm-x`; the relay gets the plain name.
#[test]
fn factory_live_targets_a_dotted_session_exactly_13643() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, "")?;
    put_item(root, "T05", "pm-x.y")?;
    let (relay, tmux) = (Relay::default(), tmux());
    let got = step(root, &relay, &tmux, NOW)?;
    let calls = tmux.calls();
    let probes: Vec<&Vec<String>> = calls.iter().filter(|c| c[0] == "capture-pane").collect();
    assert_eq!(
        probes,
        [&["capture-pane", "-t", "=pm-x.y:", "-p", "-e"]],
        "{got:?}"
    );
    let sent = relay.calls.borrow();
    let names: Vec<&str> = sent.iter().map(|(argv, ..)| argv[2].as_str()).collect();
    assert_eq!(names, ["pm-x.y"], "{got:?}");
    Ok(())
}

/// An inbox a rollback's lock does not cover sends nothing.
#[test]
fn factory_live_refuses_an_inbox_outside_the_root() -> TestResult {
    let (dir, other) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let root = dir.path();
    world(root, "")?;
    let mut cfg: Config = config_at(root, &[])?;
    cfg.inbox = other.path().to_path_buf();
    fs::write(cfg.state(), r#"{"band": "open"}"#)?;
    let relay = Relay::default();
    let got = step_with(root, &cfg, &relay, &tmux(), &[], NOW)?;
    assert_eq!(relay.sends(), 0);
    assert!(got.logged("a rollback cannot wait"), "{got:?}");
    Ok(())
}

/// #12301 ruling I: `FACTORY_AUTOSEND` reaches the live poll job and no other
/// name does; that environment stops the cue, while the check still runs.
#[test]
fn poll_job_passes_factory_autosend() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, "")?;
    let runner = sched_support::FakeRunner::new();
    let clock = trusty_architect::FakeClock::new(sched_support::T0 as f64);
    let env = [("FACTORY_AUTOSEND", "off"), ("SECRET_TOKEN", "nope")]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec();
    // A registry must hold a job; this one is not due at the first tick.
    let job = sched_support::script("job1", "1h", "");
    let mut e = Engine::new(
        Layout::new(root, root),
        &clock,
        runner.clone(),
        env,
        sched_support::reg_with(&job, r#""poll":{"every_s":60}"#),
        SchedState::default(),
        root.join("scratch"),
    );
    assert_eq!(sched_support::tick_and_wait(&mut e).0, ["poll"]);
    let spec = runner.last();
    assert!(spec.argv.contains(&"--once".to_owned()), "{:?}", spec.argv);
    assert!(spec.env.iter().all(|(k, _)| k != "SECRET_TOKEN"));
    let vars: Vec<(&str, &str)> = spec
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let relay = Relay::default();
    let cfg = config_at(root, &[])?;
    let got = step_with(root, &cfg, &relay, &tmux(), &vars, NOW)?;
    assert_eq!(relay.sends(), 0, "{got:?}");
    assert_eq!(got.kinds(), ["factory_overdue"]);
    let stamp = json_at(root, "inbox/factory-check.json")?;
    assert_eq!(stamp["sends"], json!({}));
    let on = step(root, &relay, &tmux(), NOW)?;
    assert_eq!(relay.sends(), 1, "without it the cue goes out: {on:?}");
    Ok(())
}

/// The `EnvironmentVariables` of a rendered plist.
fn plist_env(xml: &str) -> TestResult<Vec<(String, String)>> {
    let (_, rest) = xml
        .split_once("<key>EnvironmentVariables</key>")
        .ok_or("no environment")?;
    let dict = rest.split("</dict>").next().unwrap_or_default();
    dict.split("<key>")
        .skip(1)
        .map(|pair| {
            let (key, value) = pair.split_once("</key>").ok_or("no key end")?;
            let value = value.trim();
            let value = value.strip_prefix("<string>").ok_or("no string")?;
            let value = value.strip_suffix("</string>").ok_or("no string end")?;
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect()
}

/// #12301 gap 3: the operator's `FACTORY_AUTOSEND` at `plist` time decides
/// the poll step. The plist's environment is the scheduler's only one; the
/// real runner starts the poll job, a stub that writes down its environment,
/// and the step runs over exactly that.
#[test]
fn factory_autosend_travels_from_the_plist_to_the_poll_step() -> TestResult {
    for (shell, want) in [(Some("off"), 0), (Some("on"), 1), (None, 1)] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        let clock = trusty_architect::FakeClock::new(sched_support::T0 as f64);
        let mut env = vec![("SECRET_TOKEN".to_owned(), "nope".to_owned())];
        env.extend(shell.map(|v| ("FACTORY_AUTOSEND".to_owned(), v.to_owned())));
        let deps = Deps {
            clock: &clock,
            runner: sched_support::FakeRunner::new(),
            ops: None,
            env,
            home: root.to_owned(),
            cwd: root.to_owned(),
            scratch: root.join("scratch"),
            core_activity: None,
        };
        let argv = ["plist", "--root", &root.to_string_lossy()].map(str::to_owned);
        let daemon_env = plist_env(&execute(&argv, &deps)?.stdout)?;
        assert!(daemon_env.iter().all(|(k, _)| k != "SECRET_TOKEN"));

        let poll =
            r#""poll":{"every_s":60,"live_argv":["/bin/sh","-c","/usr/bin/env > poll-env"]}"#;
        let mut e = Engine::new(
            Layout::new(root, root),
            &clock,
            std::sync::Arc::new(SystemRunner),
            daemon_env,
            sched_support::reg_with(&sched_support::script("job1", "1h", ""), poll),
            SchedState::default(),
            root.join("scratch"),
        );
        assert_eq!(sched_support::tick_and_wait(&mut e).0, ["poll"]);
        let seen = fs::read_to_string(root.join("poll-env"))?;
        let vars: Vec<(&str, &str)> = seen.lines().filter_map(|l| l.split_once('=')).collect();
        let got = vars.iter().find(|(k, _)| *k == "FACTORY_AUTOSEND");
        assert_eq!(got.map(|(_, v)| *v), shell, "the poll job's environment");

        let relay = Relay::default();
        let cfg = config_at(root, &[])?;
        let ran = step_with(root, &cfg, &relay, &tmux(), &vars, NOW)?;
        assert_eq!(relay.sends(), want, "{shell:?}: {ran:?}");
        assert_eq!(ran.kinds(), ["factory_overdue"], "{shell:?}: the check ran");
    }
    Ok(())
}

/// #12301 gap 1: a run reported under a configured alias is the session's
/// run, so no cue goes out; without the alias the same message is nobody's.
#[test]
fn factory_live_counts_a_run_reported_under_a_configured_alias() -> TestResult {
    let alias = r#"{"factory_sender_aliases": {"pm-beta": ["pm-beta-old"]}}"#;
    let other = r#"{"factory_sender_aliases": {"pm-gamma": ["pm-beta-old"]}}"#;
    for (rig, want) in [(Some(alias), 0), (Some(other), 1), (None, 1)] {
        for (key, name) in [("session", "mcp:pm-beta-old"), ("sender", "pm-beta-old")] {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            world(root, "")?;
            if let Some(text) = rig {
                fs::write(root.join("local/rig.json"), text)?;
            }
            let msg = json!({"ts": "2026-11-30T07:00:00Z", "kind": "done", key: name,
                "text": "factory run: 3 issues closed"});
            fs::write(root.join("inbox/pm-messages.jsonl"), format!("{msg}\n"))?;
            let relay = Relay::default();
            let got = step(root, &relay, &tmux(), NOW)?;
            assert_eq!(relay.sends(), want, "{rig:?} {key}: {got:?}");
            assert!(!got.failed, "{got:?}");
            let due = match want {
                0 => "2026-12-01T07:00:00Z",
                _ => "2026-11-29T10:00:00Z",
            };
            assert_eq!(json_at(root, ITEM)?["factory"]["next_due"], due, "{rig:?}");
        }
    }
    Ok(())
}

/// #12301 gap 4: three due cues go out over three cycles, one relay each,
/// whatever the first relay answers. A waiting cue gets no record, so it has
/// both its sends left.
#[test]
fn factory_live_starts_one_relay_per_cycle_and_keeps_the_other_cues() -> TestResult {
    for first in ["pm-beta sent 08:00:01Z\n", "pm-beta NOT-OURS box text\n"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        put_item(root, "T06", "pm-gamma")?;
        put_item(root, "T07", "pm-delta")?;
        let relay = Relay::answering([out(Some(0), first, "")]);
        let order = ["pm-beta", "pm-gamma", "pm-delta"];
        for (n, name) in order.iter().enumerate() {
            let got = step(root, &relay, &tmux(), NOW + 60.0 * n as f64)?;
            let sent: Vec<String> = relay
                .calls
                .borrow()
                .iter()
                .map(|c| c.0[2].clone())
                .collect();
            assert_eq!(sent, order[..=n], "cycle {n}: {got:?}");
            assert!(!got.failed, "{got:?}");
            let sends = json_at(root, "inbox/factory-check.json")?["sends"].clone();
            let state = json_at(root, "inbox/factory-send.json")?;
            if n > 0 {
                assert_eq!(sends[*name], "sent", "{sends}");
                assert_eq!(state[*name]["sends"], 1, "{state}");
            }
            for waiting in &order[n + 1..] {
                assert_eq!(sends[*waiting], "later", "{sends}");
                assert!(state.get(*waiting).is_none(), "not used up: {state}");
            }
        }
    }
    Ok(())
}

/// One live `ledger_step` sends the cue through the Rust step and starts no
/// ledger script; a shadow one sends nothing though the mode is live.
#[test]
fn live_cycle_runs_the_factory_step_in_rust() -> TestResult {
    for shadow in [false, true] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        fs::write(root.join("scripts/fleet-poll-ledger.py"), "")?;
        let mut cfg: Config = config_at(root, &[])?;
        cfg.shadow = shadow;
        cfg.dry_run_state = shadow.then(|| root.join("inbox/own-state.json"));
        let (relay, tmux) = (Relay::default(), tmux());
        let steps = ScriptSteps::new(&relay, &cfg);
        let run = ledger_step(&steps, &cfg, NOW, &tmux);
        assert_eq!(relay.sends(), usize::from(!shadow), "{:?}", run.log);
        let overdue = run.alerts.iter().filter(|a| a.kind == "factory_overdue");
        assert_eq!(overdue.count(), 1, "shadow {shadow}: {:?}", run.alerts);
        assert!(relay.other.borrow().is_empty(), "no Python child");
        assert!(tmux.sends().is_empty());
    }
    Ok(())
}

/// #12301: only `on` (or no value) sends. `off` holds; any other value holds
/// and fails the step, so a person sees it. Case and outer spaces are ignored.
#[test]
fn factory_autosend_holds_on_every_value_but_on() -> TestResult {
    for (value, sends, problem) in [
        (None, 1, false),
        (Some("on"), 1, false),
        (Some(" On\t"), 1, false),
        (Some("off"), 0, false),
        (Some("OFF"), 0, false),
        (Some("off "), 0, false),
        (Some("0"), 0, true),
        (Some("1"), 0, true),
        (Some("false"), 0, true),
        (Some("o ff"), 0, true),
        (Some(""), 0, true),
    ] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        world(root, "")?;
        let vars: Vec<(&str, &str)> = value.map(|v| ("FACTORY_AUTOSEND", v)).into_iter().collect();
        let relay = Relay::default();
        let cfg = config_at(root, &[])?;
        let got = step_with(root, &cfg, &relay, &tmux(), &vars, NOW)?;
        assert_eq!(relay.sends(), sends, "{value:?}: {got:?}");
        assert_eq!(got.failed, problem, "{value:?}: {got:?}");
        let told = got.logged("ERROR FACTORY_AUTOSEND is ");
        assert_eq!(told, problem, "{value:?}: {got:?}");
        assert_eq!(got.kinds(), ["factory_overdue"], "{value:?}: the check ran");
    }
    Ok(())
}

/// Sends the cue and then makes every later write of the send state fail.
struct BlocksTheSave<'a> {
    relay: Relay,
    blocker: &'a Path,
}

impl Subprocess for BlocksTheSave<'_> {
    fn spawn_detached(&self, argv: &[String], cwd: Option<&Path>) -> io::Result<u32> {
        self.relay.spawn_detached(argv, cwd)
    }
    fn output(&self, argv: &[String], timeout: Duration) -> Answer {
        self.relay.output(argv, timeout)
    }
    fn output_in(&self, argv: &[String], cwd: &Path, timeout: Duration) -> Answer {
        fs::create_dir(self.blocker)?;
        self.relay.output_in(argv, cwd, timeout)
    }
}

/// #12301: the save after the relay fails, so the record stays `sending`
/// though the cue went out. The step fails at once; the next pass reports the
/// cue as unknown, once, and never sends it again.
#[test]
fn factory_live_a_failed_save_after_the_relay_is_unknown_and_not_sent_again() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    world(root, "")?;
    let blocker = root.join("inbox/factory-send.json.tmp");
    let relay = BlocksTheSave {
        relay: Relay::default(),
        blocker: &blocker,
    };
    let first = step(root, &relay, &tmux(), NOW)?;
    assert_eq!(relay.relay.sends(), 1);
    assert!(
        first.failed && first.logged("factory auto-send ERROR"),
        "{first:?}"
    );
    let rec = json_at(root, "inbox/factory-send.json")?["pm-beta"].clone();
    assert_eq!(
        (&rec["status"], &rec["sends"]),
        (&json!("sending"), &json!(2))
    );
    fs::remove_dir(&blocker)?;
    let unknown = |s: &factory_live_support::Step| {
        s.kinds()
            .iter()
            .filter(|k| **k == "factory_send_unknown")
            .count()
    };
    let next = step(root, &relay.relay, &tmux(), NOW + 60.0)?;
    assert!(
        next.logged("factory auto-send pm-beta: unknown_alert"),
        "{next:?}"
    );
    assert_eq!(unknown(&next), 1, "{next:?}");
    for later in [120.0, 3700.0, 90_000.0] {
        let got = step(root, &relay.relay, &tmux(), NOW + later)?;
        assert_eq!(unknown(&got), 0, "{got:?}");
    }
    assert_eq!(relay.relay.sends(), 1, "never sent again");
    Ok(())
}
