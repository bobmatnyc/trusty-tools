//! #12301 wire-3: the Rust [`FleetPoll`] behind [`super::ledger_run`].
//!
//! Why: Decision F2 kept the ledger step bodies in Python; the Architect
//! retired F2 on 2026-12-15 under owner decision Dt7 ("full removal in 2.0"),
//! so the steps move into the Rust cycle, one `fleet-poll.py` step at a time.
//! What: [`RustFleetPoll`] runs four steps in Rust, each as `fleet-poll.py`'s
//! wrapper calls its module: `il_cron_alerts` ([`crate::ilcron::step`]),
//! `share_request_alerts` ([`crate::share::requests::alert_rows`]),
//! `reminder_alerts` (`il_remind.step`: [`crate::il::remind::due`], then one
//! `remind_fire` commit through [`Ledger::write_ops`]) and `ctx_watch_alerts`
//! ([`crate::ctxwatch::cli::step`]). Each builds `fleet-poll.alert` dicts; a
//! failure is the wrapper's `<step> ERROR <Class>: <message>` log line and no
//! alerts, as the wrapper's `except` does.
//! #12301 wire-3b: `run_dashboard_updates` and `stale_task_alerts` run in
//! Rust too ([`super::ledger_dash`]), over the [`DashDeps`] that
//! [`RustFleetPoll::with_dashboard`] gives; without them each raises.
//! #12301 wire-3c: `morning_brief_alerts` and `dream_alerts`
//! ([`super::ledger_daily`]) read the same store seam; `list_panes` and
//! `exited_step` ([`super::ledger_exited`]) read tmux through
//! [`RustFleetPoll::with_tmux`] and the store seam; without a seam each
//! raises. `factory_overdue_alerts` is, dry, the compute-only shadow tap
//! ([`super::ledger_factory`]), whose cues are handed over in
//! [`FleetPoll::take_would_send`].
//! #12301 wire-3f: live, it is [`super::ledger_factory_live`] over the seam
//! [`RustFleetPoll::with_factory_live`] gives; without it the step raises.
//! A dry run (shadow) writes no file and starts no job.
//! Departures, each marked `// #12301: departure` at its site: the step log
//! lines join the cycle's log (`poll.log`, or the shadow inbox's), never a
//! separate `ledger-shim.log`; il-cron's dry-run "would run" lines are
//! dropped (the script prints them to the shim's stdout, which nobody
//! reads); a ctx-watch debounce state that exists but does not load is a
//! logged ERROR, so the step fails loud (the module already refuses to
//! write it, #12294).
//! Test: `ledger_steps_replay_the_frozen_wrappers`,
//! `rust_fleet_poll_raises_without_its_seams`,
//! `dashboard_steps_replay_the_frozen_wrappers`, `tests/ledger_wire3c.rs`.

use std::path::{Path, PathBuf};

use super::ledger_daily::{dream_alerts, morning_alerts};
use super::ledger_dash::{DashDeps, dashboard_updates, stale_alerts};
use super::ledger_exited::{exited, pane_rows};
use super::ledger_factory::factory_tap;
use super::ledger_factory_live::{FactoryLive, factory_live};
// #12301 wire-3c: the sibling step modules name the error through this file.
pub(super) use super::ledger_run::Raised;
use super::ledger_run::{Alerts, Factory, FleetPoll};
use crate::Clock;
use crate::classify::{Alert, alert};
use crate::ctxwatch::cli::{Deps as CtxDeps, Stepped, paths as ctx_paths, step as ctx_step};
use crate::ctxwatch::eval::Reads;
use crate::il::json::Json;
use crate::il::{Ctx, IlError, Ledger, Where, remind, resolve, store, time::fmt_min};
use crate::ilcron::cli::{Deps as CronDeps, paths as cron_paths};
use crate::ilcron::{Cx, step as cron_step};
use crate::share::ShareError;
use crate::share::requests::{alert_rows, inbox_dir};
use crate::tmux::Tmux;

