//! #12301 wire-3c: the daily and exited steps in the Rust half of the cycle,
//! their poll-state keys, and the shadow-only factory tap.
//!
//! Why: once `morning_brief`, `dream` and `exited_step` leave the Python
//! script, the Rust steps own their state keys; without the hand-off the
//! brief and the dream would fire every poll and each exit would get a new
//! detected time. In a shadow cycle the factory step may only compute.
//! What: each test builds a tempdir root (a dir-format dashboard store under
//! `local/owner-queue`) and runs `run_rust_steps` over a real
//! `RustFleetPoll` with a scripted tmux, or one whole cycle.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::json;
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::poller::steps::ledger_cycle::{RUST_STEPS, run_rust_steps};
use trusty_architect::poller::steps::ledger_dash::DashDeps;
use trusty_architect::poller::steps::ledger_fleet::{LedgerDeps, RustFleetPoll};
use trusty_architect::poller::steps::ledger_shim::ShimRun;
use trusty_architect::poller::steps::ledger_trace::{
    LedgerTrace, LiveTrace, PyFactory, STATE_PREFIX, StepTrace, TAP_PREFIX, TapTrace, live_line,
    state_line, step_line, tap_line,
};
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{Config, PollSession, Runner, load_state};
use trusty_architect::sched::shadow::{EventKey, parse_decision};
use trusty_architect::{FakeClock, ScriptedTmux};

/// 2026-11-30T06:31:00Z, a Monday.
const MON_0631: f64 = 1_796_020_260.0;
/// 2026-11-30T08:00:00Z.
const MON_0800: f64 = 1_796_025_600.0;
/// 2026-12-01T12:00:00Z, a Tuesday: after the dream, past the brief's window.
const TUE_1200: f64 = 1_796_126_400.0;

/// One store document at `<root>/local/owner-queue/<coll>/<id>.json`.
fn put(root: &Path, coll: &str, id: &str, body: &str) -> TestResult {
    let d = root.join("local/owner-queue").join(coll);
    fs::create_dir_all(&d)?;
    fs::write(d.join(format!("{id}.json")), body)?;
    Ok(())
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_dir() {
                todo.push(p);
            } else {
                out.insert(p.clone(), fs::read(&p)?);
            }
        }
    }
    Ok(out)
}

/// What one Rust half gave back, and the lines it logged.
struct Got {
    run: ShimRun,
    written: Vec<String>,
}

/// The Rust half over `env`'s root at `now`, with `cfg` and `tmux`.
fn rust(env: &Env, cfg: &Config, tmux: &ScriptedTmux, now: f64) -> TestResult<Got> {
    let vars = vec![("HOME".to_owned(), env.root().display().to_string())];
    let get = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let clock = FakeClock::new(now);
    let deps = LedgerDeps {
        root: env.root(),
        env: &get,
        environ: &vars,
        clock: &clock,
        alive: &live_pid,
        home: Some(env.root()),
        datg: Vec::new(),
        archive: Vec::new(),
    };
    let dash = DashDeps {
        env: &get,
        cwd: env.root().to_path_buf(),
        clock: Arc::new(FakeClock::new(now)),
    };
    let mut fp = RustFleetPoll::new(deps)
        .with_dashboard(dash)
        .with_tmux(tmux);
    let run = run_rust_steps(&mut fp, cfg, now);
    Ok(Got {
        run,
        written: fp.take_written(),
    })
}

fn fingerprints<'a>(run: &'a ShimRun, kind: &str) -> Vec<&'a str> {
    run.alerts
        .iter()
        .filter(|a| a.kind == kind)
        .map(|a| a.fingerprint.as_str())
        .collect()
}

const SETTINGS: &str = r#"{"version": 1, "tz": "UTC"}"#;

