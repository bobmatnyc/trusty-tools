//! The W3d3 command lines on `trusty-architect-tasks`: `task-steer`
//! (`task_steer.py add`), `task-reconcile` (`task_reconcile.py`),
//! `goal-reconcile` (`goal_reconcile.py`) and `work-driver`.
//!
//! Why: the four libraries ([`super::steer`], [`super::reconcile`],
//! [`super::goal_reconcile`], [`super::work_driver`]) had no entry point;
//! the poller and the Architect call the scripts by path.
//! What: [`run`] dispatches. Each verb takes the script's `main()`
//! arguments, prints its lines and exits with its code; usage errors are
//! argparse's (exit 2). The dashboard store, `tasks.db`, the IL ledger and
//! the improvements directory are read only; every write goes to the trial
//! store (#12293): steering and goal notes to the dashboard log, estimates
//! and pushed actuals to the trial ledger (re-copied from the live one each
//! run, as `task-progress` does), the push times, the consolidation marker
//! and the work driver's state and log. No verb sends anything (q8).
//! Departures: `work_driver.py` has no `main()`, so `work-driver` is a
//! surface of its own: `--cycle FILE` names the poller's per-cycle inputs
//! as JSON (`panes`, `band`, `projection`, `multi`, `quiet`, `il`), the
//! box-empty probe answers idle and the sender is a no-op that reports a
//! failed send, so a cue is logged and counted in the trial state only.
//! `goal-reconcile` exits 1 when `tmux` cannot start or times out (the
//! script raised on a missing `tmux`; #12471). `-h` prints the usage line
//! only.
//! Test: `cli_w3d3_steer_matches_python`, `cli_w3d3_reconcile_matches_python`,
//! `cli_w3d3_goal_reconcile_matches_python`, `cli_w3d3_goal_reconcile_fails_when_tmux_cannot_start`,
//! `cli_w3d3_work_driver_writes_only_the_shadow`,
//! `cli_w3d3_usage_errors_match_python` (tests/tasks_w3d3_cli.rs).
// #12471: W3d3 item d.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::cli::{Deps, seed_ledger, usage_error, value};
use super::cli_w3d2::{docs, store_of};
use super::drive_io::{gm_iso, read_state};
use super::goal_reconcile::{self as goals, Doc};
use super::reconcile;
use super::shadow::ShadowRoot;
use super::steer::{self, record_writes};
use crate::il::json::{Json, obj};
use crate::pystr::py_repr;
use crate::writers::{Outcome, outcome};

/// Why: the W3d3 verbs of `trusty-architect-tasks`.
/// What: see the module doc; `verb` is the first argument.
/// Test: `cli_w3d3_usage_errors_match_python`.
pub fn run(
    verb: &str,
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
) -> Outcome {
    let now = deps.clock.now_unix();
    match verb {
        "task-steer" => task_steer(args, checkout, shadow, deps, now),
        "task-reconcile" => task_reconcile(args, checkout, shadow, deps),
        "goal-reconcile" => goal_reconcile(args, checkout, shadow, deps, now),
        _ => super::cli_driver::work_driver(args, checkout, shadow, deps, now),
    }
}

/// `task_steer.py add <ref> <text> [--by NAME]`: `ok` or `skipped`, exit 0;
/// any other argument list prints nothing.
fn task_steer(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    now: f64,
) -> Outcome {
    if args.len() < 3 || args[0] != "add" {
        return outcome(String::new(), String::new(), 0);
    }
    let by = match args.iter().position(|a| a == "--by") {
        None => "tm-architect".to_owned(),
        Some(i) => match args.get(i + 1) {
            Some(b) => b.clone(),
            None => {
                return outcome(
                    String::new(),
                    "task_steer: IndexError: list index out of range\n".into(),
                    1,
                );
            }
        },
    };
    let items = match store_of(checkout, None, deps).and_then(|s| docs(&s, "items")) {
        Ok(items) => items,
        // A steering hook never fails its caller.
        Err(e) => return outcome("skipped\n".into(), format!("task_steer: {e}\n"), 0),
    };
    let Some(w) = steer::plan_append(&items, &args[1], &args[2], &by, &gm_iso(now)) else {
        return outcome("skipped\n".into(), String::new(), 0);
    };
    match record_writes(shadow, &[w]) {
        Ok(()) => outcome("ok\n".into(), String::new(), 0),
        // #12294: at 2b2096bf06 a refused update names the task (`(r.stderr or r.stdout).strip()[:200]`).
        Err(e) => {
            let why: String = crate::pystr::strip(&e).chars().take(200).collect();
            outcome(
                "skipped\n".into(),
                format!(
                    "task_steer: steering line not written for {}: {why}\n",
                    args[1]
                ),
                0,
            )
        }
    }
}

