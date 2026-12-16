//! #12301 wire-3: the Rust ledger steps replay the frozen `fleet-poll.py` wrappers.
//!
//! Why: each step that leaves `fleet-poll-ledger.py` for the Rust cycle must
//! raise the same alerts, log the same lines and make the same ledger writes
//! as the wrapper the shim called.
//! What: `tests/fixtures/ledger_steps/gen.py` ran one wrapper of the frozen
//! `fleet-poll.py` (Architect freeze `052219389e`, the C4a poller-parity
//! freeze) per case on a synthetic world: `il_cron_alerts`,
//! `share_request_alerts`, `reminder_alerts` (its project `{tmp}/local/il`)
//! and `ctx_watch_alerts`, with `log` captured as the shim captures it. Here
//! each case rebuilds the world in a temp dir, runs the same step through
//! [`RustFleetPoll`] and `ledger_run::run_steps`, and compares the alerts,
//! the logged lines, the failure the shim would report, and every watched
//! file. A ledger commit's own wall-clock stamps (`state.json`'s `session`,
//! each `log.jsonl` line's `t`) are left out of the comparison: the script
//! stamps its wall clock. No `python3` is needed.
//! Test: `ledger_steps_replay_the_frozen_wrappers`,
//! `ledger_steps_golden_records_its_source`,
//! `rust_fleet_poll_raises_for_the_python_steps`.
#![cfg(unix)]

mod golden_source;

use std::fs;
use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_cycle::{RUST_STEPS, python_steps};
use trusty_architect::poller::steps::ledger_fleet::{LedgerDeps, RustFleetPoll};
use trusty_architect::poller::steps::ledger_run::{FleetPoll, run_steps};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order.
const CASES: [&str; 15] = [
    "il-cron-gated",
    "il-cron-job-gives-up",
    "il-cron-dry-run-writes-nothing",
    "il-cron-state-not-an-object",
    "share-queued",
    "share-no-queue",
    "share-row-missing-title",
    "reminder-fires",
    "reminder-dry-run-writes-nothing",
    "reminder-none-due",
    "reminder-state-missing",
    "reminder-state-bad-shape",
    "ctx-watch-no-sessions",
    "ctx-watch-s3-idle-report",
    "ctx-watch-dry-run-writes-nothing",
];

fn golden() -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ledger_steps/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(p)?)?)
}

fn s<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// The file as compared: a ledger `state.json` without `session`, a ledger
/// `log.jsonl` without each line's `t`, other JSON parsed, anything else as text.
fn shape(rel: &str, text: &str) -> Result<Value, E> {
    if rel.ends_with("datg/log.jsonl") {
        let mut rows = Vec::new();
        for line in text.lines() {
            let mut v: Value = serde_json::from_str(line)?;
            if let Some(o) = v.as_object_mut() {
                o.remove("t");
            }
            rows.push(v);
        }
        return Ok(Value::Array(rows));
    }
    if rel.ends_with(".json") {
        let mut v: Value = serde_json::from_str(text)?;
        if rel.ends_with("datg/state.json")
            && let Some(o) = v.as_object_mut()
        {
            o.remove("session");
        }
        return Ok(v);
    }
    Ok(Value::String(text.to_owned()))
}

#[test]
fn ledger_steps_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    let names: Vec<&str> = g["cases"]
        .as_array()
        .ok_or("cases")?
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert_eq!(names, CASES);
    // #12301 wire-3b: the wire-3 steps; `ledger_dash_parity.rs` covers the rest of RUST_STEPS.
    for &step in &RUST_STEPS[..4] {
        assert!(
            g["cases"]
                .as_array()
                .ok_or("cases")?
                .iter()
                .any(|c| c["step"] == step),
            "no golden case for the Rust step {step}"
        );
    }
    Ok(())
}

