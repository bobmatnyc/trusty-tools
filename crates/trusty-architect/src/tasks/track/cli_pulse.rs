//! `trusty-architect-tasks task-pulse`: `task_pulse.py`'s command line,
//! every verb (`run`, `signals`, `stale`, `wip`, `compliance`, `status`).
//!
//! Why: the poller and the Architect call the script; the verb takes its
//! arguments and prints its lines, so the cutover swaps one path.
//! What: [`run`] parses the script's argparse surface (global options
//! before the verb, the verb's own after it, the same usage errors and
//! exit 2) and runs [`super::pulse_run`] or [`super::pulse_views`]. The
//! dashboard store, the inbox and the IL ledgers are read only; `run` and
//! `signals` write only to the trial store (#12293), and `status` and
//! `compliance` count the trial store's rejects, orphans and compliance
//! misses, which the Rust writers keep there. `signals` runs `gh` and
//! `git` with the script's 30 s bound.
//! Departures: `-h` prints the usage line only; option abbreviations
//! (`--hour`) are not accepted; a corrupt `il-schedule.json` exits 2 for
//! `run` and `wip` (#12293), where the script read it as no ledgers; a
//! JSONL file that is not UTF-8 exits 2 (the script raised a traceback);
//! a ledger `state.json` that does not load (`datg.load_state`'s shape
//! check included) is a `run` error that holds the cursor (#12471 item f),
//! where the script filed an orphan.
//! Test: `cli_pulse_verbs_match_python`, `cli_pulse_usage_errors_match_python`
//! (tests/tasks_w3d3_cli.rs), `cli_w3d2_verbs_write_only_under_the_shadow_dir`.
// #12471: W3d3 item c (moved from cli_w3d2 and widened to every verb).

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::cli::{Deps, usage_error, value};
use super::cli_w3d2::{docs, inbox_of, store_of};
use super::drive_io::{self, record_dash_writes};
use super::pulse_run::{self, Pass};
use super::pulse_views as views;
use super::shadow::ShadowRoot;
use crate::il::json::Json;
use crate::writers::{Outcome, outcome};

const USAGE: &str = "usage: task_pulse.py [-h] [--inbox INBOX] [--dash-root DASH_ROOT]
                     [--schedule SCHEDULE] [--ledgers {none,own,all}]
                     {run,signals,stale,wip,compliance,status} ...";
const VERBS: [&str; 6] = ["run", "signals", "stale", "wip", "compliance", "status"];

/// The usage line of one verb's subparser.
fn sub_usage(verb: &str) -> &'static str {
    match verb {
        "run" => {
            "usage: task_pulse.py run [-h] [--dry-run] [--file FILE] [--stdin]\n                         [--sender SENDER]"
        }
        "signals" => "usage: task_pulse.py signals [-h] [--dry-run]",
        "stale" => "usage: task_pulse.py stale [-h] [--hours HOURS] [--json]",
        "wip" => "usage: task_pulse.py wip [-h] [--json]",
        "compliance" => "usage: task_pulse.py compliance [-h] [--days DAYS] [--json]",
        _ => "usage: task_pulse.py status [-h]",
    }
}

/// The parsed command line.
struct Args {
    inbox: Option<String>,
    root: Option<String>,
    schedule: Option<String>,
    ledgers: String,
    verb: String,
    dry: bool,
    json: bool,
    file: Option<String>,
    stdin: bool,
    sender: String,
    hours: f64,
    days: i64,
}

