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
//! `step-<step>`; the other steps and the Python remainder still run. A
//! shadow run is a dry run for both parts.
//! #12301 wire-3b: `run_dashboard_updates` and `stale_tasks` join the Rust
//! steps; their store variables come from the host steps' environment seam
//! ([`ScriptSteps::host`]), none when the host steps are off.
//! #12301 wire-3c: `morning_brief`, `dream` and `exited_step` (which runs
//! `list_panes` over the cycle's own tmux) join the Rust steps, so
//! [`RUST_STEPS`] is no longer a prefix of [`STEPS`]: `factory_overdue`, the
//! one Python step, now runs after them (its alert comes later in the
//! cycle; the parity join is by identity). The Rust part owns the three
//! state keys ([`super::ledger_shim::SHIM_STATE_KEYS`]): it reads them from
//! the poll state the Python remainder reads, threads them through the
//! steps and returns the keys it changed; [`ledger_step`] adds the
//! remainder's changed keys on top. In a shadow cycle each Rust step logs
//! one [`super::ledger_trace::step_line`]; a live cycle logs none. A shadow
//! cycle also runs
//! [`SHADOW_TAP`] in Rust, compute only, and logs one
//! [`super::ledger_trace::tap_line`]; its alerts never join the cycle's.
//! #12301 wire-3d: a shadow cycle then logs one
//! `ledger_trace::state_line` (the three keys after the Rust
//! steps) and, after the Python remainder, one
//! `ledger_trace::live_line` (`ledger_probe::live_trace`);
//! the tap line carries the overdue sessions and the count of alert rows
//! that did not parse. A live cycle logs none of them.
//! Test: `tests/ledger_cycle.rs` (`each_step_runs_once_rust_or_python`,
//! `rust_part_calls_only_the_rust_steps`,
//! `failed_rust_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_ledger_and_starts_no_job`),
//! `tests/ledger_dash_cycle.rs` (`failed_dashboard_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_dashboard`), `tests/ledger_wire3c_cycle.rs`
//! (`rust_steps_thread_their_state_and_fire_once`,
//! `live_cycle_never_reaches_the_factory_tap`,
//! `factory_tap_in_shadow_writes_no_store_and_types_nothing`,
//! `cycle_merge_keeps_the_rust_state_keys`,
//! `factory_tap_error_is_the_tap_line_error_and_no_alert`),
//! `tests/ledger_wire3d.rs` (`shadow_cycle_logs_the_state_and_live_lines`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::ledger_dash::DashDeps;
use super::ledger_fleet::{LedgerDeps, RustFleetPoll};
use super::ledger_probe::live_trace;
// #12301: the step list leaves the port through this module only.
pub(crate) use super::ledger_run::STEPS;
use super::ledger_run::{
    FleetPoll, LedgerRunError, Ran, changed_state, load_state, run_steps, shim_state,
};
use super::ledger_shim::{
    SHIM_ALERT, SHIM_EVERY, SHIM_STEP, ShimRun, run_ledger_shim_argv, shim_argv, shim_state_path,
};
use super::ledger_trace::{TapTrace, live_line, state_line, step_line, tap_line};
use super::scripts::ScriptSteps;
use crate::SystemClock;
use crate::classify::{Alert, alert};
use crate::ctxwatch::cli::live_pid;
use crate::error::TmuxError;
use crate::il::json::Json;
use crate::poller::Config;
use crate::poller::host_steps::{passwd_home, resolve_home};
use crate::sched::shadow::EventKey;
use crate::tmux::{Permit, Tmux};

/// The steps that run in Rust, in [`STEPS`] order (`fleet-poll.cycle`).
// #12301 wire-3b: the two dashboard steps follow the four wire-3 steps.
// #12301 wire-3c: the daily and exited steps follow; `list_panes` runs
// inside `exited_step`, and `factory_overdue` (Python) now runs after them.
pub const RUST_STEPS: [&str; 9] = [
    "il_cron",
    "share_request",
    "reminder",
    "ctx_watch",
    "run_dashboard_updates",
    "stale_tasks",
    "morning_brief",
    "dream",
    "exited_step",
];

