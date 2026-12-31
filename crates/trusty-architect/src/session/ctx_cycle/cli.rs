//! `trusty-architect-session ctx-cycle SESSION --signal S1..S5 [--live]
//! [--dry-run] [--project DIR] [--self] [--pilot] [--pause-snapshot PATH]
//! [--resume-cost]` (#12289 W3a-3).
//!
//! Why: the drop-in for `ctx-cycle.py`'s command line, its stdout line, its
//! four written files and its exit codes (0 done, 2 refused or usage, 3
//! gate failed, 5 clear not verified, 6 checkpoint or snapshot failed, 7
//! resume unverified, 8 send failed; 1 a config error or a crash).
//! What: [`run`] parses argv as `argparse` does, runs [`cycle`], appends the
//! row to `ctx-cycle.jsonl` and a line to `ctx-cycle.log`, raises an alert
//! for exits 4, 5 and 7 and for crons not carried, and prints
//! `OK|EXIT <code> <session> <signal> <live|dry-run>: <error or step>`.
//! [`run_live`] wires the real tmux for reads, [`super::super::DryRunSender`]
//! for keys and the in-process datg (#12289 AC1).
//! Test: `tests/ctxcycle_parity.rs`, `tests/session_dry_run.rs`.

use std::path::Path;

use super::super::{DryRunSender, LiveReads};
use super::args::{Args, HELP_BODY, PROG, USAGE, parse};
use super::gates::{BEFORE_CLEAR, il_gates, pane_gates};
use super::pane::send_line;
use super::steps::{
    check_snapshot, digests_since, registry, resume_line, turn_of, verify_clear, verify_resume,
    write_checkpoint,
};
use super::{Cx, Deps, Fail, LiveDatg, cycle_err, dumps, paths, py_len};
use crate::argparse;
use crate::ctxwatch::{iso, load_schedule, parse_iso, py_str, thresholds_for};
use crate::il::json::Json;
use crate::poller::ctx_bar::ARCHITECT_SESSION;
use crate::spec_drift::Outcome;

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `find_entry(sched, name, project)`.
fn find_entry(sched: &Json, name: &str, project: Option<&str>) -> Result<Json, Fail> {
    for e in sched
        .get("sessions")
        .and_then(Json::as_arr)
        .unwrap_or_default()
    {
        if e.get("name").and_then(Json::as_str) != Some(name) {
            continue;
        }
        let mut e = e.clone();
        if !matches!(e, Json::Obj(_)) {
            return Err(Fail::Fatal(
                "AttributeError: a schedule entry is not an object".into(),
            ));
        }
        let own = e.get("project").cloned();
        if let Some(p) = project
            && own.as_ref().and_then(Json::as_str) != Some(p)
        {
            // The entry's state_path belonged to its own project.
            e.remove("state_path");
        }
        let project = match (project, own) {
            (Some(p), _) => Json::Str(p.to_owned()),
            (None, Some(v)) => v,
            (None, None) => return Err(Fail::Fatal("KeyError: 'project'".into())),
        };
        e.set("project", project);
        return Ok(e);
    }
    match project {
        Some(p) => Ok(Json::Obj(vec![
            ("name".into(), Json::Str(name.to_owned())),
            ("project".into(), Json::Str(p.to_owned())),
            ("enabled".into(), Json::Bool(false)),
        ])),
        None => Err(cycle_err(
            format!("{name} is not in il-schedule.json sessions and no --project given"),
            2,
        )),
    }
}

/// `alert(session, code, detail, now)`: one line of `ctx-cycle-alerts.jsonl`.
fn alert(cx: &Cx<'_>, session: &str, code: &str, detail: &str) -> Result<(), Fail> {
    let ts = iso(cx.now())?;
    let hour: String = ts.chars().take(13).collect();
    let row = Json::Obj(vec![
        ("ts".into(), Json::Str(ts)),
        ("session".into(), Json::Str(session.to_owned())),
        ("kind".into(), Json::Str("ctxcycle".into())),
        (
            "fingerprint".into(),
            Json::Str(format!("ctxcycle|{session}|{code}|{hour}")),
        ),
        ("detail".into(), Json::Str(detail.to_owned())),
        (
            "display".into(),
            Json::Str(format!("[{session}]: ctxcycle: {detail}")),
        ),
    ]);
    super::append(&cx.p.alerts, &dumps(&row))
}

/// The failed gates as the row logs them.
fn failed_lines(g: &[super::gates::Gate]) -> Vec<String> {
    g.iter()
        .filter(|x| !x.ok)
        .map(super::gates::Gate::line)
        .collect()
}

