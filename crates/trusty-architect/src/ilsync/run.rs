//! The child commands and the guarded writes of `il_dashboard_sync.py` (#12294 W3e-3).
//!
//! Why: every write goes through the ledger's and the dashboard's own
//! command line, as the script's do, so their validation and locking apply.
//! What: [`Cx`] holds the commands, the environment and the run's settings;
//! [`Cx::datg`] / [`Cx::db`] run one child (bounded; #12294: the script
//! waits without a bound), [`Cx::load_il`], [`Cx::dash_items`] and
//! [`Cx::archived`] read, [`Cx::upd`] writes one item pinned to its version,
//! [`Cx::mirror_write`] retries a version conflict, [`log_overwrites`]
//! records an overwritten hand edit.
//! Test: `test_conflict_is_retried_with_fresh_version_never_dropped`,
//! `test_conflict_when_the_item_vanished_returns_the_error`,
//! `test_hand_edit_is_overwritten_even_when_newer`.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::plan::{Over, plan_mirror_with_pm};
use super::{CONFLICT, Crash, cut, docs::dumps, id_of};
use crate::Clock;
use crate::il::Json;
use crate::il::json::obj;
use crate::process::{RunFailure, run_bounded, run_bounded_input};
use crate::pystr::strip;

/// The bound on one child (#12294: the script has none).
pub const CHILD_TIMEOUT: Duration = Duration::from_secs(300);
/// The bound on one steering call (`task_steer._db`'s `timeout=60`).
pub const STEER_TIMEOUT: Duration = Duration::from_secs(60);

/// One finished child.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proc {
    /// The exit code (`-N` for a signal).
    pub code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// What one run reads and runs.
pub struct Cx<'a> {
    /// The datg command (`DATG_CMD`, else the il port).
    pub datg: Vec<String>,
    /// The dashboard-db command (`DASHBOARD_DB_CMD`, else the dashboard-db port).
    pub db: Vec<String>,
    /// The process environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// `--root`: the dashboard children's `DASHBOARD_ROOT`.
    pub db_root: Option<String>,
    /// The clock (`now_utc`, the PM ages).
    pub clock: &'a dyn Clock,
    /// The owner's name in steering entries (config `owner_name`).
    pub owner: String,
    /// PM repos the sweep skips (rig `parked_projects`).
    pub parked: Vec<String>,
    /// The hand-edit log (`IL_SYNC_LOG`, else `<checkout>/local/cache/il-sync-overwrites.jsonl`).
    pub mirror_log: PathBuf,
    /// `<checkout>/inbox/sweep-needs-proposal.json`.
    pub needs_path: PathBuf,
    /// `<checkout>/local/il-schedule.json`, the PM sweep's session names (#12294).
    pub il_schedule: PathBuf,
    /// The environment lookup (temp dir, tm sessions, ledger resolution).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// How long a real run waits for the lock.
    pub lock_wait: Duration,
    /// The IL id prefix every plan reads (the script's `prefix`; [`super::PREFIX`] in the binary).
    pub prefix: &'a str,
}

/// `datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")`.
pub fn now_utc(clock: &dyn Clock) -> String {
    crate::ctxwatch::iso(clock.now_unix()).unwrap_or_default()
}

fn spawn_error(cmd: &str, e: &std::io::Error) -> Crash {
    let class = if e.kind() == std::io::ErrorKind::NotFound {
        "FileNotFoundError"
    } else {
        "OSError"
    };
    Crash::new(class, crate::writers::errno_text(e, cmd))
}

