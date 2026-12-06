//! One run of `il_dashboard_sync.py`: `main` after the command line (#12294 W3e-3).
//!
//! Why: the order of the script's steps is part of its contract (the token
//! push lands first; the IL closes before the creates; parking after the
//! closes it reads), and its stdout is one line per change plus a summary.
//! What: [`sync`] takes the lock (a real run), reads the IL and the items,
//! pushes token actuals, then runs each planner and its writes in the
//! script's order, the steering sweep and the opt-in PM sweep; it returns the
//! exit code (1 when any write failed).
//! Test: `ilsync_goldens_replay_against_the_port`, `tests/ilsync_ported.rs`.

use std::collections::HashMap;
use std::path::Path;

use super::docs::{dumps, head, new_decision, new_task};
use super::plan::{Parking, il_outcome, park_body, plan, plan_il_closes, plan_items, plan_mirror};
use super::plan::{plan_parking, plan_priority, plan_reminders};
use super::run::{Cx, log_overwrites};
use super::{Crash, acquire, cut, data, id_of, real_error, sv};
use crate::il::Json;
use crate::il::json::obj;
use crate::pystr::strip;
use crate::tasks::track::steer;

/// The parsed command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--il-project`.
    pub il_project: String,
    /// The PM root to sweep (`--pm-root`, or the default with `--pm-sweep`).
    pub pm_root: Option<String>,
    /// `--tasks-db` (`""` skips the token step).
    pub tasks_db: String,
    /// The store the lock is keyed on (`DASHBOARD_ROOT` or the default).
    pub lock_root: String,
}

/// `json.loads(stdout)['id']` of a create.
///
/// # Errors
/// Output that is not an object with an `id`.
pub fn created_id(stdout: &str) -> Result<String, Crash> {
    let v = Json::parse(stdout).map_err(|e| Crash::new("json.decoder.JSONDecodeError", e))?;
    v.get("id")
        .map(Json::py_str)
        .ok_or_else(|| Crash::new("KeyError", "'id'"))
}

fn line(out: &mut String, s: &str) {
    out.push_str(s);
    out.push('\n');
}

fn status(p: &super::run::Proc) -> String {
    if p.code == 0 {
        "ok".to_owned()
    } else {
        format!("ERROR {}", real_error(&p.stderr))
    }
}

/// `sorted(body)` / `[o[0] for o in over]` as Python prints a list of strings.
fn str_list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let shown: Vec<String> = names.map(crate::pystr::py_repr).collect();
    format!("[{}]", shown.join(", "))
}

/// Why: token actuals land on the IL tasks first, so the digest and the dashboard show the same numbers.
/// What: `task_reconcile.push` on the IL when `tasks.db` has usage data;
/// returns true when it wrote (the caller re-reads the IL). A missing or
/// unreadable database skips the step; a failed push is printed and the
/// sync goes on (its push time is not recorded, so it is planned again).
/// Test: `test_unreadable_tasks_db_skips_only_the_token_step`,
/// `test_sync_reports_a_failed_token_push_and_carries_on`.
fn tokens(cx: &Cx<'_>, a: &Args, out: &mut String) -> bool {
    use crate::tasks::track::reconcile;
    let db = Path::new(&a.tasks_db);
    match reconcile::open_ro(db) {
        Err(e) => line(out, &format!("tokens: skipped ({e})")),
        Ok(false) => line(
            out,
            &format!("tokens: skipped (no usage data in {})", a.tasks_db),
        ),
        Ok(true) => {
            let state = super::parent_abs(db).join("task-reconcile-push.json");
            let w = crate::il::Where {
                project: a.il_project.clone().into(),
                env_session: (cx.env)("DATG_SESSION"),
                tmux_pane: (cx.env)("TMUX_PANE"),
                state_dir: (cx.env)("DATG_STATE_DIR").map(Into::into),
                ..crate::il::Where::default()
            };
            let pushed = crate::il::resolve(&w)
                .map_err(|e| format!("DatgError: {e}"))
                .and_then(|paths| reconcile::push_at(&paths, &state, db, false, cx.clock));
            match pushed {
                Ok(plan) => return !plan.is_empty(),
                Err(e) => line(out, &format!("tokens: ERROR {e}")),
            }
        }
    }
    false
}

fn steer_items(items: &[Json]) -> Vec<steer::Item> {
    items
        .iter()
        .map(|it| steer::Item {
            id: id_of(it),
            version: it.get("version").and_then(Json::as_i64).unwrap_or(0),
            data: data(it).clone(),
        })
        .collect()
}

