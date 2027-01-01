//! #12301 wire-3e: the cutover drill, with fake ops on a temp layout.
//!
//! Why: before the owner flips the wake duty, the drill must show that
//! `cutover --force` then `rollback` leaves the mode marker, the supervisor
//! and `cutover.log` as the runbook says, that a rollback whose supervisor
//! start fails still leaves mode `shadow`, and that the poll-state keys the
//! Rust steps now own survive the hand-back to the Python poller.
//! What: the drill commands run through `cli::execute` with an injected
//! [`Ops`] fake. The round trip runs one live poller cycle (Rust writes
//! `morning_brief`, `dream` and `exited`), cuts over and rolls back, then
//! reads the state back through `ledger_run::load_state` and `changed_state`
//! (the Rust port of the script's `!=` diff) and through python3, which
//! `json.load`s it, diffs it with `!=` as the script does, and dumps it again
//! for Rust to read. python3 is required: without it the test fails.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod sched_support;

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use cycle_support::{Env, QuietHost, fleet, screen};
use sched_support::{FakeRunner, layout, put_default_registry};
use serde_json::{Value, json};
use trusty_architect::poller::steps::ledger_run::{changed_state, load_state, shim_state};
use trusty_architect::poller::steps::ledger_shim::SHIM_STATE_KEYS;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{PollSession, Runner};
use trusty_architect::sched::cli::{Deps, Outcome, execute};
use trusty_architect::sched::cutover::{Mode, Ops, Thresholds, cutover, read_mode, rollback};
use trusty_architect::sched::{Layout, SchedError};
use trusty_architect::{Clock, FakeClock};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// 2026-11-30T08:00:00Z, a Monday: the brief (07:30) and the dream (06:30) are due.
const MON_0800: f64 = 1_796_025_600.0;
const AT_0800: &str = "2026-11-30T08:00:00Z";
const AT_0801: &str = "2026-11-30T08:01:00Z";

/// Records each call; `fail_start` makes the supervisor start fail.
#[derive(Default)]
struct FakeOps {
    calls: Mutex<Vec<&'static str>>,
    fail_start: bool,
}

impl FakeOps {
    fn calls(&self) -> TestResult<Vec<&'static str>> {
        Ok(self.calls.lock().map_err(|e| e.to_string())?.clone())
    }

    fn push(&self, call: &'static str) -> Result<(), String> {
        self.calls.lock().map_err(|e| e.to_string())?.push(call);
        Ok(())
    }
}