/// What the Rust steps read besides the files.
pub struct LedgerDeps<'a> {
    /// The Architect checkout: `fleet-poll.py`'s `ROOT`.
    pub root: &'a Path,
    /// The environment, as the Python child would inherit it.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, passed to each il-cron job.
    pub environ: &'a [(String, String)],
    /// The wall clock a ledger commit stamps.
    pub clock: &'a dyn Clock,
    /// `os.kill(pid, 0)` liveness for ctx-watch.
    pub alive: &'a dyn Fn(i64) -> bool,
    /// The home directory; `None` fails ctx-watch when its paths need one.
    pub home: Option<&'a Path>,
    /// il-cron's datg command when `DATG_CMD` is unset.
    pub datg: Vec<String>,
    /// il-cron's il-archive command when `IL_ARCHIVE_CMD` is unset.
    pub archive: Vec<String>,
}

/// The Rust [`FleetPoll`]; see the module docs.
pub struct RustFleetPoll<'a> {
    deps: LedgerDeps<'a>,
    /// Lines the current step logged, handed over by `take_logged`.
    logged: Vec<String>,
    /// Lines written through `log`, in order: the cycle's log lines.
    written: Vec<String>,
    // #12301 wire-3b: the dashboard steps' store seam; `None` makes them raise.
    dash: Option<DashDeps<'a>>,
    // #12301 wire-3c: `list_panes`' tmux; `None` makes it raise.
    tmux: Option<&'a dyn Tmux>,
    // #12301 wire-3f: the live factory step's seam; `None` makes it raise.
    live: Option<FactoryLive<'a>>,
    // #12301 wire-3c: the factory tap's `(session, cue)` pairs, not yet taken.
    would_send: Vec<(String, String)>,
    // #12301 wire-3d: the factory tap's overdue sessions, not yet taken.
    overdue: Vec<String>,
}

impl<'a> RustFleetPoll<'a> {
    /// Steps over `deps`.
    pub fn new(deps: LedgerDeps<'a>) -> Self {
        Self {
            deps,
            logged: Vec::new(),
            written: Vec::new(),
            dash: None,
            tmux: None,
            live: None,
            would_send: Vec::new(),
            overdue: Vec::new(),
        }
    }

    /// These steps with the dashboard steps on, over `dash` (#12301 wire-3b).
    #[must_use]
    pub fn with_dashboard(mut self, dash: DashDeps<'a>) -> Self {
        self.dash = Some(dash);
        self
    }

    /// These steps with `list_panes` on, over `tmux` (#12301 wire-3c).
    #[must_use]
    pub fn with_tmux(mut self, tmux: &'a dyn Tmux) -> Self {
        self.tmux = Some(tmux);
        self
    }

    /// These steps with the live factory step on, over `live` (#12301 wire-3f).
    #[must_use]
    pub fn with_factory_live(mut self, live: FactoryLive<'a>) -> Self {
        self.live = Some(live);
        self
    }

    /// The lines written through `log` so far, emptied.
    pub fn take_written(&mut self) -> Vec<String> {
        std::mem::take(&mut self.written)
    }

    fn var(&self, name: &str) -> Option<String> {
        (self.deps.env)(name).filter(|v| !v.is_empty())
    }

    /// `il_cron_alerts(now, dry_run)`: il-cron never raises; an error is its own alert.
    fn il_cron(&mut self, now: f64, dry: bool) -> Alerts {
        let d = CronDeps {
            clock: self.deps.clock,
            env: self.deps.env,
            environ: self.deps.environ,
            checkout: Some(self.deps.root),
            datg: self.deps.datg.clone(),
            archive: self.deps.archive.clone(),
        };
        let paths = cron_paths(&d).map_err(|o| raised("RuntimeError", o.stderr.trim()))?;
        let datg = self.command("DATG_CMD", &d.datg)?;
        let archive = self.command("IL_ARCHIVE_CMD", &d.archive)?;
        let cx = Cx {
            paths: &paths,
            datg,
            archive,
            environ: self.deps.environ,
        };
        // #12301: departure: the dry run's "would run" lines are dropped.
        let mut out = String::new();
        let rows = cron_step(now, dry, false, &cx, &mut out);
        Ok(rows
            .iter()
            .map(|(fp, detail)| to_json(&alert("il_cron", fp, detail, "", "", now)))
            .collect())
    }

