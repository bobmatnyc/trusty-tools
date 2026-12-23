//! The port of `il-cron.py`: the deterministic scheduler for Intent Ledger cadence jobs (SPEC-IL-01 section 4, #12294 W3e-2).
//!
//! Why: no cadence job may depend on the Architect's memory; a job that is
//! due runs at the next cycle, and a failing one is retried, then raised once.
//! What: [`step`] reads `jobs` and `sessions` from the schedule, gates on one
//! cycle per [`CYCLE_EVERY`] seconds (unless forced), runs each due job
//! ([`jobs::run_job`]: a builtin over every project of `sessions`, or a
//! shell-split argv), keeps per-job state in `il-cron-state.json` (written
//! in `json.dump`'s bytes with `.tmp` and rename) and returns the alerts.
//! A failed job is retried every cycle; the [`MAX_FAILS`]th failure raises
//! one alert and waits for its next period. Any error ends the cycle as one
//! `il-cron|error|<Class>` alert with the state not written. [`cli::run`] is
//! the command line.
//!
//! Departures from the script, each marked `// #12294:` at its site:
//! - a cron state or schedule that exists but does not load is an error
//!   alert: nothing runs and nothing is written (the script reads `{}`, so
//!   every job runs again, or none does, and the cycle stamp moves on);
//! - a job whose `due` or `every` is set but does not parse is not run and
//!   raises an `il-cron|<name>|config|<hour>` alert (the script runs it at
//!   once, or treats a bad period as a one-shot);
//! - a missing schedule is an `il-cron|error|ScheduleMissing` alert:
//!   nothing runs, the state is not stamped, and the command exits 1 (the
//!   script runs nothing silently and stamps `last_cycle`);
//! - a `state.json` whose size cannot be read (other than a missing file)
//!   fails `size-check`, and a `log.jsonl` that cannot be read (other than a
//!   missing file) fails `pilot-rescore` (the script skips or reads zero);
//! - `DATG_CMD` and `IL_ARCHIVE_CMD` default to the Rust ports
//!   (`trusty-architect-il` and `trusty-architect-il-jobs il-archive`) where
//!   the script runs its sibling Python scripts; a default path with no
//!   checkout and no variable refuses;
//! - the command line exits 1 when a cycle raised an error or config alert
//!   (the script exits 0 after printing it).
//!
//! Test: `tests/ilcron_parity.rs` (the frozen script's goldens) and
//! `tests/ilcron_fail_closed.rs`.

pub mod cli;
mod jobs;

use std::path::PathBuf;

use crate::ctxwatch::{CtxWatchError, iso, num, parse_iso_value};
use crate::il::Json;
use crate::pyjson_file::{LoadError, load};
use crate::pystr::{digit_value, is_digit};

/// Seconds between scheduler cycles (`CYCLE_EVERY`).
pub const CYCLE_EVERY: f64 = 3500.0;
/// Failures before a job gives up until its next period (`MAX_FAILS`).
pub const MAX_FAILS: i64 = 3;

/// An alert: `(fingerprint, detail)`.
pub type Alert = (String, String);

/// An exception the cycle does not catch: it becomes one error alert.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{class}: {text}")]
pub struct Crash {
    /// The exception class name.
    pub class: String,
    /// `str(e)`.
    pub text: String,
}

impl Crash {
    /// A crash of `class` with `text`.
    pub fn new(class: &str, text: impl Into<String>) -> Self {
        Self {
            class: class.to_owned(),
            text: text.into(),
        }
    }
}

impl From<CtxWatchError> for Crash {
    fn from(e: CtxWatchError) -> Self {
        match e {
            CtxWatchError::Caught { class, text } => Crash { class, text },
            CtxWatchError::Fatal { class, text } => Crash::new(class, text),
        }
    }
}

/// Python's `type(v).__name__` for a JSON value.
pub(crate) fn type_name(v: &Json) -> &'static str {
    match v {
        Json::Null => "NoneType",
        Json::Bool(_) => "bool",
        Json::Int(_) => "int",
        Json::Float(_) => "float",
        Json::Str(_) => "str",
        Json::Arr(_) => "list",
        Json::Obj(_) => "dict",
    }
}

/// `AttributeError: '<type>' object has no attribute 'get'`.
pub(crate) fn no_get(v: &Json) -> Crash {
    Crash::new(
        "AttributeError",
        format!("'{}' object has no attribute 'get'", type_name(v)),
    )
}