/// Why: an answered D/A that names a task becomes a line in that task's Steering log.
/// What: `task_steer.sweep_answers(items, env, dry_run)` with the owner's
/// name from config: per answer, re-list the items, append the entry pinned
/// to the task item's version, then stamp the answered item once. A failure
/// is printed to stderr and never fails the sync, as in the script.
/// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `write-failures`).
fn steering(cx: &Cx<'_>, items: &[Json], dry: bool, out: &mut String, err: &mut String) {
    let listed = steer_items(items);
    for (iid, ver, r, text) in steer::plan_answers(&listed, &cx.owner) {
        if steer::find_task(&listed, &r).is_none() {
            continue;
        }
        if dry {
            line(
                out,
                &format!("would log steering on {r}: {}", cut(&text, 80)),
            );
            continue;
        }
        let fresh = match cx.steer_db(&["list", "items"]) {
            Err(e) => Err(e.to_string()),
            Ok(p) if p.code != 0 => {
                let why = if p.stderr.is_empty() {
                    &p.stdout
                } else {
                    &p.stderr
                };
                Err(format!("RuntimeError: {}", cut(strip(why), 200)))
            }
            Ok(p) => match Json::parse(&p.stdout) {
                Ok(Json::Arr(a)) => Ok(steer_items(&a)),
                Ok(_) => Err("TypeError: the item list is not a list".to_owned()),
                Err(e) => Err(format!("JSONDecodeError: {e}")),
            },
        };
        let fresh = match fresh {
            Ok(f) => f,
            Err(e) => {
                line(err, &format!("task_steer: sweep: {e}"));
                break;
            }
        };
        let ok = match steer::plan_append(&fresh, &r, &text, &cx.owner, &cx.now()) {
            None => false,
            Some(w) => {
                let (v, body) = (w.if_version.to_string(), dumps(&w.patch));
                match cx.steer_db(&[
                    "update",
                    "items",
                    &w.id,
                    "--json",
                    &body,
                    "--if-version",
                    &v,
                ]) {
                    Err(e) => {
                        line(err, &format!("task_steer: {e}"));
                        false
                    }
                    Ok(p) => {
                        if p.code != 0 {
                            let why = if p.stderr.is_empty() {
                                &p.stdout
                            } else {
                                &p.stderr
                            };
                            line(err, &format!("task_steer: {}", cut(strip(why), 200)));
                        }
                        p.code == 0
                    }
                }
            }
        };
        if ok {
            let stamp = dumps(&obj([("steer_logged_at", cx.now().into())]));
            if let Err(e) = cx.steer_db(&[
                "update",
                "items",
                &iid,
                "--json",
                &stamp,
                "--if-version",
                &ver.to_string(),
            ]) {
                line(err, &format!("task_steer: sweep: {e}"));
                break;
            }
        }
    }
}