const RECONCILE_USAGE: &str =
    "usage: task_reconcile.py [-h] [--in EST_IN] [--out EST_OUT] [--db DB]
                         [--il IL] [--json] [--dry-run]
                         {show,rollup,unattributed,set-est,push} [task]";
const CMDS: [&str; 5] = ["show", "rollup", "unattributed", "set-est", "push"];

/// argparse `type=int`.
fn py_int(opt: &str, v: &str) -> Result<i64, String> {
    let t = crate::pystr::strip(v);
    t.strip_prefix('+')
        .unwrap_or(t)
        .parse()
        .map_err(|_| format!("argument {opt}: invalid int value: '{v}'"))
}

/// The live IL ledger of `project`, as `datg.load_state(project)` finds it.
fn live_paths(project: &Path, deps: &Deps<'_>) -> Result<crate::il::Paths, String> {
    crate::il::resolve(&crate::il::Where {
        project: project.to_path_buf(),
        session: None,
        state_dir: (deps.env)("DATG_STATE_DIR").map(Into::into),
        env_session: (deps.env)("DATG_SESSION"),
        tmux_pane: (deps.env)("TMUX_PANE"),
    })
    .map_err(|e| format!("DatgError: {e}"))
}

fn live_state(project: &Path, deps: &Deps<'_>) -> Result<Json, String> {
    let p = live_paths(project, deps)?;
    crate::il::store::load_state(&p).map_err(|e| format!("DatgError: {e}"))
}

/// A Python `dict` repr of one planned push body.
fn push_repr(ai: i64, ao: i64, models: &str) -> String {
    format!(
        "{{'act_in': {ai}, 'act_out': {ao}, 'act_models': {}}}",
        py_repr(models)
    )
}

struct ReconcileArgs {
    cmd: String,
    task: Option<String>,
    est: (Option<i64>, Option<i64>),
    db: Option<String>,
    il: Option<String>,
    json: bool,
    dry: bool,
}

fn reconcile_args(args: &[String]) -> Result<ReconcileArgs, String> {
    let mut a = ReconcileArgs {
        cmd: String::new(),
        task: None,
        est: (None, None),
        db: None,
        il: None,
        json: false,
        dry: false,
    };
    let (mut pos, mut extras) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        let s = args[i].as_str();
        if s == "--json" {
            a.json = true;
        } else if s == "--dry-run" {
            a.dry = true;
        } else if let Some(v) = value(args, &mut i, "--in") {
            a.est.0 = Some(py_int("--in", &v?)?);
        } else if let Some(v) = value(args, &mut i, "--out") {
            a.est.1 = Some(py_int("--out", &v?)?);
        } else if let Some(v) = value(args, &mut i, "--db") {
            a.db = Some(v?);
        } else if let Some(v) = value(args, &mut i, "--il") {
            a.il = Some(v?);
        } else if s.starts_with('-') && s.len() > 1 {
            extras.push(s.to_owned());
        } else if pos.len() < 2 {
            pos.push(s.to_owned());
        } else {
            extras.push(s.to_owned());
        }
        i += 1;
    }
    let Some(cmd) = pos.first() else {
        return Err("the following arguments are required: cmd".into());
    };
    if !CMDS.contains(&cmd.as_str()) {
        let ch = CMDS
            .iter()
            .map(|c| format!("'{c}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "argument cmd: invalid choice: '{cmd}' (choose from {ch})"
        ));
    }
    if !extras.is_empty() {
        return Err(format!("unrecognized arguments: {}", extras.join(" ")));
    }
    a.cmd = cmd.clone();
    a.task = pos.get(1).cloned();
    Ok(a)
}