    /// A command variable `shlex`-split, else `default` (il-cron's `datg_cmd`).
    fn command(&self, name: &str, default: &[String]) -> Result<Vec<String>, Raised> {
        match self.var(name) {
            Some(v) => crate::secondary::shell::split(&v).map_err(|e| raised("ValueError", e)),
            None => Ok(default.to_vec()),
        }
    }

    /// `share_request_alerts(now, dry_run)`: one alert per queued share; reads only.
    fn share_request(&mut self, now: f64) -> Alerts {
        let inbox = inbox_dir(self.deps.root, self.deps.env);
        match alert_rows(&inbox) {
            Ok(rows) => Ok(rows
                .iter()
                .map(|(id, detail)| to_json(&alert("share_request", id, detail, "", "", now)))
                .collect()),
            Err(e) => {
                let line = format!("share requests ERROR {}: {e}", share_class(&e));
                self.logged.push(line);
                Ok(Vec::new())
            }
        }
    }

    /// `reminder_alerts(now, dry_run)` over `<root>/local/il`.
    fn reminder(&mut self, now: f64, dry: bool) -> Alerts {
        match self.fire_reminders(now, dry) {
            Ok(rows) => Ok(rows
                .iter()
                .map(|r| to_json(&reminder_alert(r, now)))
                .collect()),
            Err(e) => {
                let class = match &e {
                    IlError::Io { .. } => "OSError",
                    _ => "DatgError",
                };
                self.logged.push(format!("reminders ERROR {class}: {e}"));
                Ok(Vec::new())
            }
        }
    }

    /// `il_remind.step(project, now, dry_run)`: the rows of the reminders due, fired once live.
    fn fire_reminders(&self, now: f64, dry: bool) -> Result<Vec<Row>, IlError> {
        let w = Where {
            project: self.deps.root.join("local").join("il"),
            session: None,
            state_dir: self.var("DATG_STATE_DIR").map(PathBuf::from),
            env_session: self.var("DATG_SESSION"),
            tmux_pane: self.var("TMUX_PANE"),
        };
        let paths = resolve(&w)?;
        let st = store::load_state(&paths)?;
        // Whole seconds: a reminder's `at` is a whole minute, so `at <= now` is unchanged.
        let epoch = now.floor() as i64;
        let pairs = remind::due(&st, epoch);
        if dry || pairs.is_empty() {
            return Ok(pairs
                .iter()
                .map(|&(ti, ri)| {
                    let t = &st.arr("tasks")[ti];
                    let r = &t.arr("reminders")[ri];
                    // `task.get("title", "")`.
                    let title = t.get("title").map(Json::py_str).unwrap_or_default();
                    Row::of(t.s("id"), &title, r, r.get("at"))
                })
                .collect());
        }
        let keys: Vec<Json> = pairs
            .iter()
            .map(|&(ti, ri)| {
                let t = &st.arr("tasks")[ti];
                let r = &t.arr("reminders")[ri];
                Json::Arr(vec![
                    Json::Str(t.s("id").to_owned()),
                    r.get("n").cloned().unwrap_or(Json::Null),
                    r.get("at").cloned().unwrap_or(Json::Null),
                ])
            })
            .collect();
        let op = crate::il::json::obj([
            ("op", Json::Str("remind_fire".to_owned())),
            ("keys", Json::Arr(keys)),
            ("now", Json::Str(fmt_min(epoch))),
        ]);
        let mut ctx = Ctx {
            clock: self.deps.clock,
            env_session: self.var("DATG_SESSION").unwrap_or_default(),
            warnings: Vec::new(),
        };
        let (evs, _) = Ledger::new(paths).write_ops(&mut ctx, &[op])?;
        Ok(evs
            .iter()
            .filter_map(|e| {
                let r = e.reminder.as_ref()?;
                Some(Row::of(
                    &e.id,
                    e.task.as_deref().unwrap_or(""),
                    r,
                    r.get("fired_for"),
                ))
            })
            .collect())
    }

