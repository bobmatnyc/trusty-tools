//! #12301 wire-3: the cycle's ledger step, Rust first, the rest in Python.
//!
//! Why: the Python shim ran all ten ledger steps; Dt7 retired Decision F2,
//! so the steps move into Rust in `fleet-poll.cycle` order. Until all ten
//! are ported, each step must run exactly once per cycle: in Rust or in
//! Python, never both.
//! What: [`ledger_step`] keeps the shim's cadence ([`SHIM_EVERY`] on the
//! [`ScriptSteps::due`] clock) and its carried failures. When due it runs
//! [`RUST_STEPS`] through [`super::ledger_run::run_steps`] with
//! [`RustFleetPoll`], then starts `fleet-poll-ledger.py` for the other steps
//! only ([`remainder_argv`]: the script is loaded by path and its `steps`
//! list filtered by name before its own `main` runs). A failed Rust step is
//! one `ledger_shim` alert in [`ShimRun::failing`], fingerprint
//! `step-<step>`; the other steps and the Python remainder still run. The
//! remainder owns every state key ([`super::ledger_shim::SHIM_STATE_KEYS`]),
//! so the Rust part returns none. A shadow run is a dry run for both parts.
//! #12301 wire-3b: `run_dashboard_updates` and `stale_tasks` join the Rust
//! steps; their store variables come from the host steps' environment seam
//! ([`ScriptSteps::host`]), none when the host steps are off.
//! Test: `tests/ledger_cycle.rs` (`each_step_runs_once_rust_or_python`,
//! `rust_part_calls_only_the_rust_steps`,
//! `failed_rust_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_ledger_and_starts_no_job`),
//! `tests/ledger_dash_cycle.rs` (`failed_dashboard_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_dashboard`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::ledger_dash::DashDeps;
use super::ledger_fleet::{LedgerDeps, RustFleetPoll};
use super::ledger_run::{FleetPoll, STEPS, run_steps};
use super::ledger_shim::{
    SHIM_ALERT, SHIM_EVERY, SHIM_STEP, ShimRun, run_ledger_shim_argv, shim_argv,
};
use super::scripts::ScriptSteps;
use crate::SystemClock;
use crate::classify::{Alert, alert};
use crate::ctxwatch::cli::live_pid;
use crate::il::json::Json;
use crate::poller::Config;
use crate::poller::host_steps::{passwd_home, resolve_home};

/// The steps that run in Rust, a prefix of [`STEPS`] (`fleet-poll.cycle` order).
// #12301 wire-3b: the two dashboard steps follow the four wire-3 steps.
pub const RUST_STEPS: [&str; 6] = [
    "il_cron",
    "share_request",
    "reminder",
    "ctx_watch",
    "run_dashboard_updates",
    "stale_tasks",
];

/// Loads `fleet-poll-ledger.py` (argv 1) by path, drops the steps named in
/// argv 2 (comma-separated) from its `steps` list, and runs its `main` on
/// the rest of argv. A skip name the list lacks exits 1 naming it, before
/// any step runs: a renamed step would otherwise run in both halves.
/// Test: `py_only_runs_only_the_python_steps`, `py_only_refuses_an_unknown_rust_step`.
pub const PY_ONLY: &str = "import importlib.util as u, sys\n\
p, skip = sys.argv[1], set(sys.argv[2].split(','))\n\
s = u.spec_from_file_location('fleet_poll_ledger', p)\n\
m = u.module_from_spec(s)\n\
s.loader.exec_module(m)\n\
o = m.steps\n\
gone = sorted(skip - {x[0] for x in o(0, {}, None)})\n\
if gone: sys.exit('fleet-poll-ledger: Rust steps not in steps(): ' + ','.join(gone))\n\
m.steps = lambda *a: [x for x in o(*a) if x[0] not in skip]\n\
sys.exit(m.main(sys.argv[3:]))\n";

/// The steps the Python remainder runs: [`STEPS`] less [`RUST_STEPS`].
pub fn python_steps() -> Vec<&'static str> {
    STEPS
        .iter()
        .copied()
        .filter(|s| !RUST_STEPS.contains(s))
        .collect()
}

/// The remainder's argv: the shim's own (`--state`, `--now`, `--shadow`) with
/// the script run through [`PY_ONLY`], skipping [`RUST_STEPS`].
pub fn remainder_argv(steps: &ScriptSteps<'_>, cfg: &Config, now: f64) -> Vec<String> {
    let mut argv = shim_argv(steps, cfg, now);
    let mut rest = argv.split_off(1).into_iter();
    argv.push("-c".to_owned());
    argv.push(PY_ONLY.to_owned());
    argv.extend(rest.next());
    argv.push(RUST_STEPS.join(","));
    argv.extend(rest);
    argv
}

