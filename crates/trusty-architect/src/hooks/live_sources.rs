//! The live [`Sources`] of `pending-hook-dedupe` (#12291 W3c-5): the sibling
//! modules of `pending_hook_dedupe.py`, read from the Architect checkout
//! through the crate's ports.
//!
//! Why: until now the hook ran on [`super::cli::NoSources`], so it said
//! nothing about pending owner answers, the user state, PM messages, names,
//! unfiled instructions, reminders or stalled tasks. The switch needs the
//! real reads first, selectable, and (#12599 PR 5) the script's writes.
//! What: [`LiveSources`] answers each [`Sources`] call as the script's
//! module does, reading the checkout (store `local/owner-queue`, `inbox/`,
//! `local/aliases.json`, the Intent Ledger, the transcripts). Its writes go
//! where [`Target`] says: the shadow, or (the router's default) the
//! script's own paths:
//!
//! | call | port | [`Target::Shadow`] | [`Target::Live`] |
//! |---|---|---|---|
//! | `pending` | `dashboard::pyanswers` | none | none |
//! | `effective`, `record_signal`, `sync_signal` | [`super::live_signal`] | overlay in the shadow | `meta/settings` in the store |
//! | `level` | `technical_level::normalize` over the store | none | none |
//! | `user_level` (#13855) | `technical_level::read_user` over `local/users` | none | none |
//! | `inject_block` | `inbox::escalate` | escalation state in the shadow; no sync | `inbox/pm-escalation.json`; `dashboard-db.py` sync |
//! | `resolve_names` | `writers::aliases` | none | none |
//! | `intake` | `instructions::intake_line` | none | none |
//! | `remind_*` | [`super::live_remind`], `il::remind` | none | `remind_done` in the ledger |
//! | `stalled_line`, `unasked_line` | `tasks::stalled` | none | none |
//! | `tick` | [`super::live_tick`] | none | `local/model-compare/tick.*`, detached `run-tick` |
//! | `queued_in_questions` (#12294) | `questions::rc::read_queue`, `tmux has-session` | none | none |
//!
//! A read the script swallows silently (a pending `OSError`, the alias
//! table, an unreadable inbox) or turns into a context line (unread,
//! intake, reminders) also leaves one `hooks: live: <source>: <error>`
//! line in [`LiveSources::take_warnings`], for the binary's stderr; the
//! script's own stderr lines (the tick, the sync refusal) are kept as they are.
//! #12291: no intake failure adds a context line or a dedupe state change, as
//! the bundled script (no intake step) prints none; the warning stays.
//! Test: `live_sources_match_python_goldens`,
//! `every_live_source_failure_fails_open_with_one_stderr_line`,
//! `every_intake_failure_goes_to_stderr_only` (tests/hooks_live_sources.rs),
//! `tests/hooks_live_writes.rs`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Clock;
use crate::dashboard::ids::{ID_COLLECTIONS, free_count};
use crate::dashboard::pyanswers::{ILIO_ACTOR, pending, qualified};
use crate::dashboard::store::Format;
use crate::dashboard::store::py::{Options as StoreOptions, PyStore};
use crate::hooks::live_remind::{self, footer_line, unacked};
use crate::hooks::live_signal::{Signals, store_err};
use crate::hooks::live_writes::{Effects, PYTHON};
use crate::hooks::pending_output::Sources;
use crate::hooks::py::PyErr;
use crate::il::json::Json;
use crate::il::store::{Where, resolve_with};
use crate::inbox::cursor::{Inbox, Message};
use crate::inbox::escalate::{DbCommandSync, EscalationState, SummarySync, inject_block_at};
use crate::instructions::{InstructionsError, Options as IntakeOptions, intake_line};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, get};
use crate::tasks::Ledger;
use crate::tasks::stalled::{line, load_open_asks, unasked_line};

/// The value of `ARCHITECT_HOOKS_SOURCES` that selects these sources.
pub const KNOB: &str = "ARCHITECT_HOOKS_SOURCES";

/// `_dashboard_sync` in the shadow: every sync fails, so nothing is filed
/// on the live dashboard (#12291 W3c-5).
struct NoSync;

