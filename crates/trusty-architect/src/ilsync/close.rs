//! A ledger close reaches the dashboard at once: `il_dashboard_sync.close_task`
//! and `datg.close_on_dashboard` (#12294, Architect `b9538e34a3`, `9025095acf`,
//! `b6f466e86f`, `9f42dfee19`).
//!
//! Why: an Architect task closed in the ledger stayed open on the dashboard
//! until the next sync run, and a failed sync was silent. The hook path must
//! not hang on a stuck `dashboard-db` either.
//! What: [`close_on_dashboard`] (`datg.py` 1393-1419) runs [`close_task`]
//! (`il_dashboard_sync.py` 229-275) for each `ar-T` task a `done` event
//! closed, on its archived record, when `DASHBOARD_ROOT` is set or the ledger
//! is the Architect's own (`<checkout>/local/il/.trusty-mpm/datg`). Each result
//! is one `datg: [warning: ]dashboard: ...` line for stderr; nothing fails the
//! close. `wait: None` is the `datg` commands' form: the sync lock waits
//! [`CLOSE_LOCK_WAIT`] and each call gets the ilsync child bound
//! ([`super::run::CHILD_TIMEOUT`], 300 s; #12294: the script's datg commands wait without one). `wait: Some(w)` is the hook
//! path's (`ilio.apply_block` passes 0): each call gets [`CLOSE_CALL_TIMEOUT`],
//! all closes together [`CLOSE_DEADLINE`]. A timeout or a passed deadline is
//! a `warning:` line the next sync run retries.
//! Departures, each marked `// #12294:`: the dashboard-db command is
//! `DASHBOARD_DB_CMD` (shell-split) or the sibling `trusty-architect-dashboard-db`,
//! as [`super::cli`] resolves it; a bounded call kills the child's whole process
//! group; the `TimeoutExpired` text names this command, not `[python, -I, DB]`.
//! Test: `tests/ledger_close_dashboard.rs`.

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::docs::dumps;
use super::run::{CHILD_TIMEOUT, Proc, now_utc};
use super::{Crash, OPEN, acquire, cut, data, id_of, is_in, ref_of, sv, ver_of};
use crate::Clock;
use crate::il::json::obj;
use crate::il::prune::archive_lookup;
use crate::il::{Ev, Json, Paths};
use crate::process::{RunFailure, run_bounded_group};
use crate::pystr::{py_repr, splitlines, strip};

/// `CLOSE_LOCK_WAIT_S`: how long a `datg` command waits for a sync run's lock.
pub const CLOSE_LOCK_WAIT: Duration = Duration::from_secs(15);
/// `CLOSE_CALL_TIMEOUT_S`: the hook path's bound on one dashboard-db call.
pub const CLOSE_CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// `CLOSE_DEADLINE_S`: the hook path's bound on every close of one apply together.
pub const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

/// The hook path's bounds: each dashboard-db call, and the monotonic deadline of the whole step.
#[derive(Debug, Clone, Copy)]
pub struct Bound {
    /// The bound on one call.
    pub call: Duration,
    /// When the whole step must be over.
    pub deadline: Instant,
}

impl Bound {
    /// [`CLOSE_CALL_TIMEOUT`] per call, [`CLOSE_DEADLINE`] from now (`datg.py` 1410-1411).
    pub fn hook() -> Self {
        Self {
            call: CLOSE_CALL_TIMEOUT,
            deadline: Instant::now() + CLOSE_DEADLINE,
        }
    }
}

/// Runs one dashboard-db command; a timeout is a `TimeoutExpired` [`Crash`].
pub trait DashDb {
    /// `db(args, env, timeout)`; `None` is the `datg` commands' call, bounded at
    /// [`super::run::CHILD_TIMEOUT`] (#12294: `datg.py` 1400 leaves it unbounded).
    ///
    /// # Errors
    /// `TimeoutExpired` past `timeout` (the child is killed); a spawn or wait failure.
    fn run(&self, args: &[String], timeout: Option<Duration>) -> Result<Proc, Crash>;
}

/// The real dashboard-db: `cmd` plus the arguments, the process environment, `DASHBOARD_ROOT` set.
pub struct SystemDashDb {
    /// The command and its leading arguments.
    pub cmd: Vec<String>,
    /// `DASHBOARD_ROOT` for the child, when set.
    pub root: Option<String>,
}

/// Python `str(float)` for a timeout in seconds: `5` stays `5`, a fraction prints in full.
fn secs_text(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 {
        format!("{}", d.as_secs())
    } else {
        format!("{s:?}")
    }
}