impl Ops for FakeOps {
    fn stop_supervisor(&self) -> Result<String, String> {
        self.push("stop")?;
        Ok("stopped tm-architect-poll".into())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        self.push("start")?;
        if self.fail_start {
            Err("script failed".into())
        } else {
            Ok("started".into())
        }
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
}

/// Reads a fixed time and sleeps for real: the rollback waits out a child that
/// a parallel test forked while the lock was held (#13852).
struct At(f64);

impl Clock for At {
    fn now_unix(&self) -> f64 {
        self.0
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// One drill command at `now`, as `trusty-architect-sched <line> --root <dir>`.
fn sched(dir: &Path, line: &str, now: f64, ops: &FakeOps) -> Result<Outcome, SchedError> {
    let clock = At(now);
    let deps = Deps {
        clock: &clock,
        runner: FakeRunner::new(),
        ops: Some(ops as &dyn Ops),
        env: Vec::new(),
        home: dir.to_owned(),
        cwd: dir.to_owned(),
        scratch: dir.join("scratch"),
        core_activity: None,
    };
    let mut argv: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
    argv.push("--root".to_owned());
    argv.push(dir.display().to_string());
    execute(&argv, &deps)
}

/// The marker's `(mode, at)`.
fn marker(l: &Layout) -> TestResult<(String, String)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(l.cutover())?)?;
    let field = |k: &str| {
        v[k].as_str()
            .map(str::to_owned)
            .ok_or(format!("marker {k}: {v}"))
    };
    Ok((field("mode")?, field("at")?))
}

fn log_lines(l: &Layout) -> TestResult<Vec<String>> {
    Ok(fs::read_to_string(l.cutover_log())?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// `cutover --force` with no parity evidence moves the wake duty and says
/// FORCED; `rollback` writes `shadow` and starts the supervisor; each step
/// is one `cutover.log` line.
#[test]
fn drill_cutover_force_then_rollback_restores_shadow_and_supervisor() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    put_default_registry(dir.path())?;
    let ops = FakeOps::default();
    let out = sched(dir.path(), "cutover --force", MON_0800, &ops)?;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(
        out.stdout.starts_with("live:") && out.stdout.contains("FORCED"),
        "{}",
        out.stdout
    );
    assert_eq!(ops.calls()?, ["stop"]);
    assert_eq!(read_mode(&l)?, Mode::Live);
    assert_eq!(marker(&l)?, ("live".to_owned(), AT_0800.to_owned()));
    let out = sched(dir.path(), "rollback", MON_0800 + 60.0, &ops)?;
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(out.stdout.starts_with("shadow:"), "{}", out.stdout);
    assert_eq!(ops.calls()?, ["stop", "start"], "the supervisor is started");
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert_eq!(marker(&l)?, ("shadow".to_owned(), AT_0801.to_owned()));
    let log = log_lines(&l)?;
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(
        log[0].starts_with(AT_0800)
            && log[0]
                .contains("cutover: wake duty moved to the scheduler (FORCED, parity not checked)"),
        "{log:?}"
    );
    assert!(
        log[1].starts_with(AT_0801)
            && log[1].contains("rollback: wake duty back on poll-supervise.sh; started"),
        "{log:?}"
    );
    Ok(())
}

/// A rollback whose supervisor start fails is an error, but the marker is
/// already `shadow`, so the scheduler stops waking; the log says so. A
/// second rollback with a working start completes it.
#[test]
fn drill_rollback_when_supervisor_fails_still_leaves_mode_shadow() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    put_default_registry(dir.path())?;
    let ops = FakeOps::default();
    sched(dir.path(), "cutover --force", MON_0800, &ops)?;
    assert_eq!(read_mode(&l)?, Mode::Live);
    let bad = FakeOps {
        fail_start: true,
        ..FakeOps::default()
    };
    let e = sched(dir.path(), "rollback", MON_0800 + 60.0, &bad)
        .err()
        .ok_or("rollback passed with a failed supervisor start")?;
    assert!(
        matches!(e, SchedError::Cutover(ref m) if m.contains("mode is shadow") && m.contains("script failed")),
        "{e}"
    );
    assert_ne!(e.exit_code(), 0);
    assert_eq!(bad.calls()?, ["start"]);
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert_eq!(marker(&l)?, ("shadow".to_owned(), AT_0801.to_owned()));
    let log = log_lines(&l)?;
    assert!(
        log.last().is_some_and(|x| x
            .contains("rollback: mode is shadow but the supervisor did not start: script failed")),
        "{log:?}"
    );
    let out = sched(dir.path(), "rollback", MON_0800 + 120.0, &ops)?;
    assert!(out.stdout.starts_with("shadow:"), "{}", out.stdout);
    assert_eq!(ops.calls()?, ["stop", "start"]);
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    Ok(())
}

/// One store document at `<root>/local/owner-queue/<coll>/<id>.json`.
fn put(root: &Path, coll: &str, id: &str, body: &str) -> TestResult {
    let d = root.join("local/owner-queue").join(coll);
    fs::create_dir_all(&d)?;
    fs::write(d.join(format!("{id}.json")), body)?;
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

/// Reads `state` as the Python poller does after a rollback: `json.load`,
/// the script's `!=` diff of the three keys against `want`, then
/// `json.dump` to `out`. Prints the keys that differ.
const PY_READ: &str = "import json, sys\n\
keys = ('morning_brief', 'dream', 'exited')\n\
state = json.load(open(sys.argv[1]))\n\
want = json.loads(sys.argv[2])\n\
missing = [k for k in keys if k not in state]\n\
changed = [k for k in keys if state.get(k) != want.get(k)]\n\
json.dump(state, open(sys.argv[3], 'w'))\n\
print(json.dumps({'missing': missing, 'changed': changed}))\n";

/// The keys Rust wrote in one live cycle are read back unchanged after a
/// cutover and a rollback: by `load_state` and `changed_state` in Rust, by
/// python3 with the script's `!=`, and by Rust again from Python's dump.
#[test]
fn rust_owned_state_keys_survive_the_rollback_round_trip() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let settings = r#"{"version": 1, "tz": "UTC", "morning_brief": {"time": "07:30"}}"#;
    put(root, "meta", "settings", settings)?;
    let alpha = r#"{"version": 1, "name": "tm-alpha", "state": "busy", "status": "Working"}"#;
    put(root, "sessions", "S1", alpha)?;
    // tm-alpha has no pane, so `exited_step` records it.
    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(MON_0800);
    let fake = Quiet;
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(&env.config, false, MON_0800);
    runner.run_once(&mut session)?;

    let state_path = env.state_path();
    let written = fs::read(&state_path)?;
    let text = String::from_utf8_lossy(&written).into_owned();
    let saved: Value = serde_json::from_slice(&written)?;
    let want = json!({
        "morning_brief": {"last": "2026-11-30"},
        "dream": {"last": "2026-11-30"},
        "exited": {"tm-alpha": {"at": AT_0800}},
    });
    for k in SHIM_STATE_KEYS {
        assert_eq!(saved[k], want[k], "{k} as the Rust cycle saved it: {text}");
    }

    // The drill: cutover, then rollback; neither touches the poll state.
    let l = Layout::new(root, root);
    let ops = FakeOps::default();
    let forced = Thresholds {
        force: true,
        ..Thresholds::default()
    };
    cutover(&l, &ops, &forced, MON_0800 as i64 + 60)?;
    put_default_registry(root)?;
    rollback(
        &l,
        &ops,
        MON_0800 as i64 + 120,
        &l.registry(),
        &At(MON_0800),
    )?;
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert_eq!(
        fs::read(&state_path)?,
        written,
        "the drill left poll-state.json alone"
    );

    // Rust: load_state reads every key, and the py_eq diff finds no change.
    let dir = tempfile::tempdir()?;
    let want_path = dir.path().join("want.json");
    fs::write(&want_path, want.to_string())?;
    let want_json = load_state(&want_path.to_string_lossy());
    let loaded = load_state(&state_path.to_string_lossy());
    assert_eq!(
        shim_state(&loaded).entries().len(),
        SHIM_STATE_KEYS.len(),
        "{text}"
    );
    assert_eq!(changed_state(&want_json, &loaded), Vec::new(), "{text}");
    assert_eq!(changed_state(&loaded, &want_json), Vec::new(), "{text}");

    // On the Python side, json.load and the script's `!=` see the same values.
    let dumped = dir.path().join("python-dump.json");
    let out = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(PY_READ)
        .arg(&state_path)
        .arg(want.to_string())
        .arg(&dumped)
        .output()
        .map_err(|e| {
            format!("python3 is required for this round trip (CI runs it on ubuntu-latest, which carries python3): {e}")
        })?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "python3 failed: {stderr}");
    let verdict: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(verdict, json!({"missing": [], "changed": []}), "{stderr}");

    // Rust again, from Python's dump: still unchanged.
    let back = load_state(&dumped.to_string_lossy());
    assert_eq!(shim_state(&back).entries().len(), SHIM_STATE_KEYS.len());
    assert_eq!(changed_state(&loaded, &back), Vec::new());
    assert_eq!(changed_state(&back, &loaded), Vec::new());
    Ok(())
}