/// The poll state carries the three keys from one cycle to the next: the
/// dream fires once, the exit keeps its detected time, and an unchanged key
/// is not returned, and the live cycle logs no step line. Red when the Rust
/// half starts each cycle from `{}`.
#[test]
fn rust_steps_thread_their_state_and_fire_once() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    put(root, "meta", "settings", SETTINGS)?;
    let alpha = r#"{"version": 1, "name": "tm-alpha", "state": "busy", "status": "Working"}"#;
    put(root, "sessions", "S1", alpha)?;
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let first = rust(&env, &env.config, &tmux, MON_0631)?;
    assert_eq!(fingerprints(&first.run, "dream"), ["dream|2026-11-30"]);
    let at = "2026-11-30T06:31:00Z";
    let exit_fp = format!("S1@{at}");
    assert_eq!(
        fingerprints(&first.run, "session_exited"),
        [exit_fp.as_str()]
    );
    let keys: Vec<&str> = first.run.state.keys().map(String::as_str).collect();
    assert_eq!(keys, ["dream", "exited"], "the brief was not reached");
    assert_eq!(first.run.state["dream"], json!({"last": "2026-11-30"}));
    assert_eq!(first.run.state["exited"], json!({"tm-alpha": {"at": at}}));
    // #12301: step lines are for the shadow parser; a live cycle logs none.
    assert!(
        !first.written.iter().any(|l| l.starts_with("ledger-step ")),
        "{:?}",
        first.written
    );
    // The cycle saves the changed keys beside the poller's own.
    let mut saved = serde_json::Map::new();
    saved.insert("band".to_owned(), json!("open"));
    saved.extend(first.run.state.clone());
    fs::write(
        env.state_path(),
        serde_json::Value::Object(saved).to_string(),
    )?;
    let next = rust(&env, &env.config, &tmux, MON_0631 + 60.0)?;
    assert!(
        fingerprints(&next.run, "dream").is_empty(),
        "the dream fires once a day"
    );
    assert_eq!(
        fingerprints(&next.run, "session_exited"),
        [exit_fp.as_str()],
        "the exit keeps its detected time"
    );
    assert!(next.run.state.is_empty(), "{:?}", next.run.state);
    Ok(())
}

/// An overdue factory task: `pm-beta` was due 2026-11-29 10:00Z.
const FACTORY_ITEM: &str = r#"{"version": 1, "kind": "task", "status": "open", "title": "pm-beta: factory run", "factory": {"session": "pm-beta", "cadence": "daily", "last_run_at": "2026-11-28T10:00:00Z", "next_due": "2026-11-29T10:00:00Z"}}"#;

/// A shadow cycle's tap reports the alert and the cue it would type, joins
/// the alert to the cycle's, writes nothing and types nothing; the cycle logs
/// one step line per other step.
#[test]
fn factory_tap_in_shadow_writes_no_store_and_types_nothing() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    put(root, "items", "T05", FACTORY_ITEM)?;
    // #12301: without an owner label the live path refuses the cue, and the tap names none.
    fs::create_dir_all(root.join("local"))?;
    fs::write(
        root.join("local/architect.json"),
        r#"{"owner_name": "Owner"}"#,
    )?;
    let mut cfg = env.config.clone();
    cfg.shadow = true;
    cfg.dry_run_state = Some(root.join("inbox/shadow-own/dry-run-state.json"));
    let store = root.join("local/owner-queue");
    let before = snapshot(&store)?;
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let got = rust(&env, &cfg, &tmux, MON_0800)?;
    let taps: Vec<&str> = got
        .written
        .iter()
        .filter_map(|l| l.strip_prefix(TAP_PREFIX))
        .collect();
    assert_eq!(taps.len(), 1, "{:?}", got.written);
    // #12301: a shadow cycle logs one step line per Rust step, in order.
    let steps: Vec<&str> = got
        .written
        .iter()
        .filter_map(|l| l.strip_prefix("ledger-step "))
        .filter_map(|l| l.split(' ').next())
        .collect();
    let want: Vec<&str> = RUST_STEPS
        .into_iter()
        .filter(|s| *s != "factory_overdue")
        .collect();
    assert_eq!(steps, want, "{:?}", got.written);
    let tap: TapTrace = serde_json::from_str(taps[0])?;
    assert_eq!(tap.step, "factory_overdue");
    assert_eq!(tap.error, None, "{:?}", got.written);
    let kinds: Vec<&str> = tap.alerts.iter().map(|k| k.kind.as_str()).collect();
    assert_eq!(kinds, ["factory_overdue"]);
    assert_eq!(tap.text.len(), 1, "{tap:?}");
    assert_eq!(tap.text[0].0, "pm-beta");
    // #12301 wire-3d: the overdue set, and every alert row parsed.
    assert_eq!(tap.overdue, ["pm-beta"], "{tap:?}");
    assert_eq!(tap.unparsed, 0);
    // #12301 wire-3d: one state line after the tap, in a shadow cycle.
    let states = got
        .written
        .iter()
        .filter(|l| l.starts_with(STATE_PREFIX))
        .count();
    assert_eq!(states, 1, "{:?}", got.written);
    let actions = root.join("inbox/factory-actions/pm-beta.md");
    let want = format!(
        "factory run due: do your 6 standing factory actions, numbered 1-6 in {}",
        actions.display()
    );
    assert!(tap.text[0].1.contains(&want), "{}", tap.text[0].1);
    assert!(
        tap.text[0].1.contains(" Architect 08:00Z] "),
        "{}",
        tap.text[0].1
    );
    // #12301 wire-3f: the cycle raises it, as the live poller does.
    assert_eq!(
        fingerprints(&got.run, "factory_overdue"),
        [tap.alerts[0].fingerprint.as_str()]
    );
    assert_eq!(snapshot(&store)?, before, "the store is byte-equal");
    assert!(!actions.exists(), "no actions file");
    assert!(!cfg.shadow_dir().join("factory-check.json").exists());
    let calls = tmux.calls();
    assert_eq!(calls.len(), 1, "only the exited step's listing: {calls:?}");
    assert_eq!(calls[0][0], "list-panes");
    Ok(())
}

