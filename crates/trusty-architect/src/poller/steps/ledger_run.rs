//! #12301: the Rust port of `scripts/fleet-poll-ledger.py` (Architect
//! `a0c198320b`; the script's last commit is `ec0dd39e6c`, 2026-11-19).
//!
//! Why: the script runs ten `fleet-poll.py` steps once per poller cycle and
//! turns each failure into one stderr line and exit 1. Decision F2 (Architect,
//! 2026-12-07 19:17Z) kept the step bodies in Python; the Architect retired F2
//! on 2026-12-15 under owner decision Dt7 ("full removal in 2.0"). This port
//! keeps the script's own logic and reaches every step through [`FleetPoll`].
//! #12301 wire-3: the cycle runs it through [`super::ledger_cycle`], with
//! [`super::ledger_fleet::RustFleetPoll`] as the implementor for the steps
//! already in Rust ([`run_steps`]); the rest still run in the Python script.
//! What: [`main`] is the script's `main`: argparse, `--shadow` (make the dir,
//! log to `<dir>/ledger-shim.log`), [`load_state`], [`run`], then the stdout
//! object (alerts, changed [`SHIM_STATE_KEYS`]), one stderr line per failed
//! step and the exit code. [`run`] calls the steps in `fleet-poll.cycle` order,
//! forwards each step's log lines to `log`, and fails a step that raised or
//! logged a line holding `ERROR`. In a shadow run every step is dry,
//! `run_dashboard_updates` is skipped and the factory stamp goes to
//! `<dir>/factory-check.json`.
//! Behind the seam (each owner's last commit at `a0c198320b`): `fleet-poll.py`
//! `0d0d97f57a` (2026-12-07, CHANGING), `il-cron.py` `d0c7c6ba22`,
//! `ctx-watch.py` `71e3750c14`, `morning_brief.py` `1c4377ff92`,
//! `dream_catchup.py` `f0056a29b1`, `stale-tasks.py` `00edfe294b`,
//! `input-state.py` `8d222ee099`, `factory_tasks.py` `57cb71a473`
//! (2026-12-03, CHANGING), `share_requests.py` `612a09365e` (2026-12-07,
//! CHANGING); `runtime_selftest.py` `70c2828fc1` reads `factory-check.json`.
//! Test: `fleet_poll_ledger_golden_replays_against_the_port`,
//! `fleet_poll_ledger_golden_records_its_source`,
//! `fleet_poll_ledger_is_reached_only_through_the_ledger_cycle`.

use std::fs::File;
use std::io::Write as _;

use super::ledger_shim::SHIM_STATE_KEYS;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::classify::clean;
use crate::il::Json;
use crate::il::park::py_eq;
use crate::lifecycle::pyos::join;
use crate::poller::pyfmt::py_float;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{dumps, from_json, to_json};
use crate::writers::{Outcome, errno_text, os_class, outcome};

/// The script's name, argparse's `prog`.
pub const PROG: &str = "fleet-poll-ledger.py";

/// A Python exception: `type(e).__name__` and `str(e)`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{class}: {message}")]
pub struct Raised {
    /// `type(e).__name__`.
    pub class: String,
    /// `str(e)`.
    pub message: String,
}

/// What `fleet-poll.factory_overdue_alerts` returned.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Factory {
    /// The step's alerts.
    pub alerts: Vec<Json>,
    /// The rows of the first `factory_tasks.check` call that returned, each
    /// tuple as an array; `None` when no check call returned.
    pub checked: Option<Vec<Json>>,
}

/// A step's alerts, or the exception it raised.
pub type Alerts = Result<Vec<Json>, Raised>;

