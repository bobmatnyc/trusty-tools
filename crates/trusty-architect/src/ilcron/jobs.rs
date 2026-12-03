//! The il-cron jobs: the builtins and the shell command runner (#12294 W3e-2).
//!
//! Why: each builtin acts on every project of the schedule's `sessions`, each
//! datg / il-archive child reading its own entry's state directory.
//! What: [`run_job`] dispatches `builtin:<prune|rotate|size-check|pilot-rescore>`
//! or a `shlex`-split argv; [`run`] is the script's bounded subprocess
//! (`(ok, output tail)`, a spawn failure or timeout is a failure).
//! Test: `ilcron_goldens_replay_against_the_port`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::{Crash, Cx, list_of, no_get, type_name};
use crate::ctxwatch::{datg_env, entry_dir, iso, state_path_for};
use crate::il::Json;
use crate::poller::pyfmt::py_int_text;
use crate::pystr::{py_repr, strip};

/// `JOB_TIMEOUT`.
const JOB_TIMEOUT: Duration = Duration::from_secs(300);
/// The default size bar (`SIZE_WARN`).
const SIZE_WARN: i64 = 8 * 1024;

/// `run(argv, env)`: `(ok, the last 300 characters of stdout + stderr, stripped)`.
pub(crate) fn run(argv: &[String], env: &[(String, String)]) -> Result<(bool, String), Crash> {
    let Some(prog) = argv.first() else {
        return Err(Crash::new("IndexError", "list index out of range"));
    };
    let mut c = std::process::Command::new(prog);
    c.args(&argv[1..]).env_clear().envs(env.iter().cloned());
    let done = match crate::process::run_bounded(c, JOB_TIMEOUT) {
        Ok(d) => d,
        Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
            let class = crate::writers::os_class(&e);
            return Ok((
                false,
                format!("{class}: {}", crate::writers::errno_text(&e, prog)),
            ));
        }
        Err(crate::process::RunFailure::Timeout) => {
            let list: Vec<String> = argv.iter().map(|a| py_repr(a)).collect();
            return Ok((
                false,
                format!(
                    "TimeoutExpired: Command '[{}]' timed out after 300 seconds",
                    list.join(", ")
                ),
            ));
        }
    };
    let mut text = String::from_utf8_lossy(&done.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&done.stderr));
    let t = strip(&text);
    let n = t.chars().count();
    Ok((
        done.status.success(),
        t.chars().skip(n.saturating_sub(300)).collect(),
    ))
}

/// `entry[key]` as text: `KeyError` when missing; a non-string crashes as the script's join would.
fn field(e: &Json, key: &str) -> Result<String, Crash> {
    match e.get(key) {
        None => Err(Crash::new("KeyError", py_repr(key))),
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(v) => Ok(crate::ctxwatch::py_str(Some(v))),
    }
}

/// `each_project(sched)`: the `sessions` entries with a truthy `project`.
fn each_project(sched: &Json) -> Result<Vec<&Json>, Crash> {
    let mut out = Vec::new();
    for e in list_of(sched.get("sessions"))? {
        if !matches!(e, Json::Obj(_)) {
            return Err(no_get(e));
        }
        if e.get("project").is_some_and(Json::truthy) {
            out.push(e);
        }
    }
    Ok(out)
}

/// `initialized(e)`: the entry's `state.json` is a file.
fn initialized(e: &Json) -> Result<bool, Crash> {
    Ok(state_path_for(e)?.is_file())
}

/// A datg / il-archive child of entry `e`: `cmd + args` with `DATG_STATE_DIR` set.
fn child(cmd: &[String], args: &[String], e: &Json, cx: &Cx<'_>) -> Result<(bool, String), Crash> {
    if cmd.is_empty() {
        return Err(Crash::new("IndexError", "list index out of range"));
    }
    let env = datg_env(e, cx.environ.iter().cloned())?;
    let argv: Vec<String> = cmd.iter().chain(args).cloned().collect();
    run(&argv, &env)
}

