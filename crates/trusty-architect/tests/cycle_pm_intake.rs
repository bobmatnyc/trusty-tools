//! #12301 wire-2: the PM intake's `triage.jsonl` write inside a whole poll
//! cycle, and its error arm.
//!
//! Only API that predates wire-2 is used, so this file builds at 246a940335
//! and its live tests fail there: that cycle wrote no `triage.jsonl` and
//! advanced `pm_offset` whatever became of the held messages. Every file
//! lives in a tempdir; tmux is scripted.

mod cycle_support;

use std::fs;

use cycle_support::{Env, QuietHost, TestResult, fleet};
use trusty_architect::FakeClock;
use trusty_architect::poller::{CycleSummary, load_state};

const NOW: f64 = 1_800_000_000.0;
/// Held: an `ack` wakes no one.
const ACK: &str =
    r#"{"ts": "2027-01-15T08:00:00Z", "session": "tm-alpha", "kind": "ack", "text": "got it"}"#;
/// Wakes: a decision.
const DECISION: &str = r#"{"ts": "2027-01-15T08:00:01Z", "session": "tm-alpha", "kind": "decision", "text": "merge?"}"#;

/// An Architect root whose queue holds [`ACK`] then [`DECISION`].
fn env_with_queue() -> TestResult<Env> {
    let env = Env::new(&[])?;
    fs::write(
        env.config.inbox.join("pm-messages.jsonl"),
        format!("{ACK}\n{DECISION}\n"),
    )?;
    Ok(env)
}

/// One live cycle at `now` over one shell pane (an `exited` alert).
fn live_cycle(env: &Env, now: f64) -> TestResult<CycleSummary> {
    let tmux = fleet(&[("tm-a", "%1", "zsh")], "");
    let clock = FakeClock::new(now);
    Ok(env.runner(&tmux, &clock, &QuietHost).run_single("60")?)
}

fn kinds(summary: &CycleSummary) -> Vec<&str> {
    summary.new.iter().map(|a| a.kind.as_str()).collect()
}

/// The saved state's `other` value at `key`.
fn saved(env: &Env, key: &str) -> Option<serde_json::Value> {
    let (state, err) = load_state(&env.state_path());
    assert!(err.is_none(), "{err:?}");
    state.other.get(key).cloned()
}