impl Cx<'_> {
    /// `now_utc()`.
    pub fn now(&self) -> String {
        now_utc(self.clock)
    }

    fn call(
        &self,
        head: &[String],
        args: &[String],
        dash_env: bool,
        bound: Duration,
        input: Option<&str>,
    ) -> Result<Proc, Crash> {
        let Some((prog, pre)) = head.split_first() else {
            return Err(Crash::new("FileNotFoundError", "no command configured"));
        };
        let mut cmd = Command::new(prog);
        cmd.args(pre).args(args).env_clear();
        cmd.envs(self.environ.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        if dash_env && let Some(root) = &self.db_root {
            cmd.env("DASHBOARD_ROOT", root);
        }
        // #12294: task_steer at 2b2096bf06 sends its patch on stdin (`input=`).
        let ran = match input {
            None => run_bounded(cmd, bound),
            Some(text) => run_bounded_input(cmd, Some(text.as_bytes().to_vec()), bound),
        };
        match ran {
            Ok(f) => Ok(Proc {
                code: f
                    .status
                    .code()
                    .unwrap_or_else(|| -f.status.signal().unwrap_or(1)),
                stdout: String::from_utf8_lossy(&f.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&f.stderr).into_owned(),
            }),
            Err(RunFailure::Spawn(e)) => Err(spawn_error(prog, &e)),
            // #12294: departure: a child past its bound is a failed call, counted as an error.
            Err(RunFailure::Timeout) => Ok(Proc {
                code: -9,
                stdout: String::new(),
                stderr: format!("{prog}: timed out after {} s\n", bound.as_secs()),
            }),
            Err(RunFailure::Wait(e)) => Err(Crash::new("OSError", e.to_string())),
        }
    }

    /// `run([DATG] + args)`: the process environment.
    ///
    /// # Errors
    /// The command cannot be started.
    pub fn datg(&self, args: &[&str]) -> Result<Proc, Crash> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.call(&self.datg, &args, false, CHILD_TIMEOUT, None)
    }

    /// `db(args, env)`: the environment with `--root` as `DASHBOARD_ROOT`.
    ///
    /// # Errors
    /// The command cannot be started.
    pub fn db(&self, args: &[&str]) -> Result<Proc, Crash> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.call(&self.db, &args, true, CHILD_TIMEOUT, None)
    }

    /// Why: task_steer's dashboard calls, as `_db(args, env, stdin)` runs them.
    /// What: actor `task-steer`, 60 s; `stdin` is written to the child's
    /// standard input (#12294: the steering patch, sent as `--json -`).
    /// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `write-failures`).
    ///
    /// # Errors
    /// The command cannot be started.
    pub fn steer_db(&self, args: &[&str], stdin: Option<&str>) -> Result<Proc, Crash> {
        let mut all = vec!["--actor".to_owned(), "task-steer".to_owned()];
        all.extend(args.iter().map(|s| (*s).to_owned()));
        self.call(&self.db, &all, true, STEER_TIMEOUT, stdin)
    }

    /// `load_il(il_project)`: the IL as `datg show` prints it.
    ///
    /// # Errors
    /// `RuntimeError` when `show` fails; a decode error for text that is not JSON.
    pub fn load_il(&self, il_project: &str) -> Result<Json, Crash> {
        let p = self.datg(&["--project", il_project, "show"])?;
        if p.code != 0 {
            let why = cut(strip(&p.stderr), 200);
            return Err(Crash::new(
                "RuntimeError",
                format!("datg show failed: {why}"),
            ));
        }
        Json::parse(&p.stdout).map_err(|e| Crash::new("json.decoder.JSONDecodeError", e))
    }

    /// `dash_items(env)`: the dashboard items.
    ///
    /// # Errors
    /// `RuntimeError` when the list fails; a decode error otherwise.
    pub fn dash_items(&self) -> Result<Vec<Json>, Crash> {
        let p = self.db(&["list", "items"])?;
        if p.code != 0 {
            let why = cut(strip(&p.stderr), 200);
            return Err(Crash::new(
                "RuntimeError",
                format!("dashboard-db list failed: {why}"),
            ));
        }
        match Json::parse(&p.stdout).map_err(|e| Crash::new("json.decoder.JSONDecodeError", e))? {
            Json::Arr(a) => Ok(a),
            other => Err(Crash::new(
                "TypeError",
                format!(
                    "'{}' object is not a list of items",
                    crate::ilcron::type_name(&other)
                ),
            )),
        }
    }

    /// Why: the plan's item snapshot is stale by the time a D/A is created; ilio
    /// may have made and linked that item since (#12294, Architect `05bfbca1fc`).
    /// What: `open_item_for(ilid, env)`: a fresh [`Cx::dash_items`]; the id of the
    /// first non-task item whose `il` is `ilid` and whose status is open, else
    /// `None`. A failed list or undecodable text is `None`, as the script catches
    /// `RuntimeError` and `ValueError`.
    /// Test: `ilsync_goldens_replay_against_the_port` (`create-skips-open-twin`).
    ///
    /// # Errors
    /// What the script does not catch: a list that is not a list, an item with no `id`.
    pub fn open_item_for(&self, ilid: &str) -> Result<Option<Json>, Crash> {
        let items = match self.dash_items() {
            Ok(v) => v,
            // #12294: `except (RuntimeError, ValueError)`; a JSONDecodeError is a ValueError.
            Err(e)
                if matches!(
                    e.class.as_str(),
                    "RuntimeError" | "json.decoder.JSONDecodeError"
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        for it in &items {
            let d = super::data(it);
            if super::sv(d, "il") == Some(ilid)
                && super::sv(d, "kind") != Some("task")
                && super::is_in(d, "status", &super::OPEN)
            {
                return it
                    .get("id")
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| Crash::new("KeyError", "'id'"));
            }
        }
        Ok(None)
    }

    /// `archived_task` (`task_kind`) / `archived_item`: the archived entry for `id`, or `None`.
    ///
    /// # Errors
    /// The command cannot be started.
    pub fn archived(
        &self,
        il_project: &str,
        id: &str,
        task_kind: bool,
    ) -> Result<Option<Json>, Crash> {
        let p = self.datg(&["--project", il_project, "archive-show", id])?;
        let text = strip(&p.stdout);
        if p.code != 0 || text.is_empty() {
            return Ok(None);
        }
        let last = crate::pystr::splitlines(text).last().copied().unwrap_or("");
        let Ok(rec) = Json::parse(last) else {
            return Ok(None);
        };
        let item = rec
            .get("item")
            .filter(|v| v.truthy())
            .cloned()
            .unwrap_or(Json::Obj(Vec::new()));
        let kind_ok = !task_kind || super::sv(&rec, "kind") == Some("task");
        Ok((kind_ok && super::sv(&item, "id") == Some(id)).then_some(item))
    }

    /// Why: a run may write one item several times; each write raises its stored version by one.
    /// What: `upd(iid, ver, body, bumped)`: `update items <iid> --if-version
    /// <ver + bumped[iid]> --json <body>`; a success bumps the count.
    /// Test: `ilsync_goldens_replay_against_the_port`.
    ///
    /// # Errors
    /// The command cannot be started.
    pub fn upd(
        &self,
        iid: &str,
        ver: i64,
        body: &Json,
        bumped: &mut HashMap<String, i64>,
    ) -> Result<Proc, Crash> {
        let v = (ver + bumped.get(iid).copied().unwrap_or(0)).to_string();
        let b = dumps(body);
        let p = self.db(&[
            "--actor",
            "il-sync",
            "update",
            "items",
            iid,
            "--if-version",
            &v,
            "--json",
            &b,
        ])?;
        if p.code == 0 {
            *bumped.entry(iid.to_owned()).or_insert(0) += 1;
        }
        Ok(p)
    }

    /// Why: a version conflict on a mirror write is retried, never dropped silently.
    /// What: `mirror_write(iid, ver, body, bumped, env, il)`: on exit 3 the
    /// item is re-read and re-planned, up to `tries` writes; an item that now
    /// matches is a success, a vanished one returns the conflict.
    /// Test: `test_conflict_is_retried_with_fresh_version_never_dropped`,
    /// `test_conflict_when_the_item_vanished_returns_the_error`.
    ///
    /// # Errors
    /// A child that cannot be started, or a list that fails.
    pub fn mirror_write(
        &self,
        iid: &str,
        ver: i64,
        body: &Json,
        bumped: &mut HashMap<String, i64>,
        il: &Json,
        tries: usize,
    ) -> Result<Proc, Crash> {
        self.mirror_write_with_pm(iid, ver, body, bumped, il, tries, false)
    }

    /// [`Self::mirror_write`] whose re-plan honours `--override-pm` as the
    /// script's global `OVERRIDE_PM` does (#12294).
    ///
    /// # Errors
    /// As [`Self::mirror_write`].
    #[allow(clippy::too_many_arguments)] // #12294: the script's arguments plus its global flag.
    pub fn mirror_write_with_pm(
        &self,
        iid: &str,
        ver: i64,
        body: &Json,
        bumped: &mut HashMap<String, i64>,
        il: &Json,
        tries: usize,
        override_pm: bool,
    ) -> Result<Proc, Crash> {
        let mut p = self.upd(iid, ver, body, bumped)?;
        for _ in 1..tries {
            if p.code != CONFLICT {
                break;
            }
            let fresh = self.dash_items()?.into_iter().find(|x| id_of(x) == iid);
            let plan = match &fresh {
                // #12294: the retry re-plans with the run's --override-pm.
                Some(f) => {
                    plan_mirror_with_pm(il, std::slice::from_ref(f), self.prefix, override_pm)?
                }
                None => Vec::new(),
            };
            let Some((_, v, b, _)) = plan.first() else {
                return Ok(if fresh.is_none() { p } else { Proc::default() });
            };
            bumped.remove(iid);
            p = self.upd(iid, *v, b, bumped)?;
        }
        Ok(p)
    }
}

/// Why: an overwritten hand edit leaves a trace the owner can read.
/// What: `log_overwrites(iid, ilid, over, path, now)`: one JSON line per
/// field (`at, item, il, field, item_value, il_value`), appended.
/// Test: `test_hand_edit_is_overwritten_even_when_newer`.
///
/// # Errors
/// The directory or the file cannot be written (the script raises).
pub fn log_overwrites(
    iid: &str,
    ilid: &Json,
    over: &[Over],
    path: &Path,
    now: &str,
) -> Result<(), Crash> {
    if over.is_empty() {
        return Ok(());
    }
    let io = |e: std::io::Error| {
        Crash::new(
            "OSError",
            crate::writers::errno_text(&e, &path.to_string_lossy()),
        )
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let mut text = String::new();
    for (field, have, val) in over {
        let line = obj([
            ("at", now.into()),
            ("item", iid.into()),
            ("il", ilid.clone()),
            ("field", field.as_str().into()),
            ("item_value", have.clone()),
            ("il_value", val.clone()),
        ]);
        text.push_str(&dumps(&line));
        text.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(io)
}