    /// `ctx_watch_alerts(now, dry_run)`: `ctxwatch` alerts; writes only live.
    fn ctx_watch(&mut self, now: f64, dry: bool) -> Alerts {
        let Some(home) = self.deps.home else {
            self.logged
                .push("ctx-watch ERROR RuntimeError: no home directory".to_owned());
            return Ok(Vec::new());
        };
        let d = CtxDeps {
            clock: self.deps.clock,
            env: self.deps.env,
            checkout: Some(self.deps.root),
            home,
            alive: self.deps.alive,
        };
        let paths = match ctx_paths(&d) {
            Ok(p) => p,
            Err(o) => {
                let line = format!("ctx-watch ERROR RuntimeError: {}", o.stderr.trim());
                self.logged.push(line);
                return Ok(Vec::new());
            }
        };
        let warn = |_: &str| {};
        let reads = Reads {
            paths: &paths,
            alive: self.deps.alive,
            warn: &warn,
        };
        match ctx_step(now, None, !dry, &reads) {
            Ok(Stepped {
                candidates,
                state_error,
            }) => {
                if let Some(e) = state_error {
                    // #12301: departure: an unreadable debounce state fails the step loud.
                    let line =
                        format!("ctx-watch ERROR debounce state {e}: not written, S2/S4 withheld");
                    self.logged.push(line);
                }
                Ok(candidates
                    .iter()
                    .map(|c| {
                        let detail = format!("{} {}: {}", c.signal, c.action, c.detail);
                        to_json(&alert(
                            "ctxwatch",
                            &c.fingerprint,
                            &detail,
                            &c.session,
                            "",
                            now,
                        ))
                    })
                    .collect())
            }
            Err(e) => {
                self.logged.push(format!("ctx-watch ERROR {e}"));
                Ok(Vec::new())
            }
        }
    }
}

/// One `il_remind` row: the fields the alert reads.
struct Row {
    task: String,
    title: String,
    n: String,
    at: String,
    note: String,
}

impl Row {
    /// `_row(task, r)` with `at` taken from `at`.
    fn of(task: &str, title: &str, r: &Json, at: Option<&Json>) -> Self {
        let text = |v: Option<&Json>| v.map(Json::py_str).unwrap_or_else(|| "None".to_owned());
        Self {
            task: task.to_owned(),
            title: title.to_owned(),
            n: text(r.get("n")),
            at: text(at),
            note: text(r.get("note")),
        }
    }
}

/// `reminder_alerts`' alert for one row.
fn reminder_alert(r: &Row, now: f64) -> Alert {
    let key = format!("{}#{}@{}", r.task, r.n, r.at);
    let fp: String = crate::sha1::sha1_hex(key.as_bytes())
        .chars()
        .take(12)
        .collect();
    let title: String = r.title.chars().take(60).collect();
    let detail = format!(
        "{} #{}: {} (due {}; task: {title})",
        r.task, r.n, r.note, r.at
    );
    alert("reminder", &fp, &detail, "", "", now)
}

/// `type(e).__name__` of a share-queue error.
fn share_class(e: &ShareError) -> &'static str {
    match e {
        ShareError::Link(_) => "LinkError",
        ShareError::Key(_) => "KeyError",
        ShareError::Value(_) => "ValueError",
        ShareError::Type(_) => "TypeError",
        ShareError::Os(_) => "OSError",
    }
}

/// A [`Raised`] from its class and message.
pub(super) fn raised(class: &str, message: &str) -> Raised {
    Raised {
        class: class.to_owned(),
        message: message.to_owned(),
    }
}

/// One `fleet-poll.alert` dict, keys in its order.
pub fn to_json(a: &Alert) -> Json {
    let s = |v: &str| Json::Str(v.to_owned());
    Json::Obj(vec![
        ("ts".to_owned(), s(&a.ts)),
        ("session".to_owned(), s(&a.session)),
        ("pane".to_owned(), s(&a.pane)),
        ("kind".to_owned(), s(&a.kind)),
        ("fingerprint".to_owned(), s(&a.fingerprint)),
        ("detail".to_owned(), s(&a.detail)),
        ("display".to_owned(), s(&a.display)),
    ])
}

/// The error a dashboard step raises when no store seam was given (#12301 wire-3b).
fn no_dashboard() -> Raised {
    raised("RuntimeError", "no dashboard store seam (#12301 wire-3b)")
}

/// The error a `list_panes` without a tmux seam raises (#12301 wire-3c).
fn no_tmux() -> Raised {
    raised("RuntimeError", "no tmux seam (#12301 wire-3c)")
}

/// The error a live factory step without its seam raises (#12301 wire-3f).
fn no_live() -> Raised {
    raised("RuntimeError", "no live factory seam (#12301 wire-3f)")
}