impl SummarySync for NoSync {
    fn sync(&self, _: Option<&str>, _: usize, _: Option<&Message>, _: f64) -> Option<String> {
        None
    }
}

/// What [`LiveSources`] reads besides the checkout.
pub struct LiveDeps<'a> {
    /// The Architect checkout (the script's `ROOT`).
    pub checkout: &'a Path,
    /// The working directory relative paths are read against.
    pub cwd: &'a Path,
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The clock.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The tmux session of a pane (`datg._tmux_session`).
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
    /// Where the writes go (#12599 PR 5).
    pub target: Target<'a>,
    /// The owner's name (`owner_name`).
    pub owner: String,
}

/// Where [`LiveSources`] writes (#12599 PR 5; module doc table).
pub enum Target<'a> {
    /// Every write under this directory (`<checkout>/local/shadow/hooks`);
    /// the ack, the tick and the dashboard sync do nothing.
    Shadow(PathBuf),
    /// The script's own paths; the children are started through `Effects`.
    Live(&'a dyn Effects),
}

/// The live sources; see the module doc.
pub struct LiveSources<'a> {
    d: LiveDeps<'a>,
    /// Reminder keys the owner acked this call (the script's write removed them).
    acked: RefCell<Vec<String>>,
    warnings: RefCell<Vec<String>>,
}

impl<'a> LiveSources<'a> {
    /// The sources over `d`.
    pub fn new(d: LiveDeps<'a>) -> Self {
        Self {
            d,
            acked: RefCell::new(Vec::new()),
            warnings: RefCell::new(Vec::new()),
        }
    }

    /// The `hooks: live:` lines this call left, oldest first.
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.warnings.borrow_mut())
    }

    fn warn(&self, source: &str, e: &PyErr) {
        self.warnings
            .borrow_mut()
            .push(format!("hooks: live: {source}: {}", e.line()));
    }

    /// Records `r`'s error as a warning and hands `r` back unchanged.
    fn noted<T>(&self, source: &str, r: Result<T, PyErr>) -> Result<T, PyErr> {
        if let Err(e) = &r {
            self.warn(source, e);
        }
        r
    }

    fn var(&self, k: &str) -> Option<String> {
        (self.d.env)(k).filter(|v| !v.is_empty())
    }

    fn qroot(&self) -> PathBuf {
        self.d.checkout.join("local").join("owner-queue")
    }

    /// `ds.Store(<checkout>/local/owner-queue)`: the hook ignores `DASHBOARD_ROOT`.
    fn store(&self) -> Result<PyStore, PyErr> {
        PyStore::new(
            &self.qroot().to_string_lossy(),
            StoreOptions::default(),
            self.d.env,
            self.d.cwd,
            self.d.checkout.join("schemas").join("dashboard"),
            self.d.clock.clone(),
        )
        .map_err(|e| store_err(&e))
    }

    fn signals<T>(&self, f: impl FnOnce(&Signals) -> Result<T, PyErr>) -> Result<T, PyErr> {
        let store = self.store()?;
        let overlay = match &self.d.target {
            Target::Shadow(dir) => Some(dir.join("owner-signal.json")),
            Target::Live(_) => None,
        };
        f(&Signals {
            store: &store,
            overlay,
        })
    }

    /// `datg.load_state(project)` with the script's `DatgError` text.
    fn ledger(&self, project: &Path) -> Result<Ledger, PyErr> {
        Ledger::load_with(project, self.d.env, self.d.pane_session)
            .map_err(|e| PyErr::new("DatgError", e.to_string()))
    }

    /// `il_remind.il_dir()`: `$ARCHITECT_IL_DIR`, else `<checkout>/local/il`.
    fn il_dir(&self) -> PathBuf {
        self.var("ARCHITECT_IL_DIR").map_or_else(
            || self.d.checkout.join("local").join("il"),
            |d| self.d.cwd.join(d),
        )
    }

    /// The reminder ledger as the `il` port's JSON.
    fn remind_state(&self) -> Result<Json, PyErr> {
        let l = self.ledger(&self.il_dir())?;
        Json::parse(&dumps(&l.0, None, false)).map_err(|e| PyErr::new("ValueError", e))
    }

    /// The ledger at `il_remind.il_dir()`, resolved as `datg.paths` resolves it.
    fn remind_paths(&self) -> Result<crate::il::store::Paths, PyErr> {
        let w = Where {
            project: self.il_dir(),
            session: None,
            state_dir: self.var("DATG_STATE_DIR").map(|d| self.d.cwd.join(d)),
            env_session: (self.d.env)("DATG_SESSION"),
            tmux_pane: (self.d.env)("TMUX_PANE"),
        };
        resolve_with(&w, self.d.pane_session).map_err(|e| PyErr::new("DatgError", e.to_string()))
    }

    /// `datg.write_ops_ev(project, [remind_done ...])` for the acked rows.
    // #12599 PR 5: the ack's ledger write, live only.
    fn remind_write(&self, rows: &[Json], now: f64) -> Result<(), PyErr> {
        let ledger = crate::il::Ledger::new(self.remind_paths()?);
        let mut ctx = crate::il::ops::Ctx {
            clock: self.d.clock.as_ref(),
            env_session: (self.d.env)("DATG_SESSION").unwrap_or_default(),
            warnings: Vec::new(),
        };
        ledger
            .write_ops(&mut ctx, &live_remind::done_ops(rows, now))
            .map(drop)
            .map_err(il_err)
    }

    /// `pm_cursor._dashboard_sync`: `python3 <checkout>/scripts/dashboard-db.py`.
    fn sync<'s>(&'s self, fx: &'s dyn Effects) -> LiveSync<'s> {
        LiveSync { src: self, fx }
    }

    fn stalled_ledger(&self) -> Result<Ledger, PyErr> {
        self.ledger(&self.d.checkout.join("local").join("il"))
    }
}

