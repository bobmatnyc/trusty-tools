//! #12301 wire-3: the cycle's ledger step, all ten steps in Rust.
//!
//! Why: the Python shim ran all ten ledger steps; Dt7 retired Decision F2,
//! so the steps moved into Rust. Since wire-3f the cycle starts no ledger
//! script: a live `factory_overdue` in Python next to one in Rust would type
//! a cue twice.
//! What: [`ledger_step`] keeps the script's cadence ([`SHIM_EVERY`] on the
//! [`ScriptSteps::due`] clock, which still makes it wait when the clocks
//! cannot be written) and its carried failures. When due it runs
//! [`RUST_STEPS`] through [`super::ledger_run::run_steps`] with
//! [`RustFleetPoll`]. A failed step is one `ledger_shim` alert in
//! [`ShimRun::failing`], fingerprint `step-<step>`; the other steps still
//! run. A shadow run is a dry run.
//! The store variables come from the host steps' environment seam
//! ([`ScriptSteps::host`]), none when the host steps are off; `exited_step`
//! runs `list_panes` over the cycle's own tmux. The steps own the three
//! state keys ([`super::ledger_shim::SHIM_STATE_KEYS`]): they are read from
//! the poll state, threaded through the steps, and the changed ones returned.
//! In a shadow cycle each step logs one [`super::ledger_trace::step_line`],
//! then [`SHADOW_TAP`] runs compute only and logs one
//! [`super::ledger_trace::tap_line`]; its alerts and its failure join the
//! cycle's, as the script's shadow run gave them. One
//! `ledger_trace::state_line` (the three keys after the steps) and one
//! `ledger_trace::live_line` (`ledger_probe::live_trace`) follow. A live
//! cycle logs none of them.
//! Test: `tests/ledger_cycle.rs` (`every_step_runs_once_in_rust`,
//! `rust_part_calls_only_the_rust_steps`,
//! `failed_rust_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_ledger_and_starts_no_job`),
//! `tests/ledger_dash_cycle.rs` (`failed_dashboard_step_alerts_and_the_cycle_goes_on`,
//! `shadow_cycle_writes_no_dashboard`), `tests/ledger_wire3c_cycle.rs`
//! (`rust_steps_thread_their_state_and_fire_once`,
//! `live_cycle_never_reaches_the_factory_tap`,
//! `factory_tap_in_shadow_writes_no_store_and_types_nothing`,
//! `cycle_merge_keeps_the_rust_state_keys`,
//! `factory_tap_error_is_the_tap_line_error_and_one_alert`),
//! `tests/ledger_wire3d.rs` (`shadow_cycle_logs_the_state_and_live_lines`),
//! `tests/ledger_factory_live.rs` (`live_cycle_runs_the_factory_step_in_rust`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::ledger_dash::DashDeps;
use super::ledger_factory_live::FactoryLive;
use super::ledger_fleet::{LedgerDeps, RustFleetPoll};
use super::ledger_probe::live_trace;
// #12301: the step list leaves the port through this module only.
pub(crate) use super::ledger_run::STEPS;
use super::ledger_run::{
    FleetPoll, LedgerRunError, Ran, changed_state, load_state, run_steps, shim_state,
};
use super::ledger_shim::{SHIM_ALERT, SHIM_EVERY, SHIM_STEP, ShimRun, shim_state_path};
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

/// The steps the cycle runs: all of them, in `fleet-poll.cycle` order.
// #12301 wire-3f: `factory_overdue` was the last one in Python.
pub const RUST_STEPS: [&str; 10] = STEPS;

/// The steps a shadow cycle runs after the others, dry and compute only,
/// logged as a tap line.
pub const SHADOW_TAP: [&str; 1] = ["factory_overdue"];

/// Why: the cycle's single ledger call (#12301 wire-3).
/// What: see the module docs; on a skipped cycle it returns the last run's
/// failures so an open one stays in the `failing` set.
/// Test: `every_step_runs_once_in_rust`,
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
    // #12301 wire-3d: shadow only.
    if cfg.shadow {
        let live = live_trace(&cfg.read_inbox, now);
        run.log.push(live_line(&live));
    }
    // #13834: logged here, so a cycle that then fails still shows it.
    if !steps.set_shim_failing(&run.failing) {
        let line = "ledger shim ERROR its failures were not saved; the next process reads old ones";
        run.log.push(line.to_owned());
    }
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
    // #12301 wire-3f: a shadow cycle gets no seam that could type a cue.
    if !cfg.shadow {
        fp = fp.with_factory_live(FactoryLive::new(steps.runner, cfg));
    }
    let mut run = run_rust_steps(&mut fp, cfg, now);
    run.log = fp.take_written();
    run
}

/// Why: the steps of [`ledger_step`], over any [`FleetPoll`] (tests pass a fake).
/// What: loads the [`super::ledger_shim::SHIM_STATE_KEYS`] of the poll
/// state, runs each of [`RUST_STEPS`] once over them (dry in a shadow run,
/// which also logs each step line); the steps' alerts become [`ShimRun::alerts`],
/// each failed step one `ledger_shim` alert (`step-<step>`) in
/// [`ShimRun::failing`], and the keys that changed [`ShimRun::state`]. A
/// shadow run leaves [`SHADOW_TAP`] to the end, over a scratch state, and
/// logs its tap line. A `log` that raises stops the run with one `step-log`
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
        done = shadow_tap(fp, now, dir, &mut run, sup);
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

/// Each of [`RUST_STEPS`] once, threading `state`; a shadow run logs its step
/// line and leaves out [`SHADOW_TAP`].
fn rust_steps(
    fp: &mut dyn FleetPoll,
    now: f64,
    state: &mut Json,
    shadow: Option<&str>,
    run: &mut ShimRun,
    sup: &str,
) -> Result<(), LedgerRunError> {
    for &name in &RUST_STEPS {
        if shadow.is_some() && SHADOW_TAP.contains(&name) {
            continue;
        }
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

/// Each of [`SHADOW_TAP`], dry, over a scratch state: one tap line, and its
/// alerts and failure into `run`.
// #12301 wire-3f: the Python remainder raised them until now; without them
// every live `factory_overdue` alert would differ from the shadow's.
fn shadow_tap(
    fp: &mut dyn FleetPoll,
    now: f64,
    dir: &str,
    run: &mut ShimRun,
    sup: &str,
) -> Result<(), LedgerRunError> {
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
        collect(run, &ran, sup, now);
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