/// Why: the one seam the port reaches the ten steps through; Decision F2 kept
/// them in Python until Dt7 retired it (#12301 wire-3).
/// What: one method per `fleet-poll.py` name the script touches, with the
/// Python call's arguments. A step's own log lines are not written: the
/// implementor keeps them and hands them over in [`FleetPoll::take_logged`],
/// and the port writes each through [`FleetPoll::log`], as the script's
/// `capture` wrapper does. A Python exception comes back as [`Raised`].
/// Test: `fleet_poll_ledger_golden_replays_against_the_port`.
pub trait FleetPoll {
    /// `il_cron_alerts(now, dry_run)`.
    fn il_cron_alerts(&mut self, now: f64, dry_run: bool) -> Alerts;
    /// `share_request_alerts(now, dry_run)`.
    fn share_request_alerts(&mut self, now: f64, dry_run: bool) -> Alerts;
    /// `reminder_alerts(now, dry_run)`.
    fn reminder_alerts(&mut self, now: f64, dry_run: bool) -> Alerts;
    /// `ctx_watch_alerts(now, dry_run)`.
    fn ctx_watch_alerts(&mut self, now: f64, dry_run: bool) -> Alerts;
    /// `run_dashboard_updates()`; its return value is unused.
    fn run_dashboard_updates(&mut self) -> Result<(), Raised>;
    /// `stale_task_alerts(now)`.
    fn stale_task_alerts(&mut self, now: f64) -> Alerts;
    /// `factory_overdue_alerts(now, dry_run=dry_run)`, recording the rows of
    /// its first `factory_tasks.check` call in [`Factory::checked`].
    fn factory_overdue_alerts(&mut self, now: f64, dry_run: bool) -> Result<Factory, Raised>;
    /// `morning_brief_alerts(state, now)`; it may change `state`.
    fn morning_brief_alerts(&mut self, state: &mut Json, now: f64) -> Alerts;
    /// `dream_alerts(state, now)`; it may change `state`.
    fn dream_alerts(&mut self, state: &mut Json, now: f64) -> Alerts;
    /// `list_panes()`: the pane dicts as an array.
    fn list_panes(&mut self) -> Result<Json, Raised>;
    /// `exited_step(state, panes, now, dry_run)`; it may change `state`.
    fn exited_step(&mut self, state: &mut Json, panes: &Json, now: f64, dry_run: bool) -> Alerts;
    /// The lines the calls since the last take passed to `log`, in order.
    fn take_logged(&mut self) -> Vec<String>;
    /// `log(msg)`: the original logger, writing to `LOG`.
    ///
    /// # Errors
    /// The exception `log` raised (an unwritable `LOG`).
    fn log(&mut self, msg: &str) -> Result<(), Raised>;
    /// `fleet-poll.LOG = path`.
    fn set_log_path(&mut self, path: &str);
    /// `fleet-poll.STATE`, the default `--state`.
    fn state_path(&self) -> String;
    /// The `(session, cue)` pairs the last `factory_overdue_alerts` call
    /// would have typed, emptied; none unless the implementor computes them.
    // #12301 wire-3c: the shadow tap's text (`ledger_cycle::SHADOW_TAP`).
    fn take_would_send(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The overdue sessions the last `factory_overdue_alerts` call found,
    /// emptied; none unless the implementor computes them.
    // #12301 wire-3d: the shadow tap's overdue set, for the per-step parity.
    fn take_overdue(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// The ten steps in `fleet-poll.cycle` order, by the names the script prints.
pub const STEPS: [&str; 10] = [
    "il_cron",
    "share_request",
    "reminder",
    "ctx_watch",
    "run_dashboard_updates",
    "stale_tasks",
    "factory_overdue",
    "morning_brief",
    "dream",
    "exited_step",
];

/// A run that stops, as the script dies with a traceback (exit 1, no stdout).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerRunError {
    /// `log` raised while a line was written.
    #[error("{0}")]
    Log(Raised),
    /// `os.makedirs(--shadow)` failed.
    #[error("{0}")]
    Shadow(Raised),
}

/// One run's alerts and its failures as `(step, cleaned first ERROR line)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ran {
    /// Every alert of the steps that returned, in step order.
    pub alerts: Vec<Json>,
    /// One entry per failed step.
    pub failures: Vec<(String, String)>,
}

/// An `OSError` on `path` as Python names it.
fn os_raised(e: &std::io::Error, path: &str) -> Raised {
    Raised {
        class: os_class(e).to_owned(),
        message: errno_text(e, path),
    }
}

/// Calls step `name`; `shadow` is the `--shadow` dir (a dry run when set).
fn call(
    fp: &mut dyn FleetPoll,
    name: &str,
    now: f64,
    state: &mut Json,
    shadow: Option<&str>,
) -> Alerts {
    let dry = shadow.is_some();
    match name {
        "il_cron" => fp.il_cron_alerts(now, dry),
        "share_request" => fp.share_request_alerts(now, dry),
        "reminder" => fp.reminder_alerts(now, dry),
        "ctx_watch" => fp.ctx_watch_alerts(now, dry),
        "run_dashboard_updates" => {
            // The ingest writes the dashboard store and has no dry-run form.
            if !dry {
                fp.run_dashboard_updates()?;
            }
            Ok(Vec::new())
        }
        "stale_tasks" => fp.stale_task_alerts(now),
        "factory_overdue" => factory_step(fp, now, shadow),
        "morning_brief" => fp.morning_brief_alerts(state, now),
        "dream" => fp.dream_alerts(state, now),
        _ => {
            let panes = fp.list_panes()?;
            fp.exited_step(state, &panes, now, dry)
        }
    }
}

/// `_factory_step`: live, the plain call; in a shadow run a dry call, then the
/// stamp from the first check's rows in `<shadow>/factory-check.json`.
fn factory_step(fp: &mut dyn FleetPoll, now: f64, shadow: Option<&str>) -> Alerts {
    let Some(dir) = shadow else {
        return Ok(fp.factory_overdue_alerts(now, false)?.alerts);
    };
    let out = fp.factory_overdue_alerts(now, true)?;
    if let Some(rows) = &out.checked {
        let path = join(dir, "factory-check.json");
        // The file opens before the rows are read, as `with open(...)` does.
        let mut f = File::create(&path).map_err(|e| os_raised(&e, &path))?;
        let overdue = rows.iter().map(second).collect::<Result<Vec<_>, _>>()?;
        let stamp = PyValue::Dict(vec![
            ("ts".to_owned(), PyValue::Float(now)),
            ("overdue".to_owned(), PyValue::List(overdue)),
            ("sends".to_owned(), PyValue::Dict(Vec::new())),
        ]);
        f.write_all(dumps(&stamp, None, true).as_bytes())
            .map_err(|e| os_raised(&e, &path))?;
    }
    Ok(out.alerts)
}

/// `r[1]` of one check row (a tuple).
fn second(row: &Json) -> Result<PyValue, Raised> {
    match row.as_arr() {
        Some(r) if r.len() > 1 => Ok(from_json(&r[1])),
        _ => Err(Raised {
            class: "IndexError".to_owned(),
            message: "tuple index out of range".to_owned(),
        }),
    }
}

/// Why: the script's `run`; one step's failure must never stop the others.
/// What: calls each of [`STEPS`] once, writes the step's log lines (and, when
/// it raised, `<step> ERROR <Class>: <message>`) through `log`, keeps the
/// alerts of a step that returned, and records a failure for a step with a
/// line holding `ERROR`, as `clean` of the first such line.
/// Test: `fleet_poll_ledger_golden_replays_against_the_port` (`one-raises`,
/// `one-logs-error`, `several-fail`).
///
/// # Errors
/// [`LedgerRunError::Log`] when `log` raises; the script dies there.
pub fn run(
    fp: &mut dyn FleetPoll,
    now: f64,
    state: &mut Json,
    shadow: Option<&str>,
) -> Result<Ran, LedgerRunError> {
    run_steps(fp, now, state, shadow, &STEPS)
}

/// Why: the cycle runs the steps already in Rust, and only those (#12301 wire-3).
/// What: [`run`] over `names` (each one of [`STEPS`]), in the order given.
/// Test: `ledger_steps_replay_the_frozen_wrappers`,
/// `rust_part_calls_only_the_rust_steps`.
///
/// # Errors
/// [`LedgerRunError::Log`] when `log` raises.
pub fn run_steps(
    fp: &mut dyn FleetPoll,
    now: f64,
    state: &mut Json,
    shadow: Option<&str>,
    names: &[&str],
) -> Result<Ran, LedgerRunError> {
    let mut ran = Ran::default();
    // #12301: a subset of the steps; `run` passes all ten.
    for &name in names {
        let got = call(fp, name, now, state, shadow);
        let mut lines = fp.take_logged();
        for line in &lines {
            fp.log(line).map_err(LedgerRunError::Log)?;
        }
        match got {
            Ok(alerts) => ran.alerts.extend(alerts),
            Err(e) => {
                let line = format!("{name} ERROR {e}");
                fp.log(&line).map_err(LedgerRunError::Log)?;
                lines.push(line);
            }
        }
        if let Some(first) = lines.iter().find(|l| l.contains("ERROR")) {
            ran.failures.push((name.to_owned(), clean(first)));
        }
    }
    Ok(ran)
}

/// Why: the script's `load_state`; a bad state file must not stop the steps.
/// What: the file's JSON object as Python's `json.load` reads it (`NaN`, big
/// integers, a repeated key's last value); an empty object when it cannot be
/// read, is not UTF-8, is not JSON or is not an object.
/// Test: `fleet_poll_ledger_golden_replays_against_the_port` (`state-*`).
pub fn load_state(path: &str) -> Json {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Json::Obj(Vec::new());
    };
    match loads(&text) {
        Ok(v @ PyValue::Dict(_)) => to_json(&v),
        _ => Json::Obj(Vec::new()),
    }
}