/// An `instructions` failure as the exception `instructions_intake.line` raises.
fn intake_err(e: InstructionsError) -> PyErr {
    match e {
        InstructionsError::Refused(m) => PyErr::new("IntakeError", m),
        InstructionsError::IntakeRefused(m) => PyErr::new("Refused", m),
        InstructionsError::Store(e) => store_err(&e),
        InstructionsError::Uncaught(m) => match m.split_once(": ") {
            Some((k, rest)) if !k.contains(' ') => PyErr::new(k, rest),
            _ => PyErr::new("Exception", m),
        },
    }
}

impl Sources for LiveSources<'_> {
    fn record_signal(&self, now: f64) -> Result<(), PyErr> {
        self.signals(|s| s.record_signal(now))
    }

    fn sync_signal(&self, now: f64) -> Result<(), PyErr> {
        self.signals(|s| s.sync_signal(now))
    }

    fn pending(&self) -> Result<String, PyErr> {
        let trial = self.var("DASHBOARD_ACTOR").as_deref() == Some(ILIO_ACTOR);
        let r = self.store().and_then(|store| {
            let events =
                pending(&store, self.d.clock.now_unix(), trial).map_err(|e| store_err(&e))?;
            qualified(&store, events, &self.qroot()).map_err(|e| store_err(&e))
        });
        // The script's `except OSError: pass` hides this one; say it here.
        if let Err(e) = &r
            && e.is_os_error()
        {
            self.warn("owner answers", e);
        }
        Ok(dumps(&PyValue::List(r?), None, true))
    }

    fn effective(&self, now: f64) -> Result<(String, String), PyErr> {
        self.signals(|s| s.effective(now))
    }

    fn level(&self) -> Result<String, PyErr> {
        let store = self.store()?;
        let doc = store.get(
            &PyValue::Str("meta".into()),
            &PyValue::Str("settings".into()),
        );
        Ok(match doc {
            Ok(d) => match get(&d.data, "technical_level") {
                Some(PyValue::Str(s)) => crate::technical_level::normalize(s),
                _ => crate::technical_level::DEFAULT,
            },
            Err(crate::dashboard::store::py::PyStoreError::NotFound(_)) => {
                crate::technical_level::DEFAULT
            }
            Err(e) => return Err(store_err(&e)),
        }
        .to_owned())
    }

    fn user_level(&self, name: &str) -> Result<String, PyErr> {
        // #13855: the bundled USERS_DIR, `<checkout>/local/users`.
        let users = self.d.checkout.join("local").join("users");
        Ok(crate::technical_level::read_user(name, &users).to_owned())
    }

    fn inject_block(&self, now: f64) -> Result<String, PyErr> {
        let inbox = Inbox::locate(self.d.env, Some(self.d.checkout)).unwrap_or_else(|| Inbox {
            dir: self.d.checkout.join("inbox"),
        });
        let msgs = inbox.path("pm-messages.jsonl");
        // `JsonlSource` reads an unreadable file as no messages; say so here.
        if let Err(e) = std::fs::read(&msgs)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            self.warn("pm messages", &io_err(&msgs, &e));
        }
        let r = match &self.d.target {
            // #12291 W3c-5: read the live escalation state, save it in the shadow.
            Target::Shadow(dir) => {
                let state = EscalationState {
                    read: inbox.path("pm-escalation.json"),
                    write: dir.join("pm-escalation.json"),
                };
                inject_block_at(&inbox, now, &NoSync, &state).map_err(|e| io_err(&state.write, &e))
            }
            // #12599 PR 5: the script's own file and its dashboard-db.py sync.
            Target::Live(fx) => {
                let state = EscalationState::live(&inbox);
                let tmp = PathBuf::from(format!("{}.tmp", state.write.display()));
                inject_block_at(&inbox, now, &self.sync(*fx), &state).map_err(|e| io_err(&tmp, &e))
            }
        };
        let r = r.map(Option::unwrap_or_default);
        self.noted("pm messages", r)
    }

    fn resolve_names(&self, prompt: &str) -> Result<String, PyErr> {
        if crate::pystr::strip(prompt).is_empty() {
            return Ok(String::new());
        }
        let path = self.var("ALIASES_FILE").map_or_else(
            || self.d.checkout.join("local").join("aliases.json"),
            |p| self.d.cwd.join(p),
        );
        match crate::writers::aliases::cli::load(&path.to_string_lossy()) {
            Ok(table) => Ok(crate::writers::aliases::resolve_line(prompt, &table, false)),
            Err(e) => {
                let e = PyErr::new("OSError", e);
                self.warn("aliases", &e);
                Err(e)
            }
        }
    }

    fn intake(&self) -> Result<String, PyErr> {
        let o = IntakeOptions {
            checkout: self.d.checkout.to_path_buf(),
            env: self.d.env,
            clock: self.d.clock.clone(),
            owner: self.d.owner.clone(),
            projects: Vec::new(),
        };
        self.noted("instructions intake", intake_line(&o).map_err(intake_err))
    }

    // #12291: the bundled pending_hook_dedupe.py has no intake step, so no intake
    // failure reaches stdout; `noted` leaves its one stderr line.
    fn quiet_intake_failure(&self) -> bool {
        true
    }

    fn remind_ready(&self) -> Result<bool, PyErr> {
        let r = self.remind_paths().map(|p| p.state.is_file());
        self.noted("reminders", r)
    }

    fn remind_ack(&self, prompt: &str, now: f64) -> Result<(Vec<String>, Vec<String>), PyErr> {
        let r =
            live_remind::ack(prompt, || self.remind_state(), now).and_then(|(rows, problems)| {
                // #12291 W3c-5: no ledger write in the shadow; #12599 PR 5: the script's commit when live.
                if !rows.is_empty()
                    && let Target::Live(_) = self.d.target
                {
                    self.remind_write(&rows, now)?;
                }
                Ok((
                    rows.iter().map(live_remind::key).collect::<Vec<_>>(),
                    problems,
                ))
            });
        if let Ok((acked, _)) = &r {
            self.acked.borrow_mut().extend(acked.iter().cloned());
        }
        self.noted("reminders", r)
    }

    fn remind_footer(&self, now: f64) -> Result<Option<String>, PyErr> {
        let r = self.remind_state().map(|st| {
            let acked = self.acked.borrow();
            let rows: Vec<Json> = unacked(&st, now)
                .into_iter()
                .filter(|x| !acked.contains(&live_remind::key(x)))
                .collect();
            footer_line(&rows)
        });
        self.noted("reminders", r)
    }

    fn stalled_line(&self) -> Result<String, PyErr> {
        let l = self.stalled_ledger()?;
        Ok(line(&l, self.d.clock.as_ref()).unwrap_or_default())
    }

    fn unasked_line(&self) -> Result<String, PyErr> {
        let l = self.stalled_ledger()?;
        let asks = load_open_asks(&self.qroot().join("items"));
        Ok(unasked_line(&l, &asks, self.d.clock.as_ref(), Some(2)).unwrap_or_default())
    }

    fn tick(&self, now: f64) -> Result<(), PyErr> {
        // #12599 PR 5 (ruling 6): the tick is ported; `run-tick` stays Python.
        let Target::Live(fx) = self.d.target else {
            return Ok(());
        };
        let dir = super::live_tick::dir(self.d.checkout, self.d.env);
        let spawn = |log| fx.spawn_tick(self.d.checkout, log);
        if let Err(line) = super::live_tick::tick(&dir, now, self.d.env, &spawn) {
            self.warnings.borrow_mut().push(line);
        }
        Ok(())
    }

    // #12294 (Architect 46b4c60a96): `questions_rc.read_queue()` while `tmux_up(SESSION)`.
    fn queued_in_questions(&self) -> Result<Vec<String>, PyErr> {
        use crate::questions::{TmuxCli, rc};
        let session = (self.d.env)("ARCH_Q_SESSION").unwrap_or_else(|| rc::DEFAULT_SESSION.into());
        let queue = (self.d.env)("ARCH_Q_QUEUE").map_or_else(
            || self.d.checkout.join("inbox").join("interactive-queue.txt"),
            |p| self.d.cwd.join(p),
        );
        let up = TmuxCli::live().and_then(|t| t.has_session(&session));
        let r = match up {
            Ok(true) => rc::read_queue(&queue),
            Ok(false) => Ok(Vec::new()),
            Err(e) => Err(e),
        };
        // The script's `except Exception` hides this one; say it here.
        r.map_err(|e| PyErr::new("OSError", e.to_string()))
            .inspect_err(|e| self.warn("questions queue", e))
    }
}