/// `job_over_projects(sched, verb)`.
fn over_projects(sched: &Json, verb: &str, cx: &Cx<'_>) -> Result<(bool, String), Crash> {
    let (mut fails, mut skipped, mut n) = (Vec::new(), Vec::new(), 0);
    for e in each_project(sched)? {
        if !initialized(e)? {
            skipped.push(format!("skipped {}: not initialized", field(e, "name")?));
            continue;
        }
        n += 1;
        let args = [
            "--project".to_owned(),
            field(e, "project")?,
            verb.to_owned(),
        ];
        let (ok, out) = child(&cx.datg, &args, e, cx)?;
        if !ok {
            fails.push(format!("{}: {out}", field(e, "name")?));
        }
    }
    let ok = fails.is_empty();
    if ok {
        fails.push(format!("{verb} ok on {n} projects"));
    }
    fails.extend(skipped);
    Ok((ok, fails.join("; ")))
}

/// `job_archive_ledgers(sched)`: `il-archive pm-ledger prune` per initialized project.
fn archive_ledgers(sched: &Json, cx: &Cx<'_>) -> Result<(bool, String), Crash> {
    let (mut fails, mut n) = (Vec::new(), 0);
    for e in each_project(sched)? {
        if !initialized(e)? {
            continue;
        }
        n += 1;
        let args = ["pm-ledger", "prune", "--project"].map(str::to_owned);
        let mut args = args.to_vec();
        args.push(field(e, "project")?);
        let (ok, out) = child(&cx.archive, &args, e, cx)?;
        if !ok {
            fails.push(format!("pm-ledger {}: {out}", field(e, "name")?));
        }
    }
    let ok = fails.is_empty();
    if ok {
        fails.push(format!("pm-ledger prune ok on {n} projects"));
    }
    Ok((ok, fails.join("; ")))
}

/// `job_prune(sched, now)`: datg prune, il-archive dashboard prune, the ledgers.
fn prune(sched: &Json, cx: &Cx<'_>) -> Result<(bool, String), Crash> {
    let (ok, out) = over_projects(sched, "prune", cx)?;
    if cx.archive.is_empty() {
        return Err(Crash::new("IndexError", "list index out of range"));
    }
    let argv: Vec<String> = cx
        .archive
        .iter()
        .cloned()
        .chain(["dashboard".into(), "prune".into()])
        .collect();
    let (ok2, out2) = run(&argv, cx.environ)?;
    let (ok3, out3) = archive_ledgers(sched, cx)?;
    let mid = if ok2 {
        String::new()
    } else {
        format!("il-archive: {out2}")
    };
    let parts: Vec<String> = [out, mid, out3]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect();
    Ok((ok && ok2 && ok3, parts.join("; ")))
}

/// Python `int(v)` for `size_bar`.
fn int_of(v: &Json) -> Result<i64, Crash> {
    match v {
        Json::Int(n) => Ok(*n),
        Json::Bool(b) => Ok(i64::from(*b)),
        Json::Float(f) if f.is_nan() => Err(Crash::new(
            "ValueError",
            "cannot convert float NaN to integer",
        )),
        Json::Float(f) if f.is_infinite() => Err(Crash::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Json::Float(f) => Ok(f.trunc() as i64),
        Json::Str(s) => py_int_text(s)
            .map(|t| {
                t.parse().unwrap_or(if t.starts_with('-') {
                    i64::MIN
                } else {
                    i64::MAX
                })
            })
            .ok_or_else(|| {
                Crash::new(
                    "ValueError",
                    format!("invalid literal for int() with base 10: {}", py_repr(s)),
                )
            }),
        other => Err(Crash::new(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                type_name(other)
            ),
        )),
    }
}