impl DashDb for SystemDashDb {
    fn run(&self, args: &[String], timeout: Option<Duration>) -> Result<Proc, Crash> {
        let Some((prog, pre)) = self.cmd.split_first() else {
            return Err(Crash::new(
                "FileNotFoundError",
                "no dashboard-db command configured",
            ));
        };
        let mut cmd = Command::new(prog);
        cmd.args(pre).args(args).stdin(Stdio::null());
        if let Some(root) = &self.root {
            cmd.env("DASHBOARD_ROOT", root);
        }
        // #12294: no child runs unbounded; the datg commands' calls take the ilsync child bound.
        let t = timeout.unwrap_or(CHILD_TIMEOUT);
        // #12294: the group is killed, so a grandchild holding the pipes cannot outlive the bound.
        let ran = run_bounded_group(cmd, t).map(|f| (f.status, f.stdout, f.stderr));
        match ran {
            Ok((status, stdout, stderr)) => Ok(Proc {
                code: status
                    .code()
                    .unwrap_or_else(|| -status.signal().unwrap_or(1)),
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            }),
            Err(RunFailure::Timeout) => {
                let argv: Vec<String> = self.cmd.iter().chain(args).map(|a| py_repr(a)).collect();
                Err(Crash::new(
                    "TimeoutExpired",
                    format!(
                        "Command '[{}]' timed out after {} seconds",
                        argv.join(", "),
                        secs_text(t)
                    ),
                ))
            }
            Err(RunFailure::Spawn(e)) => {
                let class = if e.kind() == std::io::ErrorKind::NotFound {
                    "FileNotFoundError"
                } else {
                    "OSError"
                };
                Err(Crash::new(class, crate::writers::errno_text(&e, prog)))
            }
            Err(RunFailure::Wait(e)) => Err(Crash::new("OSError", e.to_string())),
        }
    }
}

/// What a close reads besides the task: the command, the environment, the clock.
pub struct Dash<'a> {
    /// The dashboard-db runner.
    pub db: &'a dyn DashDb,
    /// The environment (`DASHBOARD_ROOT`, the lock's temp dir).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// `now_utc()` for the done body.
    pub clock: &'a dyn Clock,
    /// The Architect checkout (the scripts' `ROOT`), when the ledger sits in one.
    pub checkout: Option<PathBuf>,
}

/// `_left(timeout, deadline)`: the next call's timeout, capped by what is left
/// before the deadline; `TimeoutError` once none is (`il_dashboard_sync.py` 234-241).
fn left(bound: Option<Bound>) -> Result<Option<Duration>, Crash> {
    let Some(b) = bound else {
        return Ok(None);
    };
    let rest = b.deadline.saturating_duration_since(Instant::now());
    if rest.is_zero() {
        return Err(Crash::new(
            "TimeoutError",
            "dashboard close deadline passed",
        ));
    }
    Ok(Some(b.call.min(rest)))
}