/// A live cycle never reaches the tap: no tap line. Here the live factory
/// seam is not wired, so the step fails loud: no factory alert, and the
/// factory item keeps its bytes.
#[test]
fn live_cycle_never_reaches_the_factory_tap() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    put(root, "items", "T05", FACTORY_ITEM)?;
    let item = root.join("local/owner-queue/items/T05.json");
    // An empty ledger, so that the reminder step does not fail beside it.
    let ledger = root.join("local/il/.trusty-mpm/datg");
    fs::create_dir_all(&ledger)?;
    let empty = r#"{"code": "ar", "v": 1, "next": {}, "goals": [], "items": [], "tasks": []}"#;
    fs::write(ledger.join("state.json"), empty)?;
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let got = rust(&env, &env.config, &tmux, MON_0800)?;
    assert!(
        !got.written
            .iter()
            .any(|l| l.starts_with(TAP_PREFIX) || l.starts_with(STATE_PREFIX)),
        "{:?}",
        got.written
    );
    assert!(!got.run.alerts.iter().any(|a| a.kind == "factory_overdue"));
    let failed: Vec<&str> = got
        .run
        .failing
        .iter()
        .map(|a| a.fingerprint.as_str())
        .collect();
    assert_eq!(failed, ["step-factory_overdue"]);
    assert_eq!(fs::read_to_string(item)?, FACTORY_ITEM);
    Ok(())
}