/// Why: the steps own [`SHIM_STATE_KEYS`] of `poll-state.json`; the
/// script's `main` and the Rust cycle hand them over the same way (#12301 wire-3c).
/// What: those keys of `full`, in that order; an absent key stays absent.
/// Test: `rust_steps_thread_their_state_and_fire_once`.
pub fn shim_state(full: &Json) -> Json {
    Json::Obj(
        SHIM_STATE_KEYS
            .iter()
            .filter_map(|k| full.get(k).map(|v| ((*k).to_owned(), v.clone())))
            .collect(),
    )
}

/// Why: only the keys a run changed go back to the poller, so a key no step
/// moved is never rewritten (#12301 wire-3c).
/// What: each [`SHIM_STATE_KEYS`] key of `after` that differs from `before`
/// by `py_eq`, in that order; a key that was absent reads as `None`, as
/// `before.get(k)` does.
/// Test: `rust_steps_thread_their_state_and_fire_once`,
/// `fleet_poll_ledger_golden_replays_against_the_port`.
pub fn changed_state(before: &Json, after: &Json) -> Vec<(String, Json)> {
    SHIM_STATE_KEYS
        .iter()
        .filter_map(|k| {
            let v = after.get(k)?;
            let changed = before
                .get(k)
                .map_or(!matches!(v, Json::Null), |was| !py_eq(v, was));
            changed.then(|| ((*k).to_owned(), v.clone()))
        })
        .collect()
}