/// `size_where(path)`: `datg.size_report` of the file, `""` when it does not read as JSON.
fn size_where(path: &Path) -> String {
    match crate::pyjson_file::load(path) {
        Ok(st @ Json::Obj(_)) => crate::il::size::size_report(&st, 3),
        _ => String::new(),
    }
}

/// `job_size_check(sched, now)`.
fn size_check(sched: &Json) -> Result<(bool, String), Crash> {
    let (mut big, mut unread) = (Vec::new(), Vec::new());
    for e in each_project(sched)? {
        let path = state_path_for(e)?;
        let size = match std::fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            // #12294: departure: a size that cannot be read fails the check (the script skips it).
            Err(err) => {
                let shown = path.to_string_lossy();
                unread.push(format!(
                    "{} size unreadable ({shown}): {}",
                    field(e, "name")?,
                    crate::writers::errno_text(&err, &shown)
                ));
                continue;
            }
        };
        let bar = match e.get("size_bar").filter(|v| v.truthy()) {
            Some(v) => int_of(v)?,
            None => SIZE_WARN,
        };
        if i128::from(size) > i128::from(bar) {
            let where_ = size_where(&path);
            let mut line = format!("{} {size}B ({})", field(e, "name")?, path.display());
            if !where_.is_empty() {
                line.push_str(&format!(" [{where_}]"));
            }
            big.push(line);
        }
    }
    let mut parts = Vec::new();
    if !big.is_empty() {
        parts.push(format!(
            "state.json over its size bar (8 KB default, per-session size_bar), close or shorten what is named: {}",
            big.join("; ")
        ));
    }
    parts.extend(unread);
    if parts.is_empty() {
        return Ok((true, "all within size bars".into()));
    }
    Ok((false, parts.join("; ")))
}

/// `read_log(path)`: the event of each JSON line (`ev` or `kind`); a missing file is empty.
///
/// # Errors
/// `Ok(Err(text))` (#12294: a log that exists but cannot be read fails the
/// job); a line that is JSON but not an object, or an unhashable event, crashes as in the script.
fn read_log(path: &Path) -> Result<Result<Vec<Json>, String>, Crash> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ok(Vec::new())),
        // #12294: departure: an unreadable log fails pilot-rescore (the script counts zero).
        Err(e) => {
            let shown = path.to_string_lossy();
            return Ok(Err(format!(
                "cannot read {shown}: {}",
                crate::writers::errno_text(&e, &shown)
            )));
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| {
        Crash::new(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode {}", path.display()),
        )
    })?;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = Vec::new();
    for line in text.split_inclusive('\n') {
        let Ok(d) = Json::parse(line.trim_end_matches('\n')) else {
            continue;
        };
        if !matches!(d, Json::Obj(_)) {
            return Err(no_get(&d));
        }
        let ev = [d.get("ev"), d.get("kind")]
            .into_iter()
            .find(|v| v.is_some_and(Json::truthy))
            .flatten()
            .or_else(|| d.get("kind"))
            .cloned()
            .unwrap_or(Json::Null);
        if matches!(ev, Json::Arr(_) | Json::Obj(_)) {
            return Err(Crash::new(
                "TypeError",
                format!("unhashable type: '{}'", type_name(&ev)),
            ));
        }
        out.push(ev);
    }
    Ok(Ok(out))
}

/// The pilot table's columns, in order.
const COLUMNS: [&str; 5] = [
    "escalated",
    "drift",
    "hook_warning",
    "hook_block",
    "stale_il",
];