/// #12301 wire-3d (PR #13651 critic): a tap whose factory check fails (an
/// `architect.json` that is not JSON) carries the step's cleaned ERROR line
/// as its error, and no factory alert, cue or overdue session. #12301
/// wire-3f: the failure is one alert in the cycle's `failing` set, as the live
/// poller raises it.
#[test]
fn factory_tap_error_is_the_tap_line_error_and_one_alert() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    put(root, "items", "T05", FACTORY_ITEM)?;
    fs::create_dir_all(root.join("local"))?;
    fs::write(root.join("local/architect.json"), "{not json")?;
    let mut cfg = env.config.clone();
    cfg.shadow = true;
    cfg.dry_run_state = Some(root.join("inbox/shadow-own/dry-run-state.json"));
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let got = rust(&env, &cfg, &tmux, MON_0800)?;
    let logged = got
        .written
        .iter()
        .find(|l| l.contains("factory tasks ERROR ConfigError"))
        .ok_or("no factory ERROR line")?;
    let tap: TapTrace = got
        .written
        .iter()
        .find_map(|l| l.strip_prefix(TAP_PREFIX))
        .map(serde_json::from_str)
        .ok_or("no tap line")??;
    let error = tap.error.as_deref().ok_or("the tap has no error")?;
    // `clean` may redact the temp path; the line's head is the step's own.
    let head = "factory tasks ERROR ConfigError: ";
    assert!(error.starts_with(head), "{error}");
    assert!(logged.starts_with(head), "{logged}");
    assert!(tap.alerts.is_empty(), "{tap:?}");
    assert!(tap.text.is_empty(), "{tap:?}");
    assert!(tap.overdue.is_empty(), "{tap:?}");
    let failed = got
        .run
        .failing
        .iter()
        .filter(|a| a.fingerprint == "step-factory_overdue")
        .count();
    assert_eq!(failed, 1, "{:?}", got.run.failing);
    Ok(())
}

/// Every child exits 0 with no output.
struct Quiet;

impl Subprocess for Quiet {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Ok(1)
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
}

/// One live cycle: the key a step changed (`dream`) is saved, and the key no
/// step touched (`morning_brief`, past its window) keeps its value.
#[test]
fn cycle_merge_keeps_the_rust_state_keys() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    put(root, "meta", "settings", SETTINGS)?;
    let seeded = json!({"morning_brief": {"last": "2026-11-27"}});
    fs::write(env.state_path(), seeded.to_string())?;
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(TUE_1200);
    let fake = Quiet;
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(&env.config, false, TUE_1200);
    runner.run_once(&mut session)?;
    let (state, err) = load_state(&env.state_path());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(state.other["dream"], json!({"last": "2026-12-01"}));
    assert_eq!(state.other["morning_brief"], json!({"last": "2026-11-27"}));
    assert_eq!(state.other["exited"], json!({}));
    Ok(())
}

/// The step and tap lines survive the dry run's stdout into the shadow
/// record's [`LedgerTrace`], whatever precedes them on the line.
#[test]
fn ledger_trace_lines_round_trip() -> TestResult {
    let tap = TapTrace {
        step: "factory_overdue".to_owned(),
        error: None,
        alerts: vec![EventKey {
            session: String::new(),
            kind: "factory_overdue".to_owned(),
            fingerprint: "abc123".to_owned(),
        }],
        text: vec![("pm-beta".to_owned(), "a cue with spaces".to_owned())],
        overdue: vec!["pm-beta".to_owned()],
        unparsed: 1,
    };
    // #12301 wire-3d: the state and live lines round-trip too.
    let mut state = serde_json::Map::new();
    state.insert("dream".to_owned(), json!({"last": "2026-11-30"}));
    let live = LiveTrace {
        now_ms: 1_796_025_600_000,
        state: Some(state.clone()),
        state_error: None,
        state_mtime_ms: Some(1_796_025_599_000),
        factory: Some(PyFactory {
            ts_ms: 1_796_025_600_000,
            overdue: vec!["pm-beta".to_owned()],
        }),
        factory_error: None,
    };
    let stdout = format!(
        "{}\n  {}\n{}\n{}\n{}\n  shadow keys: v1\n",
        step_line("dream", 1, &["dream"]),
        step_line("exited_step", 0, &[]),
        tap_line(&tap),
        state_line(&state),
        live_line(&live)
    );
    let d = parse_decision(&stdout);
    let want = LedgerTrace {
        steps: vec![
            StepTrace {
                step: "dream".to_owned(),
                alerts: 1,
                state_changed: vec!["dream".to_owned()],
            },
            StepTrace {
                step: "exited_step".to_owned(),
                alerts: 0,
                state_changed: Vec::new(),
            },
        ],
        taps: vec![tap],
        state: Some(state),
        live: Some(live),
        unreadable: 0,
    };
    assert_eq!(d.ledger, Some(want));
    assert_eq!(parse_decision("no ledger here\n").ledger, None);
    Ok(())
}
