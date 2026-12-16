//! #12301 wire-3d: the shadow cycle's state and live lines, and the live
//! reads behind them.
//!
//! Why: the per-step parity compares the Rust state keys and the factory
//! tap with values only a shadow cycle can read in time; a read that fails
//! must reach the parity as an error, never as an empty value.
//! What: `live_trace` over tempdir files (good, missing, bad shapes), the
//! trace parser's count of unreadable lines, and one shadow `ledger_step`
//! with a fake runner standing in for `fleet-poll-ledger.py` that writes
//! Python's `factory-check.json` where `--shadow` points.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use cycle_support::{Env, TestResult};
use serde_json::json;
use trusty_architect::ScriptedTmux;
use trusty_architect::poller::steps::ledger_cycle::ledger_step;
use trusty_architect::poller::steps::ledger_probe::{FACTORY_CHECK, LIVE_STATE, live_trace};
use trusty_architect::poller::steps::ledger_trace::{
    LIVE_PREFIX, LiveTrace, STATE_PREFIX, TAP_PREFIX, parse, step_line,
};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};

/// 2026-11-30T08:00:00Z.
const NOW: f64 = 1_796_025_600.0;

/// 2020-01-01T00:00:00Z in milliseconds.
const T_2020_MS: i64 = 1_577_836_800_000;

/// A live poll state with the three keys and one the parity ignores.
const LIVE: &str = r#"{"band": "open", "dream": {"last": "2026-11-30"}, "exited": {}, "morning_brief": {"last": "2026-11-29"}}"#;

#[test]
fn live_trace_reads_the_live_state_and_the_factory_check() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (inbox, shadow) = (dir.path().join("inbox"), dir.path().join("shadow"));
    fs::create_dir_all(&inbox)?;
    fs::create_dir_all(&shadow)?;
    fs::write(inbox.join(LIVE_STATE), LIVE)?;
    let stamp = json!({"ts": NOW, "overdue": ["pm-beta", "pm-gamma"], "sends": {}});
    fs::write(shadow.join(FACTORY_CHECK), stamp.to_string())?;
    let t = live_trace(&inbox, &shadow, NOW);
    assert_eq!(t.state_error, None);
    // #12301: the file was just written, so its mtime is a real recent time.
    assert!(
        t.state_mtime_ms.is_some_and(|m| m > T_2020_MS),
        "{:?}",
        t.state_mtime_ms
    );
    let state = t.state.ok_or("no state")?;
    let keys: Vec<&str> = state.keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 3, "band is not a ledger key: {keys:?}");
    assert_eq!(state["dream"], json!({"last": "2026-11-30"}));
    assert_eq!(t.factory_error, None);
    let f = t.factory.ok_or("no factory")?;
    assert_eq!(f.ts_ms, t.now_ms);
    assert_eq!(f.overdue, ["pm-beta", "pm-gamma"]);
    Ok(())
}

/// Missing files are errors, never an empty state or an empty overdue set.
#[test]
fn live_trace_missing_files_are_errors() -> TestResult {
    let dir = tempfile::tempdir()?;
    let t = live_trace(&dir.path().join("inbox"), &dir.path().join("shadow"), NOW);
    assert_eq!(t.state, None);
    assert_eq!(t.state_mtime_ms, None, "no file, no mtime");
    assert!(
        t.state_error
            .as_deref()
            .is_some_and(|e| e.ends_with(": missing")),
        "{t:?}"
    );
    assert_eq!(t.factory, None);
    assert!(
        t.factory_error
            .as_deref()
            .is_some_and(|e| e.ends_with(": missing")),
        "{t:?}"
    );
    Ok(())
}

