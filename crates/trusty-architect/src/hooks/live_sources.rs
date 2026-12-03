//! The live [`Sources`] of `pending-hook-dedupe` (#12291 W3c-5): the sibling
//! modules of `pending_hook_dedupe.py`, read from the Architect checkout
//! through the crate's ports.
//!
//! Why: until now the hook ran on [`super::cli::NoSources`], so it said
//! nothing about pending owner answers, the user state, PM messages, names,
//! unfiled instructions, reminders or stalled tasks. The switch needs the
//! real reads first, selectable and with no live write.
//! What: [`LiveSources`] answers each [`Sources`] call as the script's
//! module does, reading the checkout (store `local/owner-queue`, `inbox/`,
//! `local/aliases.json`, the Intent Ledger, the transcripts):
//!
//! | call | port | writes |
//! |---|---|---|
//! | `pending` | `dashboard::pyanswers` | none |
//! | `effective`, `record_signal`, `sync_signal` | [`super::live_signal`] | overlay in the shadow |
//! | `level` | `technical_level::normalize` over the store | none |
//! | `inject_block` | `inbox::escalate` | escalation state in the shadow; dashboard sync a no-op |
//! | `resolve_names` | `writers::aliases` | none |
//! | `intake` | `instructions::intake_line` | none |
//! | `remind_*` | [`super::live_remind`], `il::remind` | ack write a no-op |
//! | `stalled_line`, `unasked_line` | `tasks::stalled` | none |
//! | `tick` | none (`model_cases` stays Python) | none |
//!
//! A read the script swallows silently (a pending `OSError`, the alias
//! table, an unreadable inbox) or turns into a context line (unread,
//! intake, reminders) also leaves one `hooks: live: <source>: <error>`
//! line in [`LiveSources::take_warnings`], for the binary's stderr.
//! Test: `live_sources_match_python_goldens`,
//! `every_live_source_failure_fails_open_with_one_stderr_line` (tests/hooks_live_sources.rs).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Clock;
use crate::dashboard::pyanswers::{ILIO_ACTOR, pending, qualified};
use crate::dashboard::store::py::{Options as StoreOptions, PyStore};
use crate::hooks::live_remind::{self, footer_line, unacked};
use crate::hooks::live_signal::{Signals, store_err};
use crate::hooks::pending_output::Sources;
use crate::hooks::py::PyErr;
use crate::il::json::Json;
use crate::il::store::{Where, resolve_with};
use crate::inbox::cursor::{Inbox, Message};
use crate::inbox::escalate::{EscalationState, SummarySync, inject_block_at};
use crate::instructions::{InstructionsError, Options as IntakeOptions, intake_line};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps, get};
use crate::tasks::Ledger;
use crate::tasks::stalled::{line, load_open_asks, unasked_line};

/// The value of `ARCHITECT_HOOKS_SOURCES` that selects these sources.
pub const KNOB: &str = "ARCHITECT_HOOKS_SOURCES";

/// `_dashboard_sync` before the cutover: every sync fails, so nothing is
/// filed on the live dashboard (#12291 W3c-5).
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
    /// `<checkout>/local/shadow/hooks`, where every write goes.
    pub shadow: PathBuf,
    /// The owner's name (`owner_name`).
    pub owner: String,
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
        f(&Signals {
            store: &store,
            overlay: self.d.shadow.join("owner-signal.json"),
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
        // #12291 W3c-5: read the live escalation state, save it in the shadow.
        let state = EscalationState {
            read: inbox.path("pm-escalation.json"),
            write: self.d.shadow.join("pm-escalation.json"),
        };
        let r = inject_block_at(&inbox, now, &NoSync, &state)
            .map(Option::unwrap_or_default)
            .map_err(|e| io_err(&state.write, &e));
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
        let r = intake_line(&o).map_err(intake_err);
        self.noted("instructions intake", r)
    }

    fn remind_ready(&self) -> Result<bool, PyErr> {
        let w = Where {
            project: self.il_dir(),
            session: None,
            state_dir: self.var("DATG_STATE_DIR").map(|d| self.d.cwd.join(d)),
            env_session: (self.d.env)("DATG_SESSION"),
            tmux_pane: (self.d.env)("TMUX_PANE"),
        };
        let r = resolve_with(&w, self.d.pane_session)
            .map(|p| p.state.is_file())
            .map_err(|e| PyErr::new("DatgError", e.to_string()));
        self.noted("reminders", r)
    }

    fn remind_ack(&self, prompt: &str, now: f64) -> Result<(Vec<String>, Vec<String>), PyErr> {
        // #12291 W3c-5: the ack's ledger write is a no-op before the cutover.
        let r = live_remind::ack(prompt, || self.remind_state(), now);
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

    fn tick(&self, _: f64) -> Result<(), PyErr> {
        // `model_cases` stays Python (port rule); its tick is not run here.
        Ok(())
    }
}

/// An I/O failure as the `OSError` the script would raise on `path`.
fn io_err(path: &Path, e: &std::io::Error) -> PyErr {
    store_err(&crate::dashboard::store::py::PyStoreError::os(
        &path.to_string_lossy(),
        e,
    ))
}