/// The parser's options, in `add_argument` order.
const OPTS: [Opt; 4] = [
    HELP,
    Opt {
        long: "--state",
        short: None,
        value: true,
    },
    Opt {
        long: "--shadow",
        short: None,
        value: true,
    },
    Opt {
        long: "--now",
        short: None,
        value: true,
    },
];

fn usage() -> String {
    argparse::usage(PROG, "[-h] [--state STATE] [--shadow DIR] [--now NOW]")
}

/// The `-h` text.
fn help() -> String {
    format!(
        "{}\nThe ledger-bound fleet-poll steps, once.\n\noptions:\n  \
         -h, --help     show this help message and exit\n  \
         --state STATE  poll-state.json to read the step keys from (read only)\n  \
         --shadow DIR   shadow run: write only under DIR, send nothing\n  \
         --now NOW      cycle time (epoch seconds); default now\n",
        usage()
    )
}

/// Why: the drop-in for the script's command line (#12301).
/// What: parses `args` (argv after the program name) like argparse, runs the
/// steps through `fp` at `--now` (else `wall_now`) and returns the streams and
/// exit code. A crash is exit 1 with the traceback's last line on stderr.
/// Test: `fleet_poll_ledger_golden_replays_against_the_port`.
pub fn main(args: &[String], fp: &mut dyn FleetPoll, wall_now: f64) -> Outcome {
    let check = |i: usize, v: &str| match (i, py_float(v)) {
        (3, None) => Err(format!(
            "argument --now: invalid float value: {}",
            py_repr(v)
        )),
        _ => Ok(()),
    };
    let a = match argparse::parse_checked(args, &OPTS, false, &check) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(help(), String::new(), 0),
        Parsed::Error(msg) => {
            return outcome(String::new(), argparse::error(&usage(), PROG, &msg), 2);
        }
    };
    let now = a.values[3]
        .as_deref()
        .and_then(py_float)
        .unwrap_or(wall_now);
    // `--shadow ""` is falsy in the script: a live run.
    let shadow = a.values[2].clone().filter(|s| !s.is_empty());
    match finish(fp, now, a.values[1].clone(), shadow.as_deref()) {
        Ok(out) => out,
        Err(e) => outcome(String::new(), format!("{e}\n"), 1),
    }
}

/// The script's `main` after argparse.
fn finish(
    fp: &mut dyn FleetPoll,
    now: f64,
    state_arg: Option<String>,
    shadow: Option<&str>,
) -> Result<Outcome, LedgerRunError> {
    if let Some(dir) = shadow {
        std::fs::create_dir_all(dir).map_err(|e| LedgerRunError::Shadow(os_raised(&e, dir)))?;
        fp.set_log_path(&join(dir, "ledger-shim.log"));
    }
    // #12301 wire-3c: the load and diff the Rust cycle shares.
    let mut state = shim_state(&load_state(&state_arg.unwrap_or_else(|| fp.state_path())));
    let before = state.clone();
    let ran = run(fp, now, &mut state, shadow)?;
    let changed = changed_state(&before, &state);
    let doc = Json::Obj(vec![
        ("alerts".to_owned(), Json::Arr(ran.alerts)),
        ("state".to_owned(), Json::Obj(changed)),
    ]);
    let mut stdout = dumps(&from_json(&doc), None, false);
    stdout.push('\n');
    let stderr: String = ran
        .failures
        .iter()
        .map(|(name, msg)| format!("fleet-poll-ledger: {name} failed: {msg}\n"))
        .collect();
    let code = i32::from(!ran.failures.is_empty());
    Ok(outcome(stdout, stderr, code))
}