/// A live cycle appends the held `ack`, in `pm_intake.poll_step`'s shape,
/// raises the decision and advances the offset past both lines.
#[test]
fn live_cycle_logs_held_pm_messages_to_triage() -> TestResult {
    let env = env_with_queue()?;
    let summary = live_cycle(&env, NOW)?;
    assert!(kinds(&summary).contains(&"pm_message"), "{:?}", summary.new);
    let triage = fs::read_to_string(env.config.inbox.join("triage.jsonl"))?;
    let lines: Vec<&str> = triage.lines().collect();
    assert_eq!(lines.len(), 1, "{triage}");
    let (id, _) = lines[0]
        .strip_prefix(r#"{"ts": "2027-01-15T08:00:00Z", "id": ""#)
        .and_then(|rest| rest.split_once('"'))
        .ok_or("a ts and id first")?;
    assert_eq!(id.len(), 12, "{triage}");
    let tail = r#"", "kind": "pm_message", "session": "tm-alpha", "decision": "log", "path": "rule:pm_intake", "reason": "ack"}"#;
    assert!(lines[0].ends_with(tail), "{triage}");
    let size = (ACK.len() + DECISION.len() + 2) as u64;
    assert_eq!(
        saved(&env, "pm_offset"),
        Some(serde_json::Value::from(size))
    );
    Ok(())
}

/// The fail-open check for an unwritable `triage.jsonl` (a directory sits at
/// its path): the cycle finishes, the shell pane's `exited` and the decision's
/// `pm_message` still fire, one `pm_intake` alert names the step, and the
/// offset and dedup book are not saved. Once the path is writable the next
/// cycle reads the queue again and logs the `ack`.
#[test]
fn unwritable_triage_log_fails_open_and_keeps_the_offset() -> TestResult {
    let env = env_with_queue()?;
    let triage = env.config.inbox.join("triage.jsonl");
    fs::create_dir(&triage)?;
    let summary = live_cycle(&env, NOW)?;
    let got = kinds(&summary);
    for kind in ["exited", "pm_message"] {
        assert!(got.contains(&kind), "{kind} still fires: {got:?}");
    }
    let failing: Vec<_> = summary
        .new
        .iter()
        .filter(|a| a.kind == "pm_intake")
        .collect();
    assert_eq!(failing.len(), 1, "{:?}", summary.new);
    assert_eq!(failing[0].fingerprint, "triage");
    assert!(
        env.log().contains("pm intake triage ERROR"),
        "{}",
        env.log()
    );
    assert_eq!(saved(&env, "pm_offset"), None, "the offset is kept");
    assert_eq!(saved(&env, "pm_seen"), None, "the dedup book is kept");

    fs::remove_dir(&triage)?;
    let again = live_cycle(&env, NOW + 60.0)?;
    assert!(!kinds(&again).contains(&"pm_intake"), "{:?}", again.new);
    assert!(
        !kinds(&again).contains(&"pm_message"),
        "no second wake: {:?}",
        again.new
    );
    let text = fs::read_to_string(&triage)?;
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains(r#""reason": "ack"}"#), "{text}");
    let size = (ACK.len() + DECISION.len() + 2) as u64;
    assert_eq!(
        saved(&env, "pm_offset"),
        Some(serde_json::Value::from(size))
    );
    Ok(())
}

/// A `triage.jsonl` whose last line has no newline (a partial record, as a
/// full disk leaves it) is ended with `\n` before the new record: the cycle
/// succeeds, raises no `pm_intake` alert and advances the offset, and every
/// line but the old partial one parses as JSON.
#[test]
fn torn_triage_log_tail_is_ended_and_the_cycle_advances() -> TestResult {
    let env = env_with_queue()?;
    let triage = env.config.inbox.join("triage.jsonl");
    let torn = r#"{"ts": "2027-01-15T07:00:00Z", "id": "#;
    fs::write(&triage, torn)?;
    let summary = live_cycle(&env, NOW)?;
    let got = kinds(&summary);
    assert!(
        got.contains(&"exited") && got.contains(&"pm_message"),
        "{got:?}"
    );
    assert!(!got.contains(&"pm_intake"), "{:?}", summary.new);
    let text = fs::read_to_string(&triage)?;
    let rest = text
        .strip_prefix(torn)
        .and_then(|r| r.strip_prefix('\n'))
        .ok_or("the torn line is kept and ended")?;
    assert!(text.ends_with('\n'), "{text}");
    let lines: Vec<&str> = rest.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    for line in &lines {
        serde_json::from_str::<serde_json::Value>(line)?;
    }
    assert!(lines[0].contains(r#""reason": "ack"}"#), "{text}");
    let size = (ACK.len() + DECISION.len() + 2) as u64;
    assert_eq!(
        saved(&env, "pm_offset"),
        Some(serde_json::Value::from(size))
    );
    Ok(())
}

/// A dry run and a shadow run log the held line and write neither
/// `triage.jsonl` nor the live `poll-state.json`.
#[test]
fn dry_and_shadow_cycles_write_no_triage_and_no_state() -> TestResult {
    for shadow in [false, true] {
        let mut env = env_with_queue()?;
        env.config.shadow = shadow;
        let live_state = env.config.inbox.join("poll-state.json");
        let tmux = fleet(&[("tm-a", "%1", "zsh")], "");
        let clock = FakeClock::new(NOW);
        let mut runner = env.runner(&tmux, &clock, &QuietHost);
        runner.dry_run = !shadow;
        let summary = runner.run_single("60")?;
        assert!(kinds(&summary).contains(&"pm_message"), "shadow={shadow}");
        for dir in [env.config.inbox.clone(), env.config.shadow_dir()] {
            let path = dir.join("triage.jsonl");
            assert!(!path.exists(), "shadow={shadow} wrote {}", path.display());
        }
        assert!(!live_state.exists(), "shadow={shadow} wrote the live state");
        if shadow {
            let log = fs::read_to_string(env.config.log())?;
            assert!(log.contains("pm-message held (tm-alpha): ack"), "{log}");
        }
    }
    Ok(())
}