/// `done_body(t, ts)`: the write that marks a dashboard task item done; its outcome is the status note.
fn done_body(t: &Json, ts: &str) -> Json {
    // As `sync.rs` reads `(t.get("outcome") or "").strip()`.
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
    obj([
        ("status", "done".into()),
        ("done_at", ts.into()),
        ("status_at", ts.into()),
        ("updated", ts.into()),
        ("status_note", outcome.into()),
        ("outcome", outcome.into()),
    ])
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

/// `type(e).__name__: str(e)[:160]`.
fn crash_text(e: &Crash) -> String {
    format!("{}: {}", e.class, cut(&e.text, 160))
}

/// Why: a ledger close reached the dashboard only on the next sync run, and a failure there was silent.
/// What: `close_task(t, env, wait_s, timeout, deadline)` (`il_dashboard_sync.py` 244-275): under
/// the sync lock on `root` (waiting `wait`), marks every open dashboard task item linked to
/// `t["id"]` (`il`, else `task`) done. Returns `[(ok, line)]`; `ok` false leaves the item
/// open for the next sync run. Never fails. `bound` is the hook path's limit (`None`: each call at `CHILD_TIMEOUT`).
/// Test: `ilio_apply_close_marks_the_linked_dashboard_task_done`,
/// `ledger_close_calls_dashboard_db_with_bounded_timeout`,
/// `ilio_apply_close_keeps_the_ledger_close_when_the_dashboard_update_fails`,
/// `ilio_apply_close_tries_the_sync_lock_once`.
pub fn close_task(
    d: &Dash<'_>,
    root: &str,
    t: &Json,
    wait: Duration,
    bound: Option<Bound>,
) -> Vec<(bool, String)> {
    let tid = t.get("id").map_or_else(String::new, Json::py_str);
    close_inner(d, root, &tid, t, wait, bound).unwrap_or_else(|e| {
        vec![(
            false,
            format!(
                "{tid} not closed on the dashboard ({}); il_dashboard_sync retries it",
                crash_text(&e)
            ),
        )]
    })
}

/// The body of [`close_task`]; an `Err` is the script's outer `except Exception`.
fn close_inner(
    d: &Dash<'_>,
    root: &str,
    tid: &str,
    t: &Json,
    wait: Duration,
    bound: Option<Bound>,
) -> Result<Vec<(bool, String)>, Crash> {
    left(bound)?; // a passed deadline skips the lock too
    let Some(_held) = acquire(root, wait, d.env)? else {
        return Ok(vec![(
            false,
            format!(
                "{tid} not closed on the dashboard (il_dashboard_sync held the lock {}s); il_dashboard_sync retries it",
                wait.as_secs()
            ),
        )]);
    };
    let p = d.db.run(&strings(&["list", "items"]), left(bound)?)?;
    if p.code != 0 {
        let why = cut(strip(&p.stderr), 200);
        return Err(Crash::new(
            "RuntimeError",
            format!("dashboard-db list failed: {why}"),
        ));
    }
    let items = match Json::parse(&p.stdout).map_err(|e| Crash::new("JSONDecodeError", e))? {
        Json::Arr(a) => a,
        other => {
            return Err(Crash::new(
                "TypeError",
                format!(
                    "'{}' object is not a list of items",
                    crate::ilcron::type_name(&other)
                ),
            ));
        }
    };
    let hits: Vec<&Json> = items
        .iter()
        .filter(|it| {
            let dd = data(it);
            sv(dd, "kind") == Some("task") && is_in(dd, "status", &OPEN) && ref_of(dd) == Some(tid)
        })
        .collect();
    if hits.is_empty() {
        return Ok(vec![(
            true,
            format!("no open dashboard task links {tid} (il/task); dashboard unchanged"),
        )]);
    }
    let mut out = Vec::new();
    for it in hits {
        if it.get("id").is_none() {
            return Err(Crash::new("KeyError", "'id'"));
        }
        let iid = id_of(it);
        let ver = ver_of(it)?;
        let body = dumps(&done_body(t, &now_utc(d.clock)));
        let args = strings(&[
            "--actor",
            "il-sync",
            "update",
            "items",
            &iid,
            "--if-version",
            &ver.to_string(),
            "--json",
            &body,
        ]);
        // `except (subprocess.TimeoutExpired, TimeoutError)`: this item only; anything else is the outer arm.
        let ran = left(bound).and_then(|to| d.db.run(&args, to));
        let p = match ran {
            Ok(p) => p,
            Err(e) if e.class == "TimeoutExpired" || e.class == "TimeoutError" => {
                out.push((
                    false,
                    format!(
                        "{tid} not closed on {iid} ({}); il_dashboard_sync retries it",
                        crash_text(&e)
                    ),
                ));
                continue;
            }
            Err(e) => return Err(e),
        };
        if p.code == 0 {
            out.push((true, format!("{iid} done ({tid})")));
        } else {
            // The last real stderr line: a traceback's exception.
            // #12294: filter on the raw line, as Python does
            let real: Vec<&str> = splitlines(&p.stderr)
                .into_iter()
                .filter(|l| !l.starts_with("warning:"))
                .map(strip)
                .filter(|l| !l.is_empty())
                .collect();
            let cause = real
                .last()
                .map_or_else(|| format!("exit {}", p.code), |l| (*l).to_owned());
            out.push((
                false,
                format!(
                    "{tid} not closed on {iid} ({}); il_dashboard_sync retries it",
                    cut(&cause, 160)
                ),
            ));
        }
    }
    Ok(out)
}

/// `ARCHITECT_IL`: the ledger `il_dashboard_sync` mirrors, under `checkout`.
fn architect_il(checkout: &Path) -> PathBuf {
    checkout.join("local/il/.trusty-mpm/datg")
}

/// Why: a task closed in the ledger must close on the dashboard in the same command or apply.
/// What: `close_on_dashboard(project, evs, wait_s)` (`datg.py` 1393-1419): the `ar-T` ids of
/// `done` events, when `DASHBOARD_ROOT` is set or `ledger` is the Architect's own ledger; each
/// task's archived record goes through [`close_task`]. `wait: None` is the `datg` commands'
/// form (lock wait [`CLOSE_LOCK_WAIT`], each call at `CHILD_TIMEOUT`, 300 s); `Some(w)` the hook path's (lock wait
/// `w`, [`Bound::hook`]). Returns the stderr lines, `datg: [warning: ]dashboard: ...`.
/// Test: `ilio_apply_close_marks_the_linked_dashboard_task_done`,
/// `ledger_close_calls_dashboard_db_with_bounded_timeout`,
/// `datg_close_reaches_the_dashboard_past_the_hook_bound`.
pub fn close_on_dashboard(
    d: &Dash<'_>,
    ledger: &Paths,
    evs: &[Ev],
    wait: Option<Duration>,
) -> Vec<String> {
    let tids: Vec<&str> = evs
        .iter()
        .filter(|e| e.ev == "done" && e.id.starts_with("ar-T"))
        .map(|e| e.id.as_str())
        .collect();
    let dash_root = (d.env)("DASHBOARD_ROOT").filter(|v| !v.is_empty());
    let real = |p: &Path| crate::lifecycle::pyos::realpath(&p.to_string_lossy());
    let is_architect = d
        .checkout
        .as_deref()
        .is_some_and(|ck| real(&ledger.dir) == real(&architect_il(ck)));
    if tids.is_empty() || (dash_root.is_none() && !is_architect) {
        return Vec::new();
    }
    // `dash_root(env)`: DASHBOARD_ROOT, else `<ROOT>/local/owner-queue`.
    let root = dash_root.unwrap_or_else(|| {
        d.checkout
            .as_deref()
            .map(|ck| ck.join("local/owner-queue").to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let (lock_wait, bound) = match wait {
        None => (CLOSE_LOCK_WAIT, None),
        Some(w) => (w, Some(Bound::hook())),
    };
    let mut lines = Vec::new();
    for tid in tids {
        let item = archive_lookup(ledger, tid).and_then(|s| {
            Json::parse(&s)
                .map_err(crate::il::IlError::Invalid)?
                .get("item")
                .cloned()
                .ok_or_else(|| crate::il::IlError::Invalid("'item'".to_owned()))
        });
        let t = match item {
            Ok(t) => t,
            Err(e) => {
                lines.push(format!(
                    "datg: warning: dashboard: {tid} not closed on the dashboard (archive record: {e}); il_dashboard_sync retries it"
                ));
                continue;
            }
        };
        for (ok, line) in close_task(d, &root, &t, lock_wait, bound) {
            let warn = if ok { "" } else { "warning: " };
            lines.push(format!("datg: {warn}dashboard: {line}"));
        }
    }
    lines
}

/// Why: the `datg` commands and the `ilio apply` verb run in a process whose environment names
/// the dashboard; one place builds the real [`Dash`] for both.
/// What: [`close_on_dashboard`] with `DASHBOARD_DB_CMD` (shell-split) or the sibling
/// `trusty-architect-dashboard-db` binary, and the checkout found above the ledger. A
/// `DASHBOARD_DB_CMD` that does not split is one warning naming every task, as `datg.py`
/// 1405-1407 reports a sync module that does not load.
/// Test: `ilio_apply_close_marks_the_linked_dashboard_task_done`,
/// `datg_close_reaches_the_dashboard_past_the_hook_bound`.
pub fn close_from_env(
    env: &dyn Fn(&str) -> Option<String>,
    clock: &dyn Clock,
    ledger: &Paths,
    evs: &[Ev],
    wait: Option<Duration>,
) -> Vec<String> {
    if !evs
        .iter()
        .any(|e| e.ev == "done" && e.id.starts_with("ar-T"))
    {
        return Vec::new();
    }
    // #12294: the dashboard-db command, as `il-dashboard-sync` resolves it.
    let cmd = match env("DASHBOARD_DB_CMD").filter(|v| !v.is_empty()) {
        Some(v) => crate::secondary::shell::split(&v).map_err(|e| format!("DASHBOARD_DB_CMD: {e}")),
        None => Ok(std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("trusty-architect-dashboard-db")))
            .map(|p| vec![p.to_string_lossy().into_owned()])
            .unwrap_or_default()),
    };
    let checkout = crate::writers::find_checkout(&ledger.dir);
    let db = match cmd {
        Ok(cmd) => SystemDashDb {
            cmd,
            root: env("DASHBOARD_ROOT").filter(|v| !v.is_empty()),
        },
        Err(why) => {
            let tids: Vec<&str> = evs
                .iter()
                .filter(|e| e.ev == "done" && e.id.starts_with("ar-T"))
                .map(|e| e.id.as_str())
                .collect();
            return vec![format!(
                "datg: warning: dashboard: {} not closed on the dashboard ({why}); il_dashboard_sync retries it",
                tids.join(", ")
            )];
        }
    };
    let d = Dash {
        db: &db,
        env,
        clock,
        checkout,
    };
    close_on_dashboard(&d, ledger, evs, wait)
}