#[test]
fn ledger_steps_replay_the_frozen_wrappers() -> R {
    let g = golden()?;
    let path = s(&g["path"], "path")?.to_owned();
    for c in g["cases"].as_array().ok_or("cases")? {
        let name = s(&c["name"], "name")?;
        let step = s(&c["step"], "step")?;
        let now = c["now"].as_f64().ok_or("now")?;
        let dry = c["dry"].as_bool().ok_or("dry")?;
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sub = |t: &str| t.replace("{tmp}", &root);
        for (rel, text) in c["files"].as_object().ok_or("files")? {
            let p = tmp.path().join(rel);
            fs::create_dir_all(p.parent().ok_or("parent")?)?;
            fs::write(&p, sub(s(text, rel)?))?;
        }
        fs::create_dir_all(tmp.path().join("inbox"))?;
        let mut vars = vec![("PATH".to_owned(), path.clone())];
        for (k, v) in c["env"].as_object().ok_or("env")? {
            vars.push((k.clone(), sub(s(v, k)?)));
        }
        let env = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let clock = FakeClock::new(now);
        let deps = LedgerDeps {
            root: tmp.path(),
            env: &env,
            environ: &vars,
            clock: &clock,
            alive: &live_pid,
            home: Some(tmp.path()),
            datg: Vec::new(),
            archive: Vec::new(),
        };
        let mut fp = RustFleetPoll::new(deps);
        let shadow = tmp.path().join("shadow").to_string_lossy().into_owned();
        let mut state = Json::Obj(Vec::new());
        let ran = run_steps(
            &mut fp,
            now,
            &mut state,
            dry.then_some(shadow.as_str()),
            &[step],
        )?;
        let unsub = |t: String| t.replace(&root, "{tmp}");
        let alerts: Vec<Value> = ran
            .alerts
            .iter()
            .map(|a| serde_json::from_str(&unsub(a.dump())))
            .collect::<Result<_, _>>()?;
        assert_eq!(Value::Array(alerts), c["alerts"], "{name}: alerts");
        let logged: Vec<String> = fp.take_written().into_iter().map(unsub).collect();
        let want: Vec<&str> = c["logged"]
            .as_array()
            .ok_or("logged")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(logged, want, "{name}: logged lines");
        let failed: Vec<&str> = ran.failures.iter().map(|(n, _)| n.as_str()).collect();
        let should_fail = want.iter().any(|l| l.contains("ERROR"));
        assert_eq!(failed.len(), usize::from(should_fail), "{name}: {failed:?}");
        assert_eq!(state, Json::Obj(Vec::new()), "{name}: no poll-state key");
        for (rel, after) in c["after"].as_object().ok_or("after")? {
            let p = tmp.path().join(rel);
            match after.as_str() {
                None => assert!(!p.exists(), "{name}: {rel} was written"),
                Some(want) => {
                    let got = unsub(fs::read_to_string(&p)?);
                    assert_eq!(shape(rel, &got)?, shape(rel, want)?, "{name}: {rel}");
                }
            }
        }
    }
    Ok(())
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// The steps still in Python raise when the Rust side has no seam, so a
/// wiring slip that asked Rust for them fails the step loud instead of
/// skipping it. #12301 wire-3c: a ported step with no store or tmux seam
/// raises `RuntimeError`; only `factory_overdue` is still `NotImplementedError`.
#[test]
fn rust_fleet_poll_raises_for_the_python_steps() -> R {
    let tmp = tempfile::tempdir()?;
    let clock = FakeClock::new(1_796_126_400.0);
    let deps = LedgerDeps {
        root: tmp.path(),
        env: &no_env,
        environ: &[],
        clock: &clock,
        alive: &live_pid,
        home: Some(tmp.path()),
        datg: Vec::new(),
        archive: Vec::new(),
    };
    let mut fp = RustFleetPoll::new(deps);
    let names = python_steps();
    let mut state = Json::Obj(Vec::new());
    let ran = run_steps(&mut fp, 1_796_126_400.0, &mut state, None, &names)?;
    let failed: Vec<&str> = ran.failures.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(failed, names);
    assert!(
        ran.failures.iter().all(|(n, m)| if n == "factory_overdue" {
            m.contains("NotImplementedError")
        } else {
            m.contains("RuntimeError: no")
        }),
        "{:?}",
        ran.failures
    );
    assert!(fp.take_logged().is_empty());
    Ok(())
}