/// Why: the cycle's single ledger call (#12301 wire-3).
/// What: see the module docs; on a skipped cycle it returns the last run's
/// failures so an open one stays in the `failing` set.
/// Test: `each_step_runs_once_rust_or_python`,
/// `failed_rust_step_alerts_and_the_cycle_goes_on`.
pub fn ledger_step(steps: &ScriptSteps<'_>, cfg: &Config, now: f64) -> ShimRun {
    if !steps.due(SHIM_STEP, SHIM_EVERY, now) {
        return ShimRun {
            failing: steps.shim_failing(),
            ..ShimRun::default()
        };
    }
    let mut run = process_rust_steps(steps, cfg, now);
    let py = run_ledger_shim_argv(steps, cfg, now, remainder_argv(steps, cfg, now));
    run.alerts.extend(py.alerts);
    run.failing.extend(py.failing);
    run.state = py.state;
    run.log.extend(py.log);
    steps.set_shim_failing(&run.failing);
    run
}

/// [`run_rust_steps`] with this process's environment, clock and home; the
/// dashboard steps read the host steps' environment instead (#12301 wire-3b).
fn process_rust_steps(steps: &ScriptSteps<'_>, cfg: &Config, now: f64) -> ShimRun {
    let env = |k: &str| std::env::var(k).ok();
    // A variable that is not UTF-8 is left out, never a panic.
    let environ: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let home = resolve_home(std::env::var_os("HOME"), passwd_home);
    let dir: Option<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let beside = |name: &str| {
        dir.as_ref()
            .map(|d| d.join(name).to_string_lossy().into_owned())
    };
    // il-cron's defaults are the Rust ports beside this binary, as in `trusty-architect-il-jobs`.
    let datg = beside("trusty-architect-il").into_iter().collect();
    let archive = beside("trusty-architect-il-jobs")
        .map(|j| vec![j, "il-archive".to_owned()])
        .unwrap_or_default();
    let deps = LedgerDeps {
        root: &cfg.root,
        env: &env,
        environ: &environ,
        clock: &SystemClock,
        alive: &live_pid,
        home: home.as_deref(),
        datg,
        archive,
    };
    // #12301 wire-3b: no host seam, no variable: the store is `<root>/local/owner-queue`.
    let none = |_: &str| -> Option<String> { None };
    let dash_env: &dyn Fn(&str) -> Option<String> = match steps.host() {
        Some(h) => h.env,
        None => &none,
    };
    let dash = DashDeps {
        env: dash_env,
        cwd: std::env::current_dir().unwrap_or_else(|_| cfg.root.clone()),
        clock: Arc::new(SystemClock),
    };
    let mut fp = RustFleetPoll::new(deps).with_dashboard(dash);
    let mut run = run_rust_steps(&mut fp, cfg, now);
    run.log = fp.take_written();
    run
}

/// Why: the Rust half of [`ledger_step`], over any [`FleetPoll`] (tests pass a fake).
/// What: runs [`RUST_STEPS`] once, dry in a shadow run; the steps' alerts
/// become [`ShimRun::alerts`] and each failed step one `ledger_shim` alert
/// (`step-<step>`) in [`ShimRun::failing`]. The log is the caller's.
/// Test: `rust_part_calls_only_the_rust_steps`.
pub fn run_rust_steps(fp: &mut dyn FleetPoll, cfg: &Config, now: f64) -> ShimRun {
    let shadow = cfg
        .shadow
        .then(|| cfg.shadow_dir().to_string_lossy().into_owned());
    // The Rust steps own no poll-state key.
    let mut state = Json::Obj(Vec::new());
    let mut run = ShimRun::default();
    let sup = cfg.supervisor.as_str();
    match run_steps(fp, now, &mut state, shadow.as_deref(), &RUST_STEPS) {
        Ok(ran) => {
            for row in &ran.alerts {
                match from_json(row) {
                    Some(a) => run.alerts.push(a),
                    None => {
                        let detail = "a ledger step alert lacks a field";
                        run.failing
                            .push(alert(SHIM_ALERT, "step-output", detail, sup, "", now));
                    }
                }
            }
            for (name, msg) in &ran.failures {
                let detail = format!("fleet-poll-ledger: {name} failed: {msg}");
                let key = format!("step-{name}");
                run.failing
                    .push(alert(SHIM_ALERT, &key, &detail, sup, "", now));
            }
        }
        Err(e) => {
            let detail = format!("ledger steps stopped: {e}");
            run.failing
                .push(alert(SHIM_ALERT, "step-log", &detail, sup, "", now));
        }
    }
    run
}

/// One `fleet-poll.alert` dict as an [`Alert`], its display kept.
fn from_json(row: &Json) -> Option<Alert> {
    let s = |k: &str| row.get(k).and_then(Json::as_str).map(str::to_owned);
    Some(Alert {
        ts: s("ts")?,
        session: s("session")?,
        pane: s("pane")?,
        kind: s("kind")?,
        fingerprint: s("fingerprint")?,
        detail: s("detail")?,
        display: s("display")?,
    })
}