/// `job_pilot_rescore(sched, now)`: writes `<briefs>/<date>-t08-pilot-rescore.md`.
fn pilot_rescore(sched: &Json, now: f64, cx: &Cx<'_>) -> Result<(bool, String), Crash> {
    let mut rows = Vec::new();
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for e in each_project(sched)? {
        let d = entry_dir(e)?;
        let evs = match read_log(&d.join("log.jsonl"))? {
            Ok(evs) => evs,
            Err(why) => return Ok((false, why)),
        };
        let mut count: BTreeMap<String, i64> = BTreeMap::new();
        for ev in evs {
            if let Json::Str(s) = ev {
                *count.entry(s).or_default() += 1;
            }
        }
        let size = std::fs::metadata(d.join("state.json"))
            .ok()
            .map(|m| m.len());
        for (k, v) in &count {
            *totals.entry(k.clone()).or_default() += v;
        }
        rows.push((field(e, "name")?, count, size));
    }
    let Some(briefs) = cx.paths.briefs.as_ref() else {
        // #12294: departure: no checkout and no IL_BRIEFS_DIR refuses (the script writes under its checkout).
        return Err(Crash::new(
            "NoCheckout",
            "no Architect checkout and IL_BRIEFS_DIR is not set",
        ));
    };
    std::fs::create_dir_all(briefs).map_err(|e| os_crash(&e, briefs))?;
    let stamp = iso(now)?;
    let path = briefs.join(format!("{}-t08-pilot-rescore.md", &stamp[..10]));
    let mut lines = vec![
        format!("# T08 pilot rescore (il-cron), {stamp}"),
        String::new(),
        "Measures from each project's log.jsonl and state.json. Block-mode false blocks need a manual read of the `hook_block` lines; the count is only the candidate set.".to_owned(),
        String::new(),
        "| Session | escalated | drift | hook_warning | hook_block | stale_il | state.json bytes |".to_owned(),
        "| --- | --- | --- | --- | --- | --- | --- |".to_owned(),
    ];
    for (name, c, size) in &rows {
        let cells: Vec<String> = COLUMNS
            .iter()
            .map(|k| c.get(*k).copied().unwrap_or(0).to_string())
            .collect();
        let size = size.map_or_else(|| "n/a".to_owned(), |s| s.to_string());
        lines.push(format!("| {name} | {} | {size} |", cells.join(" | ")));
    }
    let t = |k: &str| totals.get(k).copied().unwrap_or(0);
    lines.push(String::new());
    lines.push(format!(
        "Totals: escalated {}, drift {}, hook_warning {}, hook_block {}.",
        t("escalated"),
        t("drift"),
        t("hook_warning"),
        t("hook_block")
    ));
    std::fs::write(&path, format!("{}\n", lines.join("\n"))).map_err(|e| os_crash(&e, &path))?;
    Ok((true, format!("wrote {}", path.display())))
}

fn os_crash(e: &std::io::Error, path: &Path) -> Crash {
    let shown = path.to_string_lossy();
    Crash::new(
        crate::writers::os_class(e),
        crate::writers::errno_text(e, &shown),
    )
}

/// `run_job(job, sched, now)`.
pub(crate) fn run_job(
    job: &Json,
    name: &str,
    sched: &Json,
    now: f64,
    cx: &Cx<'_>,
) -> Result<(bool, String), Crash> {
    let cmd = match job.get("command").filter(|c| c.truthy()) {
        None => format!("builtin:{name}"),
        Some(Json::Str(s)) => s.clone(),
        Some(v) => {
            return Err(Crash::new(
                "AttributeError",
                format!("'{}' object has no attribute 'startswith'", type_name(v)),
            ));
        }
    };
    match cmd.strip_prefix("builtin:") {
        Some("prune") => prune(sched, cx),
        Some("rotate") => over_projects(sched, "rotate", cx),
        Some("size-check") => size_check(sched),
        Some("pilot-rescore") => pilot_rescore(sched, now, cx),
        Some(other) => Ok((false, format!("unknown builtin {other}"))),
        None => {
            let argv =
                crate::secondary::shell::split(&cmd).map_err(|e| Crash::new("ValueError", e))?;
            run(&argv, cx.environ)
        }
    }
}

#[cfg(test)]
#[path = "jobs_size_tests.rs"]
mod size_tests;
