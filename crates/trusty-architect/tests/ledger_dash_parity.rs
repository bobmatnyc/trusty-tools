//! #12301 wire-3b: the Rust dashboard ledger steps replay the frozen `fleet-poll.py` wrappers.
//!
//! Why: `run_dashboard_updates` and `stale_tasks` leave `fleet-poll-ledger.py`
//! for the Rust cycle; each must log the same lines, raise the same alerts
//! and make the same store writes as the wrapper the shim called.
//! What: `tests/fixtures/ledger_steps_dash/gen.py` ran one wrapper of the
//! frozen `fleet-poll.py` (Architect freeze `052219389e`, the wire-3 pin;
//! the one later store change, `343c177d1e`, touches only writes that carry
//! an `answer_key`, which neither step makes) per case, in a checkout at
//! `{tmp}` (its `scripts/` a link to the export), with `log` captured and the
//! ingest's wall clock pinned to the case time. Here each case rebuilds the
//! world in a temp dir and runs the same step through [`RustFleetPoll`] with
//! [`DashDeps`] and `ledger_run::run_steps`, then compares the alerts, the
//! logged lines, the failure the shim would report, and every watched file
//! (a `.json` file parsed). No `python3` is needed.
//! Test: `dashboard_steps_replay_the_frozen_wrappers`,
//! `dashboard_steps_golden_records_its_source`,
//! `every_rust_step_has_a_golden_case`,
//! `stale_list_goal_fails_the_step_with_a_type_error`.
#![cfg(unix)]

mod golden_source;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_cycle::RUST_STEPS;
use trusty_architect::poller::steps::ledger_dash::DashDeps;
use trusty_architect::poller::steps::ledger_fleet::{LedgerDeps, RustFleetPoll};
use trusty_architect::poller::steps::ledger_run::{Ran, run_steps};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order.
const CASES: [&str; 11] = [
    "updates-adds-entries",
    "updates-nothing-new",
    "updates-store-unreadable",
    "updates-dashboard-root-env",
    "updates-unknown-format",
    "updates-dry-run-writes-nothing",
    "stale-no-store",
    "stale-batched-alert",
    "stale-shadow-reads-only",
    "stale-dashboard-root-env",
    "stale-unreadable-doc",
];

fn golden(dir: &str) -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join("golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(p)?)?)
}

fn s<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// A `.json` file parsed, anything else as text.
/// #12301: the unreadable-document cases seed a `.json` file that is not
/// JSON and expect it untouched, so such a file is compared as text.
fn shape(rel: &str, text: &str) -> Value {
    if rel.ends_with(".json")
        && let Ok(v) = serde_json::from_str(text)
    {
        return v;
    }
    Value::String(text.to_owned())
}

/// One Rust `step` over the checkout at `dir` with `vars` as the
/// environment: the run, the logged lines and the poll state after.
fn run_one(
    dir: &Path,
    vars: &[(String, String)],
    now: f64,
    dry: bool,
    step: &str,
) -> Result<(Ran, Vec<String>, Json), E> {
    let env = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let clock = FakeClock::new(now);
    let deps = LedgerDeps {
        root: dir,
        env: &env,
        environ: vars,
        clock: &clock,
        alive: &live_pid,
        home: Some(dir),
        datg: Vec::new(),
        archive: Vec::new(),
    };
    let dash = DashDeps {
        env: &env,
        cwd: dir.to_path_buf(),
        clock: Arc::new(FakeClock::new(now)),
    };
    let mut fp = RustFleetPoll::new(deps).with_dashboard(dash);
    let shadow = dir.join("shadow").to_string_lossy().into_owned();
    let mut state = Json::Obj(Vec::new());
    let ran = run_steps(
        &mut fp,
        now,
        &mut state,
        dry.then_some(shadow.as_str()),
        &[step],
    )?;
    let written = fp.take_written();
    Ok((ran, written, state))
}