/// The steps a shadow cycle also runs in Rust, after [`RUST_STEPS`]: always
/// dry and compute only, logged as a tap line and never raised. Python keeps
/// the live run, so these stay in [`python_steps`] (#12301 wire-3c).
pub const SHADOW_TAP: [&str; 1] = ["factory_overdue"];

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
/// `failed_rust_step_alerts_and_the_cycle_goes_on`, `cycle_merge_keeps_the_rust_state_keys`.
pub fn ledger_step<T: Tmux + ?Sized>(
    steps: &ScriptSteps<'_>,
    cfg: &Config,
    now: f64,
    tmux: &T,
) -> ShimRun {
    if !steps.due(SHIM_STEP, SHIM_EVERY, now) {
        return ShimRun {
            failing: steps.shim_failing(),
            ..ShimRun::default()
        };
    }
    let mut run = process_rust_steps(steps, cfg, now, &ByRef(tmux));
    let py = run_ledger_shim_argv(steps, cfg, now, remainder_argv(steps, cfg, now));
    run.alerts.extend(py.alerts);
    run.failing.extend(py.failing);
    // #12301 wire-3c: each half returns only the keys it changed; the Rust
    // keys first, so a key the remainder did not return survives.
    run.state.extend(py.state);
    run.log.extend(py.log);
    // #12301 wire-3d: shadow only, after the remainder wrote its factory stamp.
    if cfg.shadow {
        let live = live_trace(&cfg.read_inbox, &cfg.shadow_dir(), now);
        run.log.push(live_line(&live));
    }
    steps.set_shim_failing(&run.failing);
    run
}

/// The cycle's `&T` as a sized [`Tmux`], so a `T: ?Sized` tmux reaches the
/// steps as `&dyn Tmux` (#12301 wire-3c).
struct ByRef<'t, T: ?Sized>(&'t T);

impl<T: Tmux + ?Sized> Tmux for ByRef<'_, T> {
    fn run(&self, args: &[&str]) -> Result<String, TmuxError> {
        self.0.run(args)
    }
    fn execute(&self, args: &[&str], permit: Permit) -> Result<String, TmuxError> {
        self.0.execute(args, permit)
    }
}

/// Why: the poller's il-cron runs the Rust ports beside this binary when
/// `DATG_CMD` / `IL_ARCHIVE_CMD` are unset, as `trusty-architect-il-jobs` does.
/// What: `(datg, archive)` for `dir`: `<dir>/trusty-architect-il datg` and
/// `<dir>/trusty-architect-il-jobs il-archive`; both empty (fail closed) with no `dir`.
/// Test: `il_cron_defaults_name_the_datg_program`.
fn il_cron_defaults(dir: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let Some(d) = dir else {
        return (Vec::new(), Vec::new());
    };
    let beside = |name: &str| d.join(name).to_string_lossy().into_owned();
    // #13693: the il port takes the program name (`datg`) first.
    let datg = vec![beside("trusty-architect-il"), "datg".to_owned()];
    let archive = vec![beside("trusty-architect-il-jobs"), "il-archive".to_owned()];
    (datg, archive)
}

/// [`run_rust_steps`] with this process's environment, clock and home, and
/// the cycle's `tmux`; the dashboard steps read the host steps' environment
/// instead (#12301 wire-3b).
fn process_rust_steps(steps: &ScriptSteps<'_>, cfg: &Config, now: f64, tmux: &dyn Tmux) -> ShimRun {
    let env = |k: &str| std::env::var(k).ok();
    // A variable that is not UTF-8 is left out, never a panic.
    let environ: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let home = resolve_home(std::env::var_os("HOME"), passwd_home);
    let dir: Option<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let (datg, archive) = il_cron_defaults(dir.as_deref());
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
    // #12301 wire-3c: `exited_step` lists panes over the cycle's tmux.
    let mut fp = RustFleetPoll::new(deps)
        .with_dashboard(dash)
        .with_tmux(tmux);
    let mut run = run_rust_steps(&mut fp, cfg, now);
    run.log = fp.take_written();
    run
}