fn task_reconcile(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
) -> Outcome {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return outcome(format!("{RECONCILE_USAGE}\n"), String::new(), 0);
    }
    let usage = |m: &str| usage_error(RECONCILE_USAGE, "task_reconcile.py", m);
    let a = match reconcile_args(args) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    let il =
        a.il.as_ref()
            .map_or_else(|| checkout.join("local").join("il"), PathBuf::from);
    let db = a.db.as_ref().map_or_else(
        || checkout.join("local").join("cache").join("tasks.db"),
        PathBuf::from,
    );
    let fail = |e: String| outcome(String::new(), format!("task_reconcile: {e}\n"), 1);
    // #12471: every run writes a fresh copy of the live ledger into the trial store.
    let seed = || live_paths(&il, deps).and_then(|p| seed_ledger(shadow, &p.state));
    if a.cmd == "set-est" {
        let (Some(tid), (Some(ei), Some(eo))) = (&a.task, a.est) else {
            return usage("set-est needs <task> --in N --out N");
        };
        return match seed().and_then(|()| reconcile::set_est(shadow, tid, ei, eo, deps.clock)) {
            Ok(()) => outcome(
                format!("set {tid} est_in={ei} est_out={eo}\n"),
                String::new(),
                0,
            ),
            Err(e) => fail(e),
        };
    }
    match reconcile::open_ro(&db) {
        Ok(true) => {}
        Ok(false) => {
            let msg = format!(
                "task_reconcile: no usage data in {} (run task_ingest.py --backfill-usage)\n",
                db.display()
            );
            return outcome(String::new(), msg, 1);
        }
        Err(e) => return fail(e),
    }
    let indent = |v: &Json| super::pulse_views::dumps_indent1(v);
    let res = match a.cmd.as_str() {
        "unattributed" => {
            reconcile::unattributed(&db).map(|bm| indent(&reconcile::by_model_json(&bm)))
        }
        "show" => live_state(&il, deps).and_then(|st| {
            let task = st
                .arr("tasks")
                .iter()
                .find(|x| x.get("id").and_then(Json::as_str) == a.task.as_deref())
                .cloned();
            let task =
                task.unwrap_or_else(|| obj([("id", a.task.clone().map_or(Json::Null, Json::Str))]));
            reconcile::reconcile(&db, &task).map(|r| indent(&r))
        }),
        "rollup" => live_state(&il, deps)
            .and_then(|st| reconcile::rollup(&db, st.arr("tasks")))
            .map(|rows| {
                if a.json {
                    indent(&Json::Arr(rows))
                } else {
                    rows.iter()
                        .map(reconcile::rollup_line)
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }),
        _ => seed()
            .and_then(|()| reconcile::push(shadow, &db, a.dry, deps.clock))
            .map(|plan| {
                let verb = if a.dry { "would set" } else { "set" };
                let lines: Vec<String> = plan
                    .iter()
                    .map(|(t, ai, ao, m)| format!("{verb} {t}: {}\n", push_repr(*ai, *ao, m)))
                    .collect();
                lines.concat()
            }),
    };
    match res {
        Ok(text) if a.cmd == "push" => outcome(text, String::new(), 0),
        Ok(text) => outcome(format!("{text}\n"), String::new(), 0),
        Err(e) => fail(e),
    }
}

const GOAL_USAGE: &str = "usage: goal_reconcile.py [-h] [--root ROOT] [--il IL]
                         [--improvements IMPROVEMENTS] [--apply]
                         [--note-file NOTE_FILE]";

/// `live_tmux()`: the session names `tmux ls` prints; none when `tmux ls`
/// exits non-zero (no server).
///
/// # Errors
/// `tmux` could not start or ran past the bound (#12471): an empty answer
/// would flag every goal `session_not_live`.
fn live_tmux() -> Result<BTreeSet<String>, String> {
    let mut c = std::process::Command::new("tmux");
    c.args(["ls", "-F", "#{session_name}"]);
    match crate::process::run_bounded(c, Duration::from_secs(10)) {
        Ok(d) if d.status.success() => Ok(String::from_utf8_lossy(&d.stdout)
            .split_whitespace()
            .map(str::to_owned)
            .collect()),
        Ok(_) => Ok(BTreeSet::new()),
        // #12471: fail closed: no live-session answer, no goal judged.
        Err(crate::process::RunFailure::Timeout) => Err("tmux ls timed out after 10s".into()),
        Err(crate::process::RunFailure::Spawn(e)) => Err(e.to_string()),
        Err(crate::process::RunFailure::Wait(e)) => Err(e.to_string()),
    }
}