/// `cycle(a)`: `(exit code, row)`; a [`Fail::Cycle`] is logged in the row,
/// a [`Fail::Fatal`] is returned, after [`log_fatal_clear`].
fn cycle(cx: &Cx<'_>, a: &Args) -> Result<(i32, Json), String> {
    let start = cx.now();
    let mut rec = Json::Obj(vec![
        (
            "ts".into(),
            Json::Str(iso(start).map_err(|e| e.to_string())?),
        ),
        ("session".into(), Json::Str(a.session.clone())),
        ("signal".into(), Json::Str(a.signal.clone())),
        ("live".into(), Json::Bool(a.live)),
        ("pilot".into(), Json::Bool(a.pilot)),
        ("ctx_before".into(), Json::Null),
        ("ctx_after".into(), Json::Null),
        ("stale_reported".into(), Json::Null),
        ("gates".into(), Json::Str("n/a".into())),
        ("exit".into(), Json::Int(0)),
        ("step".into(), Json::Str("start".into())),
    ]);
    match steps(cx, a, &mut rec) {
        Ok(()) => Ok((0, rec)),
        Err(Fail::Cycle(msg, code)) => {
            rec.set("exit", Json::Int(i64::from(code)));
            rec.set("error", Json::Str(msg));
            Ok((code, rec))
        }
        Err(Fail::Fatal(text)) => {
            log_fatal_clear(cx, a, &mut rec, start, &text);
            Err(text)
        }
    }
}

/// #13289: departure: a live cycle that crashes at or after the `clear` step
/// leaves its row, so gate 7 counts the clear (the script logs none).
///
/// What: appends `rec` with exit 1 and the error; a crash at a step in
/// [`BEFORE_CLEAR`] or in a dry run logs nothing. A failed append is a
/// warning, so the caller still returns the crash itself.
/// Test: `gate7_counts_a_clear_whose_cycle_crashed`,
/// `a_crash_before_the_clear_leaves_no_row`,
/// `a_failed_row_append_keeps_the_crash_error`.
fn log_fatal_clear(cx: &Cx<'_>, a: &Args, rec: &mut Json, start: f64, text: &str) {
    if !a.live || BEFORE_CLEAR.contains(&rec.s("step")) {
        return;
    }
    rec.set("exit", Json::Int(1));
    rec.set("error", Json::Str(text.to_owned()));
    rec.set("seconds", Json::Int((cx.now() - start).trunc() as i64));
    if let Err(Fail::Fatal(e) | Fail::Cycle(e, _)) = super::append(&cx.p.jsonl, &dumps(rec)) {
        cx.warn(&format!("the row of this clear is not logged: {e}"));
    }
}