/// Not JSON, not an object, no numeric `ts`, no `overdue` list and a
/// non-string session are each an error.
#[test]
fn live_trace_bad_shapes_are_errors() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (inbox, shadow) = (dir.path().join("inbox"), dir.path().join("shadow"));
    fs::create_dir_all(&inbox)?;
    fs::create_dir_all(&shadow)?;
    let cases = [
        ("{not json", "[]", "not JSON"),
        ("[]", r#"{"overdue": []}"#, "not a JSON object"),
    ];
    for (state, check, want) in cases {
        fs::write(inbox.join(LIVE_STATE), state)?;
        fs::write(shadow.join(FACTORY_CHECK), check)?;
        let t = live_trace(&inbox, &shadow, NOW);
        assert_eq!(t.state, None);
        let e = t.state_error.ok_or("no state error")?;
        assert!(e.contains(want), "{e}");
        assert_eq!(t.factory, None);
        assert!(t.factory_error.is_some());
    }
    let checks = [
        (r#"{"overdue": []}"#, "no numeric ts"),
        (r#"{"ts": 1.0}"#, "no overdue list"),
        (r#"{"ts": 1.0, "overdue": [3]}"#, "not a string"),
    ];
    for (check, want) in checks {
        fs::write(shadow.join(FACTORY_CHECK), check)?;
        let t = live_trace(&inbox, &shadow, NOW);
        let e = t.factory_error.ok_or("no factory error")?;
        assert!(e.contains(want), "{e}");
        assert_eq!(t.factory, None);
    }
    Ok(())
}

/// A ledger line that does not parse is counted, not dropped; a stdout
/// with only an unreadable ledger line still yields a trace.
#[test]
fn ledger_trace_counts_unreadable_lines() -> TestResult {
    let stdout = format!(
        "{}\nledger-step dream alerts=x state_changed=\n{TAP_PREFIX}{{oops\n{STATE_PREFIX}[1]\n{LIVE_PREFIX}null\nother line\n",
        step_line("dream", 0, &[])
    );
    let t = parse(&stdout).ok_or("no trace")?;
    assert_eq!(t.steps.len(), 1);
    assert_eq!(t.unreadable, 4);
    let only = parse(&format!("{TAP_PREFIX}{{oops\n")).ok_or("no trace")?;
    assert_eq!(only.unreadable, 1);
    assert_eq!(parse("other line\n"), None);
    Ok(())
}

/// Answers `fleet-poll-ledger.py` with no alert and no state and, given
/// `--shadow <dir>`, writes Python's stamp there for `--now`.
struct StampShim;

fn arg_after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).map(String::as_str)
}

impl Subprocess for StampShim {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Ok(1)
    }
    fn output(&self, argv: &[String], _: Duration) -> io::Result<ChildOutput> {
        let shim = argv.iter().any(|a| a.ends_with("fleet-poll-ledger.py"));
        if let (true, Some(dir), Some(now)) =
            (shim, arg_after(argv, "--shadow"), arg_after(argv, "--now"))
        {
            let ts: f64 = now.parse().map_err(io::Error::other)?;
            fs::create_dir_all(dir)?;
            let stamp = json!({"ts": ts, "overdue": ["pm-beta"], "sends": {}});
            fs::write(Path::new(dir).join(FACTORY_CHECK), stamp.to_string())?;
        }
        Ok(ChildOutput {
            code: Some(0),
            stdout: if shim {
                "{\"alerts\": [], \"state\": {}}\n".to_owned()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }
}

/// A shadow `ledger_step` logs one state line and, after the remainder, one
/// live line with the live poll state and Python's fresh stamp; a live
/// `ledger_step` logs neither.
#[test]
fn shadow_cycle_logs_the_state_and_live_lines() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    fs::create_dir_all(root.join("scripts"))?;
    fs::write(root.join("scripts/fleet-poll-ledger.py"), "")?;
    fs::write(env.config.read_inbox.join(LIVE_STATE), LIVE)?;
    let mut cfg = env.config.clone();
    cfg.shadow = true;
    let own = root.join("inbox/shadow-own/dry-run-state.json");
    fs::create_dir_all(root.join("inbox/shadow-own"))?;
    fs::write(&own, LIVE)?;
    cfg.dry_run_state = Some(own);
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let fake = StampShim;
    let steps = ScriptSteps::new(&fake, &cfg);
    let run = ledger_step(&steps, &cfg, NOW, &tmux);
    let lines = |p: &str| -> Vec<String> {
        run.log
            .iter()
            .filter_map(|l| l.strip_prefix(p).map(str::to_owned))
            .collect()
    };
    let (states, lives) = (lines(STATE_PREFIX), lines(LIVE_PREFIX));
    assert_eq!((states.len(), lives.len()), (1, 1), "{:?}", run.log);
    let live: LiveTrace = serde_json::from_str(&lives[0])?;
    assert_eq!(live.state_error, None, "{live:?}");
    let state = live.state.ok_or("no live state")?;
    assert_eq!(state["morning_brief"], json!({"last": "2026-11-29"}));
    let f = live.factory.ok_or("no factory stamp")?;
    assert_eq!(f.ts_ms, live.now_ms, "the stamp is this cycle's");
    assert_eq!(f.overdue, ["pm-beta"]);
    assert_eq!(lines(TAP_PREFIX).len(), 1, "{:?}", run.log);
    // A live cycle reads nothing for the parity.
    let fake = StampShim;
    let live_steps = ScriptSteps::new(&fake, &env.config);
    let run = ledger_step(&live_steps, &env.config, NOW, &tmux);
    assert!(
        !run.log
            .iter()
            .any(|l| l.starts_with(STATE_PREFIX) || l.starts_with(LIVE_PREFIX)),
        "{:?}",
        run.log
    );
    Ok(())
}