/// argparse's `choices`: `'a', 'b'`.
fn choices(c: &[&str]) -> String {
    c.iter()
        .map(|x| format!("'{x}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why: the script's two-level argparse surface, errors included.
/// What: global options until the verb, then the verb's options; an
/// unknown argument on either side is `unrecognized arguments`, reported
/// by the main parser after both sides are read.
fn parse(args: &[String]) -> Result<Args, Outcome> {
    let main_err = |m: &str| usage_error(USAGE, "task_pulse.py", m);
    let mut a = Args {
        inbox: None,
        root: None,
        schedule: None,
        ledgers: "all".into(),
        verb: String::new(),
        dry: false,
        json: false,
        file: None,
        stdin: false,
        sender: "agent".into(),
        hours: 24.0,
        days: 14,
    };
    let mut extras: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() && a.verb.is_empty() {
        let s = args[i].as_str();
        if s == "-h" || s == "--help" {
            return Err(outcome(format!("{USAGE}\n"), String::new(), 0));
        }
        let mut hit = None;
        for (name, slot) in [
            ("--inbox", &mut a.inbox),
            ("--dash-root", &mut a.root),
            ("--schedule", &mut a.schedule),
        ] {
            if let Some(v) = value(args, &mut i, name) {
                hit = Some(v.map(|v| *slot = Some(v)));
                break;
            }
        }
        if hit.is_none()
            && let Some(v) = value(args, &mut i, "--ledgers")
        {
            hit = Some(v.and_then(|v| {
                if ["none", "own", "all"].contains(&v.as_str()) {
                    a.ledgers = v;
                    Ok(())
                } else {
                    Err(format!(
                        "argument --ledgers: invalid choice: '{v}' (choose from {})",
                        choices(&["none", "own", "all"])
                    ))
                }
            }));
        }
        match hit {
            Some(Err(e)) => return Err(main_err(&e)),
            Some(Ok(())) => {}
            None if s.starts_with('-') && s.len() > 1 => extras.push(s.to_owned()),
            None if VERBS.contains(&s) => a.verb = s.to_owned(),
            None => {
                return Err(main_err(&format!(
                    "argument verb: invalid choice: '{s}' (choose from {})",
                    choices(&VERBS)
                )));
            }
        }
        i += 1;
    }
    if a.verb.is_empty() {
        return Err(main_err("the following arguments are required: verb"));
    }
    let verb = a.verb.clone();
    let sub_err = |m: &str| usage_error(sub_usage(&verb), &format!("task_pulse.py {verb}"), m);
    while i < args.len() {
        let s = args[i].as_str();
        let takes = |v: &[&str]| v.contains(&verb.as_str());
        if s == "-h" || s == "--help" {
            return Err(outcome(format!("{}\n", sub_usage(&verb)), String::new(), 0));
        } else if s == "--dry-run" && takes(&["run", "signals"]) {
            a.dry = true;
        } else if s == "--json" && takes(&["stale", "wip", "compliance"]) {
            a.json = true;
        } else if s == "--stdin" && takes(&["run"]) {
            a.stdin = true;
        } else if let Some(v) = takes(&["run"])
            .then(|| value(args, &mut i, "--file"))
            .flatten()
        {
            a.file = Some(v.map_err(|e| sub_err(&e))?);
        } else if let Some(v) = takes(&["run"])
            .then(|| value(args, &mut i, "--sender"))
            .flatten()
        {
            a.sender = v.map_err(|e| sub_err(&e))?;
        } else if let Some(v) = takes(&["stale"])
            .then(|| value(args, &mut i, "--hours"))
            .flatten()
        {
            let v = v.map_err(|e| sub_err(&e))?;
            a.hours = crate::pystr::strip(&v)
                .parse()
                .map_err(|_| sub_err(&format!("argument --hours: invalid float value: '{v}'")))?;
        } else if let Some(v) = takes(&["compliance"])
            .then(|| value(args, &mut i, "--days"))
            .flatten()
        {
            let v = v.map_err(|e| sub_err(&e))?;
            let t = crate::pystr::strip(&v);
            a.days = t
                .strip_prefix('+')
                .unwrap_or(t)
                .parse()
                .map_err(|_| sub_err(&format!("argument --days: invalid int value: '{v}'")))?;
        } else {
            extras.push(s.to_owned());
        }
        i += 1;
    }
    if !extras.is_empty() {
        return Err(main_err(&format!(
            "unrecognized arguments: {}",
            extras.join(" ")
        )));
    }
    Ok(a)
}

/// `entry_dir(e)`: the first candidate holding a `state.json`.
fn entry_dir(e: &Json) -> Option<PathBuf> {
    let (name, project) = (e.get("name")?.py_str(), e.get("project")?.py_str());
    let base = Path::new(&project).join(".trusty-mpm").join("datg");
    let sp = e
        .get("state_path")
        .filter(|v| v.truthy())
        .and_then(|p| Path::new(&p.py_str()).parent().map(Path::to_path_buf));
    [sp, Some(base.join(&name)), Some(base)]
        .into_iter()
        .flatten()
        .find(|c| c.join("state.json").is_file())
}

/// `schedule_entries(cfg)`: the sessions with a name and a project.
fn entries(schedule: Option<&Json>) -> Vec<&Json> {
    schedule
        .map(|s| s.arr("sessions"))
        .unwrap_or_default()
        .iter()
        .filter(|e| {
            matches!(e, Json::Obj(_))
                && e.get("name").is_some_and(Json::truthy)
                && e.get("project").is_some_and(Json::truthy)
        })
        .collect()
}

/// `ledger_dir(cfg, code)`: the ledger directory of `code`, or `None`.
fn ledger_dir(schedule: Option<&Json>, code: &str) -> Option<PathBuf> {
    entries(schedule)
        .into_iter()
        .filter(|e| e.get("code").and_then(Json::as_str) == Some(code))
        .find_map(entry_dir)
}

fn os_err(e: &str) -> Outcome {
    outcome(String::new(), format!("task_pulse: OSError: {e}\n"), 2)
}

/// Why: the `task-pulse` verb of `trusty-architect-tasks`.
/// What: see the module doc.
/// Test: `cli_pulse_verbs_match_python`, `cli_pulse_usage_errors_match_python`.
pub fn run(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
    now: f64,
) -> Outcome {
    let a = match parse(args) {
        Ok(a) => a,
        Err(o) => return o,
    };
    let store = || store_of(checkout, a.root.as_deref(), deps).and_then(|s| docs(&s, "items"));
    match a.verb.as_str() {
        "status" => {
            let mut n = Vec::new();
            for p in [
                shadow.pulse_rejects(),
                shadow.pulse_orphans(),
                shadow.task_compliance(),
            ] {
                match read_list(&p) {
                    Ok(v) => n.push(v.len()),
                    Err(e) => return os_err(&e),
                }
            }
            let line = format!(
                "task pulse: {} rejects, {} orphans, {} compliance misses\n",
                n[0], n[1], n[2]
            );
            outcome(line, String::new(), 0)
        }
        "compliance" => {
            let inbox = inbox_of(checkout, a.inbox.as_deref(), deps);
            let read = read_list(&inbox.join("pm-messages.jsonl"))
                .and_then(|m| Ok((m, read_list(&shadow.task_compliance())?)));
            let (msgs, misses) = match read {
                Ok(r) => r,
                Err(e) => return os_err(&e),
            };
            let c = views::compliance(&msgs, &misses, now, a.days);
            let out = if a.json {
                format!("{}\n", views::dumps_indent1(&c))
            } else {
                views::compliance_lines(&c)
            };
            outcome(out, String::new(), 0)
        }
        "stale" => match store() {
            Err(e) => os_err(&e),
            Ok(items) => {
                let rows = views::stale(&items, now, a.hours);
                let mut out = String::new();
                if a.json {
                    out = format!("{}\n", views::dumps_indent1(&Json::Arr(rows.clone())));
                } else {
                    for r in &rows {
                        out.push_str(&format!("{}\n", views::stale_line(r)));
                    }
                    if rows.is_empty() {
                        let h = crate::poller::pyfmt::py_float_repr(a.hours);
                        out.push_str(&format!("no open task is quiet for {h}h\n"));
                    }
                }
                outcome(out, String::new(), 0)
            }
        },
        "signals" => match store() {
            Err(e) => os_err(&e),
            Ok(items) => {
                let mut runner = process_runner;
                let (lines, writes) = views::signals(&items, &mut runner, a.dry);
                if let Err(e) = record_dash_writes(shadow, &writes) {
                    return os_err(&e);
                }
                let out = if lines.is_empty() {
                    "no tasks with refs".to_owned()
                } else {
                    lines.join("\n")
                };
                outcome(format!("{out}\n"), String::new(), 0)
            }
        },
        "wip" => wip(&a, checkout),
        _ => task_run(&a, checkout, shadow, deps, now),
    }
}

/// `read_jsonl(path)`: the JSON-object lines; an unreadable file is none,
/// as the script's `OSError` was. A byte that is not UTF-8 is an error
/// (the script raised `UnicodeDecodeError` out of `main`).
fn read_list(p: &Path) -> Result<Vec<Json>, String> {
    match std::fs::read(p) {
        Ok(b) => String::from_utf8(b)
            .map(|t| views::read_jsonl(&t))
            .map_err(|e| format!("{}: {e}", p.display())),
        Err(_) => Ok(Vec::new()),
    }
}

/// `subprocess.run(cmd, capture_output=True, text=True, timeout=30)`.
fn process_runner(cmd: &[String]) -> Option<String> {
    let (prog, rest) = cmd.split_first()?;
    let mut c = std::process::Command::new(prog);
    c.args(rest);
    let done = crate::process::run_bounded(c, Duration::from_secs(30)).ok()?;
    done.status
        .success()
        .then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

fn schedule_of(a: &Args, checkout: &Path) -> Result<Option<Json>, String> {
    let p = a.schedule.as_ref().map_or_else(
        || checkout.join("local").join("il-schedule.json"),
        PathBuf::from,
    );
    drive_io::read_state(&p)
}

fn wip(a: &Args, checkout: &Path) -> Outcome {
    let schedule = match schedule_of(a, checkout) {
        Ok(s) => s,
        Err(e) => return os_err(&e),
    };
    let (mut seen, mut ledgers) = (Vec::new(), Vec::new());
    for e in entries(schedule.as_ref()) {
        let Some(d) = entry_dir(e) else { continue };
        if seen.contains(&d) {
            continue;
        }
        seen.push(d.clone());
        // An unloadable ledger is skipped, as the script's DatgError was.
        if let Ok(st) = crate::il::store::load_state(&crate::il::Paths::at(d)) {
            ledgers.push((e.s("name").to_owned(), st));
        }
    }
    let rows = views::wip(&ledgers);
    let mut out = String::new();
    if a.json {
        out = format!("{}\n", views::dumps_indent1(&Json::Arr(rows.clone())));
    }
    // The script prints the text lines after the JSON too.
    for r in &rows {
        out.push_str(&views::wip_lines(r));
    }
    outcome(out, String::new(), 0)
}

fn task_run(
    a: &Args,
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
    now: f64,
) -> Outcome {
    let text = if a.stdin {
        let mut t = String::new();
        // #12293: the injected stdin, as `task-ingest --hook` reads it.
        if let Err(e) = deps.stdin.read_to_string(&mut t) {
            return os_err(&e.to_string());
        }
        Some(t)
    } else if let Some(f) = &a.file {
        match std::fs::read_to_string(f) {
            Ok(t) => Some(t),
            Err(e) => return os_err(&e.to_string()),
        }
    } else {
        None
    };
    // #12293: a corrupt schedule fails the pass before any write.
    let schedule = match schedule_of(a, checkout) {
        Ok(s) => s,
        Err(e) => return os_err(&e),
    };
    let mut ledger = |code: &str| -> Option<Result<Json, String>> {
        // #12471: `datg.load_state`'s shape check too; a wrong-shape state
        // is an error that holds the cursor, never an empty ledger.
        ledger_dir(schedule.as_ref(), code).map(|d| {
            crate::il::store::load_state(&crate::il::Paths::at(d)).map_err(|e| e.to_string())
        })
    };
    let writable = |code: &str| a.ledgers == "all" || (a.ledgers == "own" && code == "ar");
    let result = store_of(checkout, a.root.as_deref(), deps)
        .and_then(|s| docs(&s, "items"))
        .and_then(|items| {
            let mut pass = Pass {
                items,
                ledger: &mut ledger,
                il_writable: &writable,
                shadow,
                dry: a.dry,
                now,
                ledgers: Vec::new(),
            };
            let inbox = inbox_of(checkout, a.inbox.as_deref(), deps);
            pulse_run::run(
                &mut pass,
                &inbox,
                text.as_deref().map(|t| (t, a.sender.as_str())),
            )
        });
    match result {
        Err(e) => os_err(&e),
        Ok(res) => {
            let mut out = String::new();
            for r in &res {
                let detail = if r.detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", r.detail)
                };
                out.push_str(&format!("{}: {}{detail}\n", r.task, r.status));
            }
            let dry = if a.dry {
                " [dry-run: nothing written]"
            } else {
                ""
            };
            out.push_str(&format!("{} tag(s){dry}\n", res.len()));
            outcome(
                out,
                String::new(),
                i32::from(res.iter().any(|r| r.status == "error")),
            )
        }
    }
}