/// The body of `cycle`: each step sets `rec["step"]` before it runs.
fn steps(cx: &Cx<'_>, a: &Args, rec: &mut Json) -> Result<(), Fail> {
    let step = |rec: &mut Json, s: &str| rec.set("step", Json::Str(s.to_owned()));
    if a.session == ARCHITECT_SESSION && !a.self_clear {
        return Err(cycle_err(
            "tm-architect is refused unless --self is passed",
            2,
        ));
    }
    if a.pilot && a.pause_snapshot.is_none() {
        return Err(cycle_err(
            "--pilot requires --pause-snapshot PATH (verified /tm-session-pause snapshot)",
            2,
        ));
    }
    let sched = load_schedule(&cx.p.schedule, &cx.sink());
    let entry = find_entry(&sched, &a.session, a.project.as_deref())?;
    let th = thresholds_for(&sched, &entry)?;
    let q5 = sched
        .get("rulings")
        .and_then(|r| r.get("q5_fresh_il"))
        .is_some_and(Json::truthy);
    if (a.pilot || (a.live && !q5)) && a.pause_snapshot.is_none() {
        // #12289: departure: the message names no owner.
        return Err(cycle_err(
            "until the owner rules Q5 a live clear needs --pause-snapshot PATH",
            2,
        ));
    }
    // #12289: departure: a live run needs the owner's name and the checkout
    // before any key; the script falls back to a literal name.
    let live_needs = if a.live {
        Some(live_inputs(cx, &sched)?)
    } else {
        None
    };
    step(rec, "gates");
    let reg = registry(cx, &a.session);
    let sid = match reg.as_ref().and_then(|r| r.get("sessionId")) {
        None => String::new(),
        v => super::steps::sid_text(v)?,
    };
    let (_, turn) = turn_of(cx, &sid)?;
    let ctx_b = turn.map(|t| t.ctx);
    rec.set("ctx_before", ctx_b.map_or(Json::Null, Json::Int));
    let (mut g, il) = il_gates(cx, &entry, &sched, &th, cx.now())?;
    let stale = match il.get("ctx_use") {
        Some(Json::Obj(_)) => il
            .get("ctx_use")
            .and_then(|c| c.get("stale"))
            .cloned()
            .unwrap_or(Json::Null),
        Some(v) if v.truthy() => {
            return Err(Fail::Fatal(
                "AttributeError: ctx_use is not an object".into(),
            ));
        }
        _ => Json::Null,
    };
    rec.set("stale_reported", stale);
    g.extend(pane_gates(cx, &a.session, &il)?);
    let failed = failed_lines(&g);
    if !failed.is_empty() {
        rec.set(
            "gates",
            Json::Arr(failed.iter().cloned().map(Json::Str).collect()),
        );
        return Err(cycle_err(format!("gate failed: {}", failed.join("; ")), 3));
    }
    rec.set("gates", Json::Str("pass".into()));
    if let Some(snap) = &a.pause_snapshot {
        step(rec, "snapshot");
        check_snapshot(cx, snap, &a.session)?;
    }
    step(rec, "checkpoint");
    let ckpt = write_checkpoint(cx, &entry, &il)?;
    rec.set("checkpoint", Json::Str(ckpt.to_string_lossy().into_owned()));
    let Some((owner, datg_py)) = live_needs else {
        let kept = py_len(il.get("crons"))?;
        cx.say(
            &a.session,
            &format!(
                "dry-run {}: gates pass, checkpoint {}; would send /clear and the resume line ({kept} crons kept)",
                a.signal,
                ckpt.display()
            ),
        )?;
        step(rec, "dry-run");
        return Ok(());
    };
    let written_before = il.get("written_at").cloned();
    step(rec, "regate");
    let mut again = il_gates(cx, &entry, &sched, &th, cx.now())?.0;
    again.extend(pane_gates(cx, &a.session, &il)?);
    let failed = failed_lines(&again);
    if !failed.is_empty() {
        rec.set(
            "gates",
            Json::Arr(failed.iter().cloned().map(Json::Str).collect()),
        );
        return Err(cycle_err(
            format!("gate failed before /clear: {}", failed.join("; ")),
            3,
        ));
    }
    step(rec, "clear");
    let sid_before = reg.as_ref().and_then(|r| r.get("sessionId"));
    send_line(cx, &a.session, "/clear", false)?;
    let cleared_at = cx.now();
    let digests = digests_since(cx, &entry, &iso(cleared_at)?)?;
    step(rec, "verify-clear");
    let how = verify_clear(cx, &a.session, sid_before, ctx_b)?;
    cx.say(&a.session, &format!("clear verified: {how}"))?;
    step(rec, "resume");
    for x in pane_gates(cx, &a.session, &il)?.iter().take(3) {
        if !x.ok {
            return Err(cycle_err(
                format!(
                    "gate {} {} failed before the resume line: {}",
                    x.n, x.name, x.detail
                ),
                3,
            ));
        }
    }
    let resume_at = cx.now();
    let line = resume_line(cx, &owner, &datg_py, entry.s("project"));
    send_line(cx, &a.session, &line, true)?;
    step(rec, "verify-resume");
    let (ctx_after, tpath, sid_after) =
        verify_resume(cx, &entry, written_before.as_ref(), cleared_at, digests)?;
    rec.set("ctx_after", ctx_after.map_or(Json::Null, Json::Int));
    for (k, v) in super::cost::resume_cost(cx, tpath.as_deref(), resume_at) {
        rec.set(&k, v);
    }
    rec.set("sid_after", sid_after.unwrap_or(Json::Null));
    rec.set("resume_at", Json::Str(iso(resume_at)?));
    let carried = super::cost::crons_carried(cx, tpath.as_deref(), il.get("crons"));
    rec.set("crons_vs_cronlist", Json::Str(carried));
    step(rec, "done");
    Ok(())
}

/// The owner's name and `<checkout>/scripts/datg.py`, which a live run's
/// resume line needs; exit 1 when either is missing.
fn live_inputs(cx: &Cx<'_>, sched: &Json) -> Result<(String, std::path::PathBuf), Fail> {
    let owner = match sched.get("owner_name").filter(|v| v.truthy()) {
        Some(v) => py_str(Some(v)),
        None => (cx.d.owner)().map_err(|e| cycle_err(e, 1))?,
    };
    let root = cx.d.checkout.ok_or_else(|| {
        cycle_err(
            "no Architect checkout: the resume line names its scripts/datg.py",
            1,
        )
    })?;
    Ok((owner, super::super::host::script(root, "datg.py")))
}