/// The live `_dashboard_sync`: [`DbCommandSync`] over `dashboard-db.py`,
/// free `A` ids counted in `<checkout>/local/owner-queue` (`dashboard_ids.free_count`).
struct LiveSync<'s> {
    src: &'s LiveSources<'s>,
    fx: &'s dyn Effects,
}

impl SummarySync for LiveSync<'_> {
    fn sync(
        &self,
        item: Option<&str>,
        count: usize,
        oldest: Option<&Message>,
        now: f64,
    ) -> Option<String> {
        let d = &self.src.d;
        let script = d.checkout.join("scripts").join("dashboard-db.py");
        let format = if (d.env)("DASHBOARD_FORMAT").as_deref() == Some("jsonl") {
            Format::Jsonl
        } else {
            Format::Dir
        };
        let root = self.src.qroot();
        let free = || {
            crate::dashboard::Store::new(root.clone(), format)
                .snapshot(&ID_COLLECTIONS)
                .ok()
                .map(|s| free_count(&s, 'A'))
        };
        // `print(..., file=sys.stderr)`: the script's line, as it is.
        let warn = |m: &str| self.src.warnings.borrow_mut().push(m.to_owned());
        DbCommandSync {
            prefix: vec![PYTHON.to_owned(), script.to_string_lossy().into_owned()],
            free_ids: &free,
            runner: self.fx.runner(),
            architect: "tm-architect".to_owned(),
            warn: &warn,
        }
        .sync(item, count, oldest, now)
    }
}

/// A ledger write failure as `datg` raises it: an I/O step as the `OSError`
/// on its file, anything else as `DatgError`.
fn il_err(e: crate::il::IlError) -> PyErr {
    match e {
        crate::il::IlError::Io { what, source } => {
            let path = what.split_once(' ').map_or(what.as_str(), |(_, p)| p);
            io_err(Path::new(path), &source)
        }
        other => PyErr::new("DatgError", other.to_string()),
    }
}

/// An I/O failure as the `OSError` the script would raise on `path`.
fn io_err(path: &Path, e: &std::io::Error) -> PyErr {
    store_err(&crate::dashboard::store::py::PyStoreError::os(
        &path.to_string_lossy(),
        e,
    ))
}
