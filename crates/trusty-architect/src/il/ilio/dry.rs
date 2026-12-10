//! `check_all` and the dry run of the apply path (#13005).
//!
//! Why: `check` must report every line `apply` would refuse, and the model
//! retries on that text, so the refusals of the write itself (a field over its
//! datg cap, a command in an owner item, a state over the size bar) are
//! `IL-REJECT` lines with exit 1, as `ilio.py` at the freeze `2b2096bf06`
//! prints them, not an `ilio:` line with exit 2.
//! What: [`check_all`] (the grammar pass, then [`plan_block`]'s problems not
//! already reported); [`plan_block`] ([`plan`] plus [`dry_run`]); [`dry_run`]
//! runs each op through the code the write runs on a copy of the state, with
//! fitting off, then, when that is clean, [`crate::il::Ledger::write_ops`] on a
//! copy of the ledger directory. #13005: step 2 of `dry_run`, the dashboard
//! store's create validation, is ported for its option rule only
//! ([`dashboard_validate`]); no Architect ruling excludes it. An error that is
//! not a datg refusal (a schema, lock or I/O error the port adds) is left to the
//! real write.
//! Test: `check_prints_every_grammar_reject_and_the_planning_lines`,
//! `dry_run_refusals_report_through_the_reject_path`, `a_length_refusal_is_classed_long`,
//! `ilio_stop_first_reject_is_check_all_at_the_freeze`.

use std::path::{Path, PathBuf};

use super::Lib;
use super::apply::{Plan, Problem, plan, problem, problem_line};
use super::check::grammar;
use crate::il::Ledger;
use crate::il::act::act_record;
use crate::il::error::{IlError, IlResult};
use crate::il::fit::set_fit;
use crate::il::json::Json;
use crate::il::ops::{Ctx, apply_op};
use crate::il::store::Paths;

/// Why: `ilio.py` `check_all`: the model sees every refusal of a block at once.
/// What: the grammar lines ([`grammar`]); NO-BLOCK alone. Then each problem of
/// [`plan_block`] whose `(code, field)` the grammar pass has not reported, as
/// `IL-REJECT <code> <field>: <detail>` cut at 240 characters. A planning error
/// that is not a line's problem is one `APPLY il:` line. Empty: the block is valid.
/// Test: `check_prints_every_grammar_reject_and_the_planning_lines`,
/// `ilio_stop_first_reject_is_check_all_at_the_freeze`.
///
/// # Errors
/// A planning error that is not a datg refusal (`Invalid` is reported as an
/// `APPLY il:` line). The commit dry run returns no error: a failed directory
/// copy, lock or schema check there is dropped and left to the real write.
pub fn check_all(
    text: &str,
    st: &Json,
    lib: &Lib,
    who: &str,
    ctx: &mut Ctx,
    ledger: Option<&Ledger>,
) -> IlResult<Vec<String>> {
    let mut out = grammar(text, st, lib);
    if super::parse_block(text).is_none() {
        return Ok(out);
    }
    // `{tuple(x.split(" ", 3)[1:3]) for x in out}`: (code, "field:") already reported.
    let have: Vec<(String, String)> = out
        .iter()
        .map(|x| {
            let p: Vec<&str> = x.splitn(4, ' ').collect();
            let at = |i: usize| p.get(i).copied().unwrap_or("").to_owned();
            (at(1), at(2))
        })
        .collect();
    let problems = match plan_block(text, st, who, ctx, ledger) {
        Ok(p) => p.problems,
        Err(IlError::Invalid(m)) => vec![("APPLY".into(), "il".into(), m)],
        Err(e) => return Err(e),
    };
    for p in &problems {
        if !have.contains(&(p.0.clone(), format!("{}:", p.1))) {
            out.push(problem_line(p));
        }
    }
    Ok(out)
}

/// Why: `plan_block`: what `apply` would write and every line it would refuse.
/// What: [`plan`] on the snapshot `st` (the dashboard arm off, as `check` plans a
/// D/A item it cannot create), then the [`dry_run`] problems of its ops appended.
/// Test: `dry_run_refusals_report_through_the_reject_path`.
///
/// # Errors
/// `Invalid` from planning outside any one line.
pub fn plan_block(
    text: &str,
    st: &Json,
    who: &str,
    ctx: &mut Ctx,
    ledger: Option<&Ledger>,
) -> IlResult<Plan> {
    let mut p = plan(text, st, who, ctx.epoch(), true)?;
    let labelled: Vec<(&str, &Json)> = p.labels.iter().map(String::as_str).zip(&p.ops).collect();
    let more = dry_run(&labelled, st, ctx, ledger);
    p.problems.extend(more);
    Ok(p)
}