/// `main(argv)`: see the module doc.
pub fn run(argv: &[String], d: &Deps<'_>) -> Outcome {
    let (a, resume_cost) = match parse(argv) {
        Ok(Some(p)) => p,
        Ok(None) => return done(format!("{USAGE}{HELP_BODY}"), String::new(), 0),
        Err(m) => return done(String::new(), argparse::error(USAGE, PROG, &m), 2),
    };
    let p = match paths(d, PROG) {
        Ok(p) => p,
        Err(o) => return o,
    };
    let cx = Cx {
        d,
        p,
        stderr: std::cell::RefCell::default(),
    };
    let fatal = |text: String| {
        let mut err = cx.stderr.borrow().clone();
        err.push_str(&format!("ctx-cycle: {text}\n"));
        done(String::new(), err, 1)
    };
    if resume_cost {
        return match super::cost::last_cycle_cost(&cx, &a.session) {
            Ok(v) => done(format!("{}\n", dumps(&v)), cx.stderr.borrow().clone(), 0),
            Err(Fail::Fatal(t) | Fail::Cycle(t, _)) => fatal(t),
        };
    }
    if a.signal.is_empty() {
        return done(
            String::new(),
            argparse::error(USAGE, PROG, "--signal is required"),
            2,
        );
    }
    match finish(&cx, &a) {
        Ok((stdout, code)) => done(stdout, cx.stderr.borrow().clone(), code),
        Err(Fail::Fatal(t) | Fail::Cycle(t, _)) => fatal(t),
    }
}

/// The cycle, its row, its log line, its alert and its stdout line.
fn finish(cx: &Cx<'_>, a: &Args) -> Result<(String, i32), Fail> {
    let (code, mut rec) = cycle(cx, a).map_err(Fail::Fatal)?;
    let started = parse_iso(rec.s("ts")).unwrap_or(0.0);
    rec.set("seconds", Json::Int((cx.now() - started).trunc() as i64));
    super::append(&cx.p.jsonl, &dumps(&rec))?;
    let mode = if a.live { "live" } else { "dry-run" };
    let error = rec
        .get("error")
        .map(|e| py_str(Some(e)))
        .unwrap_or_default();
    let step = rec.s("step").to_owned();
    cx.say(
        &a.session,
        &format!("{mode} {} exit={code} step={step} {error}", a.signal),
    )?;
    let crons = rec.s("crons_vs_cronlist").to_owned();
    if matches!(code, 4 | 5 | 7) {
        let detail = if error.is_empty() {
            "cycle failed".to_owned()
        } else {
            error.clone()
        };
        alert(cx, &a.session, &code.to_string(), &detail)?;
    } else if crons.starts_with("missing") || crons.starts_with("no-carry") {
        alert(
            cx,
            &a.session,
            "crons",
            &format!("crons not carried after the clear: {crons}"),
        )?;
    }
    let head = if code == 0 {
        "OK".to_owned()
    } else {
        format!("EXIT {code}")
    };
    let tail = if error.is_empty() { step } else { error };
    Ok((
        format!("{head} {} {} {mode}: {tail}\n", a.session, a.signal),
        code,
    ))
}

/// [`run`] against the real tmux for reads (`-S $TMUX_SOCKET` when set),
/// [`super::super::DryRunSender`] for keys and [`LiveDatg`]: the binary
/// sends nothing (#12289 AC1).
pub fn run_live(
    argv: &[String],
    clock: &dyn crate::Clock,
    env: &dyn Fn(&str) -> Option<String>,
    checkout: Option<&Path>,
    home: &Path,
) -> Outcome {
    let reads = LiveReads::new(env("TMUX_SOCKET"));
    // #12289: departure: the owner's name is the config's owner_name when
    // the schedule sets none; a live run without one exits 1.
    let owner = || super::super::control::config_owner(checkout, env);
    let datg = LiveDatg { clock };
    run(
        argv,
        &Deps {
            tmux: &reads,
            // #12289: wiring a live sender requires porting the INT/TERM/HUP
            // traps (wake-suppress cleanup) first.
            sender: &DryRunSender,
            datg: &datg,
            clock,
            env,
            checkout,
            home,
            alive: &crate::ctxwatch::cli::live_pid,
            owner: &owner,
        },
    )
}