/// `x or []` iterated as the script does: the elements of a list, nothing
/// for a falsy value; anything else crashes as the script's loop does.
pub(crate) fn list_of(v: Option<&Json>) -> Result<&[Json], Crash> {
    match v {
        None => Ok(&[]),
        Some(Json::Arr(a)) => Ok(a),
        Some(v) if !v.truthy() => Ok(&[]),
        Some(Json::Obj(_) | Json::Str(_)) => Err(Crash::new(
            "AttributeError",
            "'str' object has no attribute 'get'",
        )),
        Some(v) => Err(Crash::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(v)),
        )),
    }
}

/// The script's paths, resolved by [`cli::run`].
#[derive(Debug, Clone)]
pub struct Paths {
    /// `IL_SCHEDULE`, else `<checkout>/local/il-schedule.json`.
    pub schedule: PathBuf,
    /// `IL_CRON_STATE`, else `<inbox>/il-cron-state.json` (`ARCHITECT_INBOX_DIR`,
    /// then `SUPERVISOR_INBOX_DIR`, then `<checkout>/inbox`).
    pub state: PathBuf,
    /// `IL_BRIEFS_DIR`, else `<checkout>/local/briefs`; `None` with neither.
    pub briefs: Option<PathBuf>,
}

/// What a cycle runs with.
pub struct Cx<'a> {
    /// The resolved paths.
    pub paths: &'a Paths,
    /// The datg command (`DATG_CMD` split, or the il port).
    pub datg: Vec<String>,
    /// The il-archive command (`IL_ARCHIVE_CMD` split, or the il-jobs verb).
    pub archive: Vec<String>,
    /// The children's environment.
    pub environ: &'a [(String, String)],
}

/// `parse_every(s)`: `(\d+)([mhd])` as seconds, else `None`.
pub fn parse_every(v: Option<&Json>) -> Option<f64> {
    let text = match v {
        Some(v) if v.truthy() => crate::ctxwatch::py_str(Some(v)),
        _ => return None,
    };
    let chars: Vec<char> = text.chars().collect();
    let (unit, digits) = chars.split_last()?;
    let mult = match unit {
        'm' => 60.0,
        'h' => 3600.0,
        'd' => 86400.0,
        _ => return None,
    };
    if digits.is_empty() || !digits.iter().all(|c| is_digit(*c)) {
        return None;
    }
    let n = digits
        .iter()
        .try_fold(0f64, |n, c| Some(n * 10.0 + f64::from(digit_value(*c)?)))?;
    Some(n * mult)
}

/// Why a job is not run: its own settings are wrong (#12294 departure).
#[derive(Debug)]
pub(crate) enum Due {
    /// The epoch the job is next due, or `None` when a one-shot finished.
    At(Option<f64>),
    /// A set `due` or `every` that does not parse: the alert text.
    Config(String),
}

/// `next_due(job, js)`.
fn next_due(job: &Json, js: &Json) -> Result<Due, Crash> {
    let every = parse_every(job.get("every"));
    // #12294: a set `every` or `due` that does not parse is a config error, never run now or once.
    if let Some(v) = job.get("every").filter(|v| v.truthy() && every.is_none()) {
        return Ok(Due::Config(format!("every {} does not parse", v.dump())));
    }
    let due = parse_iso_value(job.get("due"));
    if let Some(v) = job.get("due").filter(|v| v.truthy() && due.is_none()) {
        return Ok(Due::Config(format!("due {} does not parse", v.dump())));
    }
    if js.get("fails").is_some_and(Json::truthy) {
        return Ok(Due::At(Some(0.0)));
    }
    let (last_ok, gave_up) = (js.opt("last_ok"), js.opt("gave_up_at"));
    if last_ok.is_some() || gave_up.is_some() {
        let Some(every) = every else {
            return Ok(Due::At(None));
        };
        let base = last_ok.or(gave_up).unwrap_or(&Json::Null);
        return match num(base) {
            Some(b) => Ok(Due::At(Some(b + every))),
            None => Err(Crash::new(
                "TypeError",
                format!(
                    "unsupported operand type(s) for +: '{}' and 'int'",
                    type_name(base)
                ),
            )),
        };
    }
    Ok(Due::At(Some(due.filter(|d| *d != 0.0).unwrap_or(0.0))))
}