/// Why: `dry_run`: the checks the write itself makes are refusals of the block.
/// What: with datg fitting off, each op through `apply_act` or [`apply_op`] on a
/// copy of `st` (one problem per failing op, its datg message classed by
/// [`problem`]); then each D item not yet refused through [`dashboard_validate`]
/// (`DASH <label>:`); when none fails and a ledger is given, [`commit_dry_run`].
/// Nothing live is written; the caller's warnings are untouched.
/// Test: `a_length_refusal_is_classed_long`, `dry_run_refusals_report_through_the_reject_path`.
pub fn dry_run(
    labelled: &[(&str, &Json)],
    st: &Json,
    ctx: &Ctx,
    ledger: Option<&Ledger>,
) -> Vec<Problem> {
    let fit_was = set_fit(false);
    let mut sim = st.clone();
    let mut scratch = Ctx {
        clock: ctx.clock,
        env_session: ctx.env_session.clone(),
        warnings: Vec::new(),
    };
    let mut problems = Vec::new();
    for (label, op) in labelled {
        let r = if op.s("op") == "act" {
            act_record(op, scratch.epoch(), &scratch.env_session).map(|_| ())
        } else {
            apply_op(&mut sim, op, &mut scratch).map(|_| ())
        };
        if let Err(IlError::Invalid(m)) = r {
            problems.push(problem(label, &m));
        }
    }
    // #13005: step 2, `dashboard_validate`, one reject line per field (a labelled problem wins).
    for (label, op) in labelled {
        if op.s("op") == "add"
            && op.s("kind") == "D"
            && !problems.iter().any(|p| p.1 == *label)
            && let Err(m) = dashboard_validate(op)
        {
            problems.push(("DASH".into(), (*label).to_owned(), m));
        }
    }
    if problems.is_empty()
        && let Some(l) = ledger
    {
        let ops: Vec<Json> = labelled.iter().map(|(_, op)| (*op).clone()).collect();
        problems.extend(commit_dry_run(&ops, l, &mut scratch));
    }
    set_fit(fit_was);
    problems
}

/// Why: #13005: `dashboard_validate` runs the dashboard store's `create` on a
/// throwaway store, so a D the store would refuse is a `DASH` reject, not an OK.
/// What: the `check_recommended` rule of `dashboard-db.py` (2b2096bf06) on the
/// options `dashboard_doc` builds: more than one flagged option, or none flagged and
/// not exactly one labelled `(Recommended)`, is refused with the store's stderr line
/// (`dashboard-db: invalid_argument: item D01: ...`, the first D id of an empty store),
/// cut at 200 characters. A D with no options passes, as in the store.
/// Departures: the store's other create rules are not run here. Its D `detail` floor
/// is met by every planned D (`new_op` refuses under 120 characters), and owner text
/// is refused by the datg step above; its schema and level-lint warnings are not ported.
/// When the store prints level-lint warnings (e.g. a backticked word in a D detail),
/// Python puts them in front of the DASH message and Rust does not; the exit code,
/// reject code, field and metrics row are the same.
/// Test: `dry_run_refusals_report_through_the_reject_path` (`new_d_two_recommended`,
/// `new_d_no_recommended`, `new_d_two_labelled_recommended`,
/// `new_d_one_labelled_recommended`), `a_dashboard_refusal_writes_nothing`.
fn dashboard_validate(op: &Json) -> Result<(), String> {
    let opts = op.arr("opts");
    let flagged = opts
        .iter()
        .filter(|o| o.get("rec") == Some(&Json::Bool(true)))
        .count();
    let why = if flagged > 1 {
        format!("{flagged} options have recommended: true; exactly one is allowed")
    } else if flagged == 1 || opts.is_empty() {
        return Ok(());
    } else {
        // No option is flagged, so no label carries the " (Recommended)" `dashboard_doc` adds.
        let marked = opts
            .iter()
            .filter(|o| o.s("l").to_lowercase().contains("(recommended)"))
            .count();
        if marked == 1 {
            return Ok(());
        }
        let which = if marked == 0 {
            "no option"
        } else {
            "several options"
        };
        format!(
            "open decision has no option with recommended: true and {which} labelled \"(Recommended)\""
        )
    };
    let line = format!("dashboard-db: invalid_argument: item D01: {why}");
    Err(line.chars().take(200).collect())
}

/// Why: the state size bar (with its prune retry) is only known at commit.
/// What: `_commit_dry_run`: copies the ledger directory (no `*.tmp*` file) to a
/// fresh temp directory and runs [`Ledger::write_ops`] there; a datg refusal is
/// `SIZE state:` for `state.json would be ...`, else `APPLY state:`. The copy is
/// removed after.
/// Test: `dry_run_refusals_report_through_the_reject_path` (`state_over_the_size_bar`).
fn commit_dry_run(ops: &[Json], ledger: &Ledger, ctx: &mut Ctx) -> Vec<Problem> {
    let Ok(work) = scratch_dir() else {
        return Vec::new();
    };
    let r = copy_ledger(&ledger.paths.dir, &work).and_then(|()| {
        let copy = Ledger {
            paths: Paths::at(work.clone()),
            wait: ledger.wait,
            fault: None,
        };
        copy.write_ops(ctx, ops).map(|_| ())
    });
    let _ = std::fs::remove_dir_all(&work);
    match r {
        Err(IlError::Invalid(m)) => {
            let code = if m.contains("state.json would be") {
                "SIZE"
            } else {
                "APPLY"
            };
            vec![(code.into(), "state".into(), m)]
        }
        _ => Vec::new(),
    }
}