impl FleetPoll for RustFleetPoll<'_> {
    fn il_cron_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.il_cron(now, dry_run)
    }
    fn share_request_alerts(&mut self, now: f64, _dry_run: bool) -> Alerts {
        self.share_request(now)
    }
    fn reminder_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.reminder(now, dry_run)
    }
    fn ctx_watch_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.ctx_watch(now, dry_run)
    }
    // #12301 wire-3b: the ingest at the wall clock (the script's `datetime.now`).
    fn run_dashboard_updates(&mut self) -> Result<(), Raised> {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        let wall = self.deps.clock.now_unix();
        dashboard_updates(d, self.deps.root, wall, &mut self.logged);
        Ok(())
    }
    // #12301 wire-3b: reads only, so a shadow run calls it too.
    fn stale_task_alerts(&mut self, now: f64) -> Alerts {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        let found = stale_alerts(d, self.deps.root, now, &mut self.logged);
        Ok(found.iter().map(to_json).collect())
    }
    // #12301: dry, the compute-only tap (no stamp: `checked` stays `None`);
    // live, the step that updates the store and types the due cues.
    fn factory_overdue_alerts(&mut self, now: f64, dry_run: bool) -> Result<Factory, Raised> {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        if !dry_run {
            let live = self.live.as_ref().ok_or_else(no_live)?;
            let tmux = self.tmux.ok_or_else(no_tmux)?;
            let (root, env) = (self.deps.root, self.deps.env);
            return Ok(Factory {
                alerts: factory_live(live, tmux, d, root, env, now, &mut self.logged),
                checked: None,
            });
        }
        let (alerts, cues, overdue) =
            factory_tap(d, self.deps.root, self.deps.env, now, &mut self.logged);
        self.would_send = cues;
        self.overdue = overdue;
        Ok(Factory {
            alerts,
            checked: None,
        })
    }
    fn take_would_send(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.would_send)
    }
    // #12301 wire-3d: the tap trace's overdue sessions.
    fn take_overdue(&mut self) -> Vec<String> {
        std::mem::take(&mut self.overdue)
    }
    // #12301 wire-3c: the store's `meta/settings`, `TZ` from the environment seam.
    fn morning_brief_alerts(&mut self, state: &mut Json, now: f64) -> Alerts {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        let tz = (self.deps.env)("TZ");
        let root = self.deps.root;
        Ok(morning_alerts(
            d,
            root,
            tz.as_deref(),
            state,
            now,
            &mut self.logged,
        ))
    }
    // #12301 wire-3c: as `morning_brief_alerts`; the zone alone is read.
    fn dream_alerts(&mut self, state: &mut Json, now: f64) -> Alerts {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        let tz = (self.deps.env)("TZ");
        let root = self.deps.root;
        Ok(dream_alerts(
            d,
            root,
            tz.as_deref(),
            state,
            now,
            &mut self.logged,
        ))
    }
    // #12301 wire-3c: reads only, so a shadow run calls it too.
    fn list_panes(&mut self) -> Result<Json, Raised> {
        pane_rows(self.tmux.ok_or_else(no_tmux)?)
    }
    // #12301 wire-3c: the store seam's `sessions`; `dry_run` writes no record.
    fn exited_step(&mut self, state: &mut Json, panes: &Json, now: f64, dry_run: bool) -> Alerts {
        let d = self.dash.as_ref().ok_or_else(no_dashboard)?;
        let skip = crate::poller::skip::skip_sessions(self.deps.env);
        let root = self.deps.root;
        exited(d, root, &skip, state, panes, now, dry_run, &mut self.logged)
    }
    fn take_logged(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logged)
    }
    fn log(&mut self, msg: &str) -> Result<(), Raised> {
        // #12301: departure: the line joins the cycle's log, not `ledger-shim.log`.
        self.written.push(msg.to_owned());
        Ok(())
    }
    fn set_log_path(&mut self, _path: &str) {
        // #12301: departure: no separate shim log; see `log`.
    }
    fn state_path(&self) -> String {
        self.deps
            .root
            .join("inbox")
            .join("poll-state.json")
            .to_string_lossy()
            .into_owned()
    }
}