/// #12301: a list `goal` is unhashable in `stale_ranked`. The step logs one
/// `TypeError` line, fails, and raises no alert. Rust-only: the Python
/// message differs between releases, so only the prefix is checked.
#[test]
fn stale_list_goal_fails_the_step_with_a_type_error() -> R {
    let tmp = tempfile::tempdir()?;
    let items = tmp.path().join("local/owner-queue/items");
    fs::create_dir_all(&items)?;
    fs::create_dir_all(tmp.path().join("inbox"))?;
    let task = r#"{"kind": "task", "status": "open", "title": "Ship the thing", "session": "tm-a", "created": "2026-11-20T10:00:00Z", "goal": ["G1"], "version": 1}"#;
    fs::write(items.join("T01.json"), task)?;
    let vars = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    let (ran, logged, _) = run_one(tmp.path(), &vars, 1_796_126_400.0, false, "stale_tasks")?;
    let errors: Vec<&String> = logged
        .iter()
        .filter(|l| l.starts_with("stale tasks ERROR TypeError"))
        .collect();
    assert_eq!(errors.len(), 1, "{logged:?}");
    let failed: Vec<&str> = ran.failures.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(failed, ["stale_tasks"], "one step failure");
    assert!(ran.alerts.is_empty(), "no stale alert: {:?}", ran.alerts);
    Ok(())
}

#[test]
fn dashboard_steps_golden_records_its_source() -> R {
    let g = golden("ledger_steps_dash")?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    let names: Vec<&str> = g["cases"]
        .as_array()
        .ok_or("cases")?
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert_eq!(names, CASES);
    Ok(())
}

/// Each Rust step has a golden case, in the wire-3 golden or this one.
#[test]
fn every_rust_step_has_a_golden_case() -> R {
    let mut steps: Vec<String> = Vec::new();
    for dir in ["ledger_steps", "ledger_steps_dash"] {
        for c in golden(dir)?["cases"].as_array().ok_or("cases")? {
            steps.push(s(&c["step"], "step")?.to_owned());
        }
    }
    // #12301 wire-3c: the daily and exited steps have no golden replay; they
    // are checked against the frozen wrappers' formats in tests/ledger_wire3c.rs.
    let wire3c =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ledger_wire3c.rs"))?;
    for step in RUST_STEPS {
        let golden_case = steps.iter().any(|s| s == step);
        let wire3c_case = wire3c.contains(&format!("&[\"{step}\"]"));
        assert!(
            golden_case || wire3c_case,
            "no golden or wire-3c case for the Rust step {step}"
        );
    }
    Ok(())
}

#[test]
fn dashboard_steps_replay_the_frozen_wrappers() -> R {
    let g = golden("ledger_steps_dash")?;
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
        let (ran, written, state) = run_one(tmp.path(), &vars, now, dry, step)?;
        let unsub = |t: String| t.replace(&root, "{tmp}");
        let alerts: Vec<Value> = ran
            .alerts
            .iter()
            .map(|a| serde_json::from_str(&unsub(a.dump())))
            .collect::<Result<_, _>>()?;
        assert_eq!(Value::Array(alerts), c["alerts"], "{name}: alerts");
        let logged: Vec<String> = written.into_iter().map(unsub).collect();
        let want: Vec<&str> = c["logged"]
            .as_array()
            .ok_or("logged")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(logged, want, "{name}: logged lines");
        let failed: Vec<&str> = ran.failures.iter().map(|(n, _)| n.as_str()).collect();
        let should_fail = want.iter().any(|l| l.contains("ERROR"));
        // #12301: a failing case is one failure, and it names the step.
        let want_failed: Vec<&str> = if should_fail { vec![step] } else { Vec::new() };
        assert_eq!(failed, want_failed, "{name}: failures");
        assert_eq!(state, Json::Obj(Vec::new()), "{name}: no poll-state key");
        assert!(
            !tmp.path().join("shadow").exists(),
            "{name}: neither step writes the shadow dir"
        );
        for (rel, after) in c["after"].as_object().ok_or("after")? {
            let p = tmp.path().join(rel);
            match after.as_str() {
                None => assert!(!p.exists(), "{name}: {rel} was written"),
                Some(want) => {
                    let got = unsub(fs::read_to_string(&p)?);
                    assert_eq!(shape(rel, &got), shape(rel, want), "{name}: {rel}");
                }
            }
        }
    }
    Ok(())
}