/// A new empty directory under the temp dir (`tempfile.mkdtemp(prefix="ilio-dry-")`).
fn scratch_dir() -> std::io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for n in 0..100u32 {
        let p = base.join(format!("ilio-dry-{}-{stamp}-{n}", std::process::id()));
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free ilio-dry directory"))
}

/// The regular files of `src` copied into `dst`, a writer's `*.tmp*` file skipped.
fn copy_ledger(src: &Path, dst: &Path) -> IlResult<()> {
    let io = |what: String| move |source| IlError::Io { what, source };
    for e in std::fs::read_dir(src).map_err(io(format!("read {}", src.display())))? {
        let e = e.map_err(io(format!("read {}", src.display())))?;
        let name = e.file_name();
        if !e.path().is_file() || name.to_string_lossy().contains(".tmp") {
            continue;
        }
        std::fs::copy(e.path(), dst.join(&name))
            .map_err(io(format!("copy {}", e.path().display())))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::problem;
    use crate::FakeClock;
    use crate::il::ilio::apply::plan;
    use crate::il::json::Json;
    use crate::il::ops::{Ctx, apply_op};

    /// Why: `plan_block` sends `int(pct)` to datg's pulse: a non-ASCII digit passes and
    /// stores its value, and over 100 is None (check_all's PCT line reports it).
    /// What: the planned pulse op for `pct: ٥٠` carries `"50"` and stores 50, as the freeze
    /// `ilio.py apply` stores 50 on `base_datg`; `pct: 101` carries null.
    /// Test: this test.
    #[test]
    fn plan_sends_int_pct_and_null_over_100() {
        let st = Json::parse(
            r#"{"code":"fx","v":1,"next":{"G":"02","D":"01","A":"01","T":"02"},"goals":[{"id":"fx-G01","rank":1,"title":"g","finish":"","status":"active","maps":""}],"items":[],"tasks":[{"id":"fx-T01","goal":"fx-G01","title":"t","status":"running","to":"","outcome":"","pct":40}],"session":{}}"#,
        )
        .expect("state");
        let pulse = |pct: &str| {
            let text = format!("```il\ntask: fx-T01\ndone: x\npct: {pct}\nnext: y\n```\n");
            let p = plan(&text, &st, "tm-architect", 0, true).expect("plan");
            p.ops
                .into_iter()
                .find(|o| o.s("op") == "pulse" && o.get("pct").is_some())
                .expect("pulse op")
        };
        let op = pulse("\u{665}\u{660}");
        assert_eq!(op.get("pct"), Some(&Json::from("50")));
        let clock = FakeClock::new(0.0);
        let mut ctx = Ctx {
            clock: &clock,
            env_session: String::new(),
            warnings: Vec::new(),
        };
        let mut sim = st.clone();
        apply_op(&mut sim, &op, &mut ctx).expect("pulse applies");
        assert_eq!(sim.arr("tasks")[0].i("pct"), Some(50));
        assert_eq!(pulse("101").get("pct"), Some(&Json::Null));
    }

    /// `_problem` on the datg messages the dry run meets (`LIM_MSG`, `SES_MSG`), from the
    /// freeze `ilio.py`. The session form has no recorded case: the port's session cap
    /// differs from the freeze's (#13005 report), so the class is pinned here.
    #[test]
    fn problem_classes_session_and_length_refusals() {
        let p = |lab: &str, msg: &str| {
            let (c, l, d) = problem(lab, msg);
            format!("{c} {l}: {d}")
        };
        assert_eq!(
            p("next", "session record would be 9000 B (> 8192 B limit)"),
            "SESSION next: 9000 > 8192 bytes"
        );
        assert_eq!(
            p("pct", "remaining must be one line, <= 80 chars (got 86)"),
            "LONG remaining: 86 > 80"
        );
        assert_eq!(
            p(
                "pct",
                "progress_note must be one line, <= 400 chars (got 401)"
            ),
            "LONG done: 401 > 400"
        );
        assert_eq!(
            p(
                "new[2]",
                "done_when must be one line, <= 300 chars (got 307)"
            ),
            "LONG new[2]: 307 > 300 (done_when)"
        );
        assert_eq!(
            p("act", "act goal must be one line, <= 24 chars (got 27)"),
            "LONG act: 27 > 24"
        );
        assert_eq!(
            p("next", "close needs --outcome"),
            "APPLY next: close needs --outcome"
        );
    }
}