/// Why: the whole run, in the script's order; see the module doc.
/// What: `main(argv)` after parsing: returns the exit code; `out` / `err`
/// receive stdout / stderr.
/// Test: `ilsync_goldens_replay_against_the_port`.
///
/// # Errors
/// What the script would raise (an unreadable IL or item list, a child that
/// cannot be started); the caller prints it and exits 1.
pub fn sync(cx: &Cx<'_>, a: &Args, out: &mut String, err: &mut String) -> Result<i32, Crash> {
    let dry = a.dry_run;
    // A real run holds the lock until it ends; a dry run writes nothing and needs none.
    let _held = if dry {
        None
    } else {
        match acquire(&a.lock_root, cx.lock_wait, cx.env)? {
            Some(f) => Some(f),
            None => {
                line(
                    out,
                    &format!(
                        "il_dashboard_sync: another run held the lock for {}s; skipped",
                        cx.lock_wait.as_secs()
                    ),
                );
                return Ok(0);
            }
        }
    };
    let mut il = cx.load_il(&a.il_project)?;
    let items = cx.dash_items()?;
    if !dry && !a.tasks_db.is_empty() && tokens(cx, a, out) {
        il = cx.load_il(&a.il_project)?;
    }
    let mut bumped: HashMap<String, i64> = HashMap::new();
    let failed: std::cell::RefCell<Option<Crash>> = std::cell::RefCell::new(None);
    let look = |task_kind: bool, id: &str| match cx.archived(&a.il_project, id, task_kind) {
        Ok(v) => v,
        Err(e) => {
            failed.borrow_mut().get_or_insert(e);
            None
        }
    };
    let (creates, closes) = plan(&il, &items, &mut |id: &str| look(true, id), cx.prefix)?;
    let now = cx.clock.now_unix();
    let (dcreates, dcloses) =
        plan_items(&il, &items, &mut |id: &str| look(false, id), cx.prefix, now)?;
    if let Some(e) = failed.into_inner() {
        return Err(e);
    }
    let mut errs = 0usize;
    for (i, it) in plan_il_closes(&il, &items, cx.prefix) {
        let outcome = il_outcome(&it);
        let iid = sv(&i, "id").unwrap_or("");
        if dry {
            line(out, &format!("would close IL {iid}: {}", cut(&outcome, 80)));
            continue;
        }
        let p = cx.datg(&[
            "--project",
            &a.il_project,
            "close",
            iid,
            "--outcome",
            &outcome,
        ])?;
        errs += usize::from(p.code != 0);
        line(out, &format!("close IL {iid}: {}", status(&p)));
    }
    for i in &dcreates {
        let body = new_decision(i, cx.prefix, Some(&il), err)?;
        let pre = if sv(&body, "kind") == Some("decision") {
            "D"
        } else {
            "B"
        };
        let iid = i.get("id").map_or_else(String::new, Json::py_str);
        if body.get("task").is_none() {
            line(
                out,
                &format!("note {iid}: no task to link (goal has no single open task)"),
            );
        }
        let title = head(body.get("title").unwrap_or(&Json::Null), 80);
        if dry {
            line(out, &format!("would create {pre} for {iid}: {title}"));
            continue;
        }
        let p = cx.db(&[
            "--actor",
            "il-sync",
            "create",
            "items",
            pre,
            "--json",
            &dumps(&body),
        ])?;
        errs += usize::from(p.code != 0);
        let shown = if p.code == 0 {
            created_id(&p.stdout)?
        } else {
            status(&p)
        };
        line(out, &format!("create {iid}: {shown}"));
    }
    let closes: Vec<_> = closes.into_iter().chain(dcloses).collect();
    for t in &creates {
        let body = new_task(t, cx.prefix, Some(&il), &cx.now(), err)?;
        let tid = t.get("id").map_or_else(String::new, Json::py_str);
        if dry {
            line(
                out,
                &format!(
                    "would create T for {tid}: {}",
                    head(body.get("title").unwrap_or(&Json::Null), 80)
                ),
            );
            continue;
        }
        let p = cx.db(&[
            "--actor",
            "il-sync",
            "create",
            "items",
            "T",
            "--json",
            &dumps(&body),
        ])?;
        errs += usize::from(p.code != 0);
        let shown = if p.code == 0 {
            created_id(&p.stdout)?
        } else {
            status(&p)
        };
        line(out, &format!("create {tid}: {shown}"));
    }
    steering(cx, &items, dry, out, err);
    for (iid, ver, t) in &closes {
        let o = t
            .get("outcome")
            .filter(|v| v.truthy())
            .map_or_else(String::new, Json::py_str);
        let o = strip(&o);
        let outcome = if o.is_empty() {
            "closed in the IL (no outcome recorded)"
        } else {
            o
        };
        let tid = t.get("id").map_or_else(String::new, Json::py_str);
        if dry {
            line(
                out,
                &format!(
                    "would mark {iid} done (il {tid} closed): {}",
                    cut(outcome, 80)
                ),
            );
            continue;
        }
        let ts = cx.now();
        let body = obj([
            ("status", "done".into()),
            ("done_at", ts.as_str().into()),
            ("status_at", ts.as_str().into()),
            ("updated", ts.as_str().into()),
            ("status_note", outcome.into()),
            ("outcome", outcome.into()),
        ]);
        let p = cx.upd(iid, *ver, &body, &mut bumped)?;
        errs += usize::from(p.code != 0);
        line(out, &format!("done {iid} (il {tid}): {}", status(&p)));
    }
    for (iid, ver, want) in plan_reminders(&il, &items, cx.prefix)? {
        let want = want.unwrap_or(Json::Null);
        if dry {
            let shown = crate::pyval::repr(&crate::pyval::from_json(&want));
            line(out, &format!("would set {iid} reminder: {shown}"));
            continue;
        }
        let p = cx.upd(&iid, ver, &obj([("reminder", want)]), &mut bumped)?;
        errs += usize::from(p.code != 0);
        line(out, &format!("reminder {iid}: {}", status(&p)));
    }
    let (backs, mirrors) = plan_priority(&il, &items, cx.prefix)?;
    for (iid, ver, ilid, n) in backs {
        // The owner wins: the IL task takes the dashboard's priority, then the item's pending flag clears.
        let n = n.py_str();
        if dry {
            line(
                out,
                &format!("would set IL {ilid} priority {n} (owner, from {iid})"),
            );
            continue;
        }
        let mut p = cx.datg(&[
            "--project",
            &a.il_project,
            "update",
            &ilid,
            "--priority",
            &n,
        ])?;
        if p.code == 0 {
            p = cx.upd(&iid, ver, &obj([("priority_by", "".into())]), &mut bumped)?;
        }
        errs += usize::from(p.code != 0);
        line(
            out,
            &format!("priority IL {ilid} <- {iid} P{n}: {}", status(&p)),
        );
    }
    for (iid, ver, n) in mirrors {
        if dry {
            line(out, &format!("would set {iid} priority: P{n}"));
            continue;
        }
        let p = cx.upd(&iid, ver, &obj([("priority", Json::Int(n))]), &mut bumped)?;
        errs += usize::from(p.code != 0);
        line(out, &format!("priority {iid}: {}", status(&p)));
    }
    let Parking {
        parks,
        reopens,
        unlinked,
        il_parks,
    } = plan_parking(&il, &items, &closes, cx.prefix)?;
    for (ilid, iid) in il_parks {
        // The owner parked it on the page: the IL task follows.
        if dry {
            line(out, &format!("would park IL {ilid} (owner park of {iid})"));
            continue;
        }
        let p = cx.datg(&[
            "--project",
            &a.il_project,
            "update",
            &ilid,
            "--status",
            "parked",
        ])?;
        errs += usize::from(p.code != 0);
        line(out, &format!("park IL {ilid} <- {iid}: {}", status(&p)));
    }
    for (iid, ver, note) in parks {
        if dry {
            let why = if note.is_empty() {
                String::new()
            } else {
                format!(" ({note})")
            };
            line(out, &format!("would park {iid}{why}"));
            continue;
        }
        let p = cx.upd(&iid, ver, &park_body(&note, &cx.now()), &mut bumped)?;
        errs += usize::from(p.code != 0);
        line(out, &format!("park {iid}: {}", status(&p)));
    }
    for (iid, ver) in reopens {
        if dry {
            line(out, &format!("would reopen {iid}"));
            continue;
        }
        let body = obj([
            ("status", "open".into()),
            ("parked", Json::Null),
            ("parked_until", Json::Null),
        ]);
        let p = cx.upd(&iid, ver, &body, &mut bumped)?;
        errs += usize::from(p.code != 0);
        line(out, &format!("reopen {iid}: {}", status(&p)));
    }
    for (iid, ver, body, over) in plan_mirror(&il, &items, cx.prefix)? {
        // IL -> item, one direction: pct, note, remaining, tokens (a hand edit is overwritten and logged).
        let ilid = items
            .iter()
            .find(|x| id_of(x) == iid)
            .map(|x| {
                let d = data(x);
                match d.get("il").filter(|v| v.truthy()) {
                    Some(v) => v.clone(),
                    None => d.get("task").cloned().unwrap_or(Json::Null),
                }
            })
            .unwrap_or_else(|| "".into());
        let fields = str_list(over.iter().map(|o| o.0.as_str()));
        if dry {
            let mut keys: Vec<&str> = body.entries().iter().map(|(k, _)| k.as_str()).collect();
            keys.sort_unstable();
            let edit = if over.is_empty() {
                String::new()
            } else {
                format!(" (overwrites hand edit {fields})")
            };
            line(
                out,
                &format!("would mirror {iid}: {}{edit}", str_list(keys.into_iter())),
            );
            continue;
        }
        let p = cx.mirror_write(&iid, ver, &body, &mut bumped, &il, 3)?;
        errs += usize::from(p.code != 0);
        if p.code == 0 {
            log_overwrites(&iid, &ilid, &over, &cx.mirror_log, &cx.now())?;
        }
        let edit = if !over.is_empty() && p.code == 0 {
            format!(" (overwrote hand edit {fields})")
        } else {
            String::new()
        };
        line(out, &format!("mirror {iid}: {}{edit}", status(&p)));
    }
    if !unlinked.is_empty() {
        let shown: Vec<String> = unlinked
            .iter()
            .map(|(i, t)| format!("{i} {}", cut(t, 60)))
            .collect();
        line(
            out,
            &format!(
                "unlinked open T items ({}; no il or unknown IL task, not changed): {}",
                unlinked.len(),
                shown.join("; ")
            ),
        );
    }
    let mut pm_created = 0;
    if let Some(root) = &a.pm_root {
        let mut all = items.clone();
        let (c, e, _needs) = super::pm::pm_sweep(cx, Path::new(root), &mut all, dry, out)?;
        pm_created = c;
        errs += e;
    }
    let (verb, tag) = if dry {
        ("would_", " (dry-run)")
    } else {
        ("", "")
    };
    let made = creates.len() + dcreates.len() + pm_created;
    line(
        out,
        &format!(
            "il_dashboard_sync{tag}: {verb}create={made} {verb}close={} errors={errs}",
            closes.len()
        ),
    );
    Ok(i32::from(errs > 0))
}