/// `cycle(sched, state, now, dry_run, force)`: run the due jobs; mutates `state`.
fn cycle(
    sched: &Json,
    state: &mut Json,
    now: f64,
    dry_run: bool,
    force: bool,
    cx: &Cx<'_>,
    out: &mut String,
) -> Result<Vec<Alert>, Crash> {
    let mut alerts = Vec::new();
    if state.get("jobs").is_none() {
        state.set("jobs", Json::Obj(Vec::new()));
    }
    let hour = || iso(now).map(|t| t[..13].to_owned());
    for job in list_of(sched.get("jobs"))? {
        if !matches!(job, Json::Obj(_)) {
            return Err(no_get(job));
        }
        let Some(name) = job.get("name").filter(|n| n.truthy()) else {
            continue;
        };
        if job.get("enabled") == Some(&Json::Bool(false)) {
            continue;
        }
        let name = crate::ctxwatch::py_str(Some(name));
        let jobs_state = state.get_mut("jobs").ok_or_else(|| no_get(&Json::Null))?;
        if !matches!(jobs_state, Json::Obj(_)) {
            return Err(Crash::new(
                "AttributeError",
                format!(
                    "'{}' object has no attribute 'setdefault'",
                    type_name(jobs_state)
                ),
            ));
        }
        if jobs_state.get(&name).is_none() {
            jobs_state.set(&name, crate::il::json::obj([("fails", Json::Int(0))]));
        }
        let js = jobs_state
            .get_mut(&name)
            .ok_or_else(|| no_get(&Json::Null))?;
        if !matches!(js, Json::Obj(_)) {
            return Err(no_get(js));
        }
        let due = match next_due(job, js)? {
            Due::At(None) => continue,
            Due::At(Some(d)) => d,
            Due::Config(why) => {
                // #12294: departure: a job with a bad `due`/`every` is never run; it alerts each cycle.
                alerts.push((
                    format!("il-cron|{name}|config|{}", hour()?),
                    format!("job {name} not run: {why}"),
                ));
                continue;
            }
        };
        if now < due && !force {
            continue;
        }
        if dry_run {
            out.push_str(&format!("  would run {name} (due {})\n", iso(due)?));
            continue;
        }
        let (ok, text) = jobs::run_job(job, &name, sched, now, cx)?;
        let head: String = text.chars().take(200).collect();
        js.set("last_run", Json::Float(now));
        js.set(
            "last_result",
            format!("{}: {head}", if ok { "ok" } else { "fail" }),
        );
        if ok {
            js.set("last_ok", Json::Float(now));
            js.set("fails", Json::Int(0));
        } else {
            let fails = match js.get("fails") {
                None => return Err(Crash::new("KeyError", "'fails'")),
                Some(Json::Int(n)) => Json::Int(n + 1),
                Some(Json::Float(f)) => Json::Float(f + 1.0),
                Some(Json::Bool(b)) => Json::Int(i64::from(*b) + 1),
                Some(v) => {
                    return Err(Crash::new(
                        "TypeError",
                        format!(
                            "can only concatenate {} (not \"int\") to {}",
                            type_name(v),
                            type_name(v)
                        ),
                    ));
                }
            };
            let gave_up = num(&fails).is_some_and(|f| f >= MAX_FAILS as f64);
            js.set("fails", fails);
            if gave_up {
                js.set("gave_up_at", Json::Float(now));
                js.set("fails", Json::Int(0));
                js.remove("last_ok");
                let tail: String = text.chars().take(150).collect();
                alerts.push((
                    format!("il-cron|{name}|{}", hour()?),
                    format!("job {name} failed {MAX_FAILS} times: {tail}"),
                ));
            }
        }
        if name == "pilot-rescore" && ok {
            alerts.push((
                format!("il-cron|{name}|done"),
                format!("pilot rescore done: {text}"),
            ));
        }
        if name == "size-check" && !ok {
            alerts.push((format!("il-cron|size|{}", hour()?), text));
        }
    }
    Ok(alerts)
}

/// A JSON file that may be missing: `Ok(None)` when it is, `Err` when it
/// exists but does not load.
fn load_optional(path: &std::path::Path) -> Result<Option<Json>, String> {
    match load(path) {
        Ok(v) => Ok(Some(v)),
        Err(LoadError::NotFound(_)) => Ok(None),
        Err(LoadError::Other(why)) => Err(format!("{} does not load ({why})", path.display())),
    }
}

/// `load_state()`: the cron state, `{}` when missing.
///
/// # Errors
/// #12294: a state that exists but does not load (the script reads `{}`).
pub fn load_state(paths: &Paths) -> Result<Json, Crash> {
    match load_optional(&paths.state) {
        Ok(Some(v)) => Ok(v),
        Ok(None) => Ok(Json::Obj(Vec::new())),
        // #12294: departure: fail closed on a cron state that does not load.
        Err(why) => Err(Crash::new("StateUnreadable", why)),
    }
}