/// Why: the Rust half of [`ledger_step`], over any [`FleetPoll`] (tests pass a fake).
/// What: loads the [`super::ledger_shim::SHIM_STATE_KEYS`] of the poll
/// state, runs each of [`RUST_STEPS`] once over them (dry in a shadow run,
/// which also logs each step line); the steps' alerts become [`ShimRun::alerts`],
/// each failed step one `ledger_shim` alert (`step-<step>`) in
/// [`ShimRun::failing`], and the keys that changed [`ShimRun::state`]. A
/// shadow run then runs [`SHADOW_TAP`] over a scratch state and logs its
/// tap line only. A `log` that raises stops the run with one `step-log`
/// alert and no state, as the script dies there. The log is the caller's.
/// Test: `rust_part_calls_only_the_rust_steps`,
/// `rust_steps_thread_their_state_and_fire_once`, `live_cycle_never_reaches_the_factory_tap`.
pub fn run_rust_steps(fp: &mut dyn FleetPoll, cfg: &Config, now: f64) -> ShimRun {
    let shadow = cfg
        .shadow
        .then(|| cfg.shadow_dir().to_string_lossy().into_owned());
    // #12301 wire-3c: the Rust steps own the three state keys.
    let mut state = shim_state(&load_state(&shim_state_path(cfg).to_string_lossy()));
    let before = state.clone();
    let mut run = ShimRun::default();
    let sup = cfg.supervisor.as_str();
    let mut done = rust_steps(fp, now, &mut state, shadow.as_deref(), &mut run, sup);
    // #12301 wire-3c: the tap runs in a shadow cycle only.
    if done.is_ok()
        && let Some(dir) = shadow.as_deref()
    {
        done = shadow_tap(fp, now, dir);
        // #12301 wire-3d: the three keys the Rust steps left, for the state parity.
        if done.is_ok() {
            done = fp
                .log(&state_line(&rust_state(&state)))
                .map_err(LedgerRunError::Log);
        }
    }
    if let Err(e) = done {
        let detail = format!("ledger steps stopped: {e}");
        run.failing
            .push(alert(SHIM_ALERT, "step-log", &detail, sup, "", now));
        return run;
    }
    for (k, v) in changed_state(&before, &state) {
        let v = crate::inbox::to_json(&crate::pyval::from_json(&v));
        run.state.insert(k, v);
    }
    run
}

/// Each of [`RUST_STEPS`] once, threading `state`; a shadow run logs its step line.
fn rust_steps(
    fp: &mut dyn FleetPoll,
    now: f64,
    state: &mut Json,
    shadow: Option<&str>,
    run: &mut ShimRun,
    sup: &str,
) -> Result<(), LedgerRunError> {
    for &name in &RUST_STEPS {
        let was = state.clone();
        let ran = run_steps(fp, now, state, shadow, &[name])?;
        // #12301: only the shadow parser reads step lines; a live cycle logs none.
        if shadow.is_some() {
            let changed = changed_state(&was, state);
            let keys: Vec<&str> = changed.iter().map(|(k, _)| k.as_str()).collect();
            fp.log(&step_line(name, ran.alerts.len(), &keys))
                .map_err(LedgerRunError::Log)?;
        }
        collect(run, &ran, sup, now);
    }
    Ok(())
}

/// Each of [`SHADOW_TAP`], dry, over a scratch state: one tap line, no alert.
fn shadow_tap(fp: &mut dyn FleetPoll, now: f64, dir: &str) -> Result<(), LedgerRunError> {
    for &name in &SHADOW_TAP {
        let mut scratch = Json::Obj(Vec::new());
        let ran = run_steps(fp, now, &mut scratch, Some(dir), &[name])?;
        let parsed: Vec<Alert> = ran.alerts.iter().filter_map(from_json).collect();
        // #12301 wire-3d: a row that lacks a field is counted, never dropped silently.
        let unparsed = (ran.alerts.len() - parsed.len()) as u64;
        let alerts = parsed
            .into_iter()
            .map(|a| EventKey {
                session: a.session,
                kind: a.kind,
                fingerprint: a.fingerprint,
            })
            .collect();
        let tap = TapTrace {
            step: name.to_owned(),
            error: ran.failures.first().map(|(_, m)| m.clone()),
            alerts,
            text: fp.take_would_send(),
            overdue: fp.take_overdue(),
            unparsed,
        };
        fp.log(&tap_line(&tap)).map_err(LedgerRunError::Log)?;
    }
    Ok(())
}

/// The `SHIM_STATE_KEYS` `state` has, as JSON values (#12301 wire-3d).
fn rust_state(state: &Json) -> serde_json::Map<String, serde_json::Value> {
    super::ledger_shim::SHIM_STATE_KEYS
        .iter()
        .filter_map(|k| {
            let v = state.get(k)?;
            Some((
                (*k).to_owned(),
                crate::inbox::to_json(&crate::pyval::from_json(v)),
            ))
        })
        .collect()
}

/// One step's alerts into `run.alerts`, its failure into `run.failing`.
fn collect(run: &mut ShimRun, ran: &Ran, sup: &str, now: f64) {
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

#[cfg(test)]
mod tests {
    use super::il_cron_defaults;
    use std::path::Path;

    /// #13693: the poller's default datg names the program; no dir fails closed.
    #[test]
    fn il_cron_defaults_name_the_datg_program() {
        let (datg, archive) = il_cron_defaults(Some(Path::new("/b")));
        assert_eq!(datg, ["/b/trusty-architect-il", "datg"]);
        assert_eq!(archive, ["/b/trusty-architect-il-jobs", "il-archive"]);
        assert_eq!(il_cron_defaults(None), (Vec::new(), Vec::new()));
    }
}