fn goal_reconcile(
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &Deps<'_>,
    now: f64,
) -> Outcome {
    let usage = |m: &str| usage_error(GOAL_USAGE, "goal_reconcile.py", m);
    let (mut root, mut il, mut imp, mut note, mut apply) = (None, None, None, None, false);
    let mut extras: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let s = args[i].as_str();
        let mut hit = None;
        for (name, slot) in [
            ("--root", &mut root),
            ("--il", &mut il),
            ("--improvements", &mut imp),
            ("--note-file", &mut note),
        ] {
            if let Some(v) = value(args, &mut i, name) {
                hit = Some(v.map(|v| *slot = Some(v)));
                break;
            }
        }
        match hit {
            Some(Err(e)) => return usage(&e),
            Some(Ok(())) => {}
            None if s == "-h" || s == "--help" => {
                return outcome(format!("{GOAL_USAGE}\n"), String::new(), 0);
            }
            None if s == "--apply" => apply = true,
            None => extras.push(s),
        }
        i += 1;
    }
    if !extras.is_empty() {
        return usage(&format!("unrecognized arguments: {}", extras.join(" ")));
    }
    let local = |d: &str, o: &Option<String>| {
        o.as_ref()
            .map_or_else(|| checkout.join("local").join(d), PathBuf::from)
    };
    let (il, imp) = (local("il", &il), local("improvements", &imp));
    let fail = |e: String| outcome(String::new(), format!("goal_reconcile: {e}\n"), 1);
    let as_docs = |v: Vec<super::steer::Item>| {
        v.into_iter()
            .map(|d| Doc {
                id: d.id,
                data: d.data,
            })
            .collect::<Vec<_>>()
    };
    let store = store_of(checkout, root.as_deref(), deps)
        .and_then(|s| Ok((docs(&s, "goals")?, docs(&s, "items")?)));
    let (g, it) = match store {
        Ok((g, it)) => (as_docs(g), as_docs(it)),
        Err(e) => return fail(e),
    };
    let mut err = String::new();
    // The IL is optional input: say so rather than guess.
    let il_tasks = live_state(&il, deps)
        .map_err(|e| e.trim_start_matches("DatgError: ").to_owned())
        .and_then(|st| goals::il_tasks(&st));
    let il_tasks = il_tasks.unwrap_or_else(|e| {
        err.push_str(&format!("goal_reconcile: IL not read ({e})\n"));
        Vec::new()
    });
    let live = match live_tmux() {
        Ok(l) => l,
        Err(e) => {
            return outcome(
                String::new(),
                format!("{err}goal_reconcile: tmux: {e}\n"),
                1,
            );
        }
    };
    let recs = goals::reconcile(&g, &it, &il_tasks, &live, now);
    let st = match goals::improvement_status(&imp, now) {
        Ok(s) => s,
        Err(e) => return outcome(String::new(), format!("{err}goal_reconcile: {e}\n"), 1),
    };
    let imp_line = format!("{}\n", goals::line(&obj([("improvements", st.clone())])));
    if !apply {
        let out: String = recs
            .iter()
            .map(|r| format!("{}\n", goals::line(r)))
            .collect();
        return outcome(out + &imp_line, err, 0);
    }
    let Some(note) = note else {
        let o = usage("--apply needs --note-file");
        return outcome(o.stdout, err + &o.stderr, o.code);
    };
    let notes = match read_state(Path::new(&note)) {
        Ok(Some(n)) => n,
        Ok(None) => {
            return outcome(
                String::new(),
                format!("{err}goal_reconcile: {note}: No such file or directory\n"),
                1,
            );
        }
        Err(e) => return outcome(String::new(), format!("{err}goal_reconcile: {e}\n"), 1),
    };
    let done =
        goals::plan_notes(&notes, &recs, now).and_then(|plan| goals::record_notes(shadow, &plan));
    let mut out: String = match done {
        Ok(ids) => ids.iter().map(|g| format!("reconciled {g}\n")).collect(),
        Err(e) => return outcome(String::new(), format!("{err}{e}\n"), 1),
    };
    match goals::sync_due_marker(shadow, &st, now) {
        Ok(true) => out.push_str("consolidation due: wrote consolidation-due.json\n"),
        Ok(false) => {}
        Err(e) => return outcome(out, format!("{err}goal_reconcile: {e}\n"), 1),
    }
    outcome(out + &imp_line, err, 0)
}