/// `step(now, dry_run, force)`: the poller entry; it never fails, an error is one alert.
///
/// Why: the scheduler must never break its caller's loop, and must never
/// move its state forward past a failure (#12294 ruling: fail closed).
/// What: loads the schedule and the state, applies the hourly gate, runs
/// [`cycle`], and (unless `dry_run`) stamps `last_cycle` and saves the
/// state. Any [`Crash`] returns `[("il-cron|error|<Class>", "il-cron error <Class>: <text>")]`
/// with the state file as it was.
/// Test: `ilcron_goldens_replay_against_the_port`, `a_corrupt_cron_state_fails_closed`,
/// `a_missing_schedule_alerts_and_writes_no_state`.
pub fn step(now: f64, dry_run: bool, force: bool, cx: &Cx<'_>, out: &mut String) -> Vec<Alert> {
    match step_inner(now, dry_run, force, cx, out) {
        Ok(alerts) => alerts,
        Err(e) => vec![(
            format!("il-cron|error|{}", e.class),
            format!("il-cron error {}: {}", e.class, e.text),
        )],
    }
}

fn step_inner(
    now: f64,
    dry_run: bool,
    force: bool,
    cx: &Cx<'_>,
    out: &mut String,
) -> Result<Vec<Alert>, Crash> {
    let sched = match load_optional(&cx.paths.schedule) {
        Ok(Some(s)) => s,
        // #12294: departure: a missing schedule is an error alert; the state is not stamped.
        Ok(None) => {
            return Err(Crash::new(
                "ScheduleMissing",
                format!("{} is missing; no jobs run", cx.paths.schedule.display()),
            ));
        }
        // #12294: departure: fail closed on a schedule that exists but does not load.
        Err(why) => return Err(Crash::new("ScheduleUnreadable", why)),
    };
    if !matches!(sched, Json::Obj(_)) {
        return Err(no_get(&sched));
    }
    let mut state = load_state(cx.paths)?;
    if !matches!(state, Json::Obj(_)) {
        return Err(no_get(&state));
    }
    let last = match state.get("last_cycle") {
        None => 0.0,
        Some(v) => num(v).ok_or_else(|| {
            Crash::new(
                "TypeError",
                format!(
                    "unsupported operand type(s) for -: 'float' and '{}'",
                    type_name(v)
                ),
            )
        })?,
    };
    if !force && now - last < CYCLE_EVERY {
        return Ok(Vec::new());
    }
    let alerts = cycle(&sched, &mut state, now, dry_run, force, cx, out)?;
    if !dry_run {
        state.set("last_cycle", Json::Float(now));
        crate::ctxwatch::cli::save_json_atomic(&cx.paths.state, &state)?;
    }
    Ok(alerts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_every_reads_minutes_hours_days() {
        let j = |s: &str| Json::Str(s.into());
        assert_eq!(parse_every(Some(&j("90m"))), Some(5400.0));
        assert_eq!(parse_every(Some(&j("1h"))), Some(3600.0));
        assert_eq!(parse_every(Some(&j("7d"))), Some(604_800.0));
        assert_eq!(parse_every(Some(&j("weekly"))), None);
        assert_eq!(parse_every(Some(&j("h"))), None);
        assert_eq!(parse_every(Some(&Json::Int(5))), None);
        assert_eq!(parse_every(None), None);
    }

    #[test]
    fn next_due_follows_fails_then_last_ok_then_due() {
        let job = Json::parse(r#"{"name": "j", "every": "1h", "due": "2026-10-17T00:00Z"}"#)
            .expect("job");
        let fresh = Json::parse(r#"{"fails": 0}"#).expect("js");
        assert!(matches!(next_due(&job, &fresh), Ok(Due::At(Some(t))) if t == 1_792_195_200.0));
        let failed = Json::parse(r#"{"fails": 2, "last_ok": 5}"#).expect("js");
        assert!(matches!(next_due(&job, &failed), Ok(Due::At(Some(t))) if t == 0.0));
        let done = Json::parse(r#"{"fails": 0, "last_ok": 100}"#).expect("js");
        assert!(matches!(next_due(&job, &done), Ok(Due::At(Some(t))) if t == 3700.0));
        let once = Json::parse(r#"{"name": "j"}"#).expect("job");
        assert!(matches!(next_due(&once, &done), Ok(Due::At(None))));
        let bad = Json::parse(r#"{"name": "j", "due": "soon"}"#).expect("job");
        assert!(matches!(next_due(&bad, &fresh), Ok(Due::Config(_))));
    }
}
