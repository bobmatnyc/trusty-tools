//! `trusty-architect-session ctx-cycle`: the port of `ctx-cycle.py`, the
//! gated `/clear` plus IL resume for one session (SPEC-IL-01 sections 8-9;
//! #12289, epic #12025, W3a-3).
//!
//! Why: continuous context management without a pause/resume step; the
//! script, frozen at Architect commit `0fbbc81eed`, is dropped at cutover.
//! No poller or schedule runs this port yet.
//! What: [`cli::run`] is the script's command line. One cycle checks the
//! gates (IL fresh, owed exact, crons recorded, no agent or turn, input box,
//! no dialog, rate limit, enabled), writes the `datg digest` checkpoint,
//! and with `--live` re-gates, types `/clear`, verifies the reset, types the
//! resume line and verifies the resume. Every tmux read goes through
//! [`SessionTmux`] (`capture-pane`, `display-message`), every key through
//! [`PaneSender`], every `datg.py` call through [`CycleDatg`]. The written
//! files keep the script's bytes: `ctx-cycle.jsonl` (read by the rate-limit
//! gate and `ctx-watch`), `ctx-cycle.log`, `ctx-checkpoints/*.md` and
//! `ctx-cycle-alerts.jsonl` (read by the poller by byte offset).
//! Departures, each named at its site with `#12289`: the binary wires
//! [`super::DryRunSender`], so `--live` runs every gate and the checkpoint,
//! then stops before the first key (exit 8, the keys it would send on
//! stderr); `datg.py` runs in process ([`LiveDatg`]); the owner's name comes
//! from the schedule's `owner_name`, else the Architect config, and a live
//! run without one exits 1; the Q5 refusal names no owner; the checkpoint's
//! own digest record no longer verifies the resume; silent fallbacks warn
//! (`ctx-cycle: warning: ...`); a crash is one `ctx-cycle: <Class>: <text>`
//! line, exit 1; a failed tmux call's message carries its exit code, not
//! tmux's stderr; gate 7 fails closed on an unreadable `ctx-cycle.jsonl` or
//! a live clear row whose `ts` does not parse (the script counts neither);
//! #13289: gate 7 counts every live row that reached the `/clear` step (the
//! script counts only exit 0), and a live crash from that step on leaves its
//! row with exit 1 (the script logs none).
//! Test: `tests/ctxcycle_parity.rs`, `tests/session_dry_run.rs`.

mod args;
pub mod cli;
mod cost;
mod gates;
mod pane;
mod steps;

use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{PaneSender, SessionTmux};
use crate::Clock;
use crate::ctxwatch::{CtxWatchError, ascii, iso};
use crate::il::json::Json;
use crate::install_paths;
use crate::poller::pyfmt::py_float_repr;
use crate::pystr::py_repr;
use crate::self_ctx::projects_dir;
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// One `datg.py --project <project> <args>` call with `DATG_STATE_DIR` set.
///
/// Why: the checkpoint and the freshness gate read the session's own IL
/// state file through `datg.py`; the parity tests answer it with a fake.
/// What: `(exit code, stdout)`; a call that cannot run is `(2, reason)`.
/// Test: `tests/ctxcycle_parity.rs` (its fake reads `state_dir`).
pub trait CycleDatg {
    /// Runs `datg.py --project <project> <args>` against `state_dir`.
    fn datg(&self, project: &str, args: &[&str], state_dir: &Path) -> (i32, String);
}

/// The real [`CycleDatg`]: the in-process ledger port ([`crate::il::run`]).
// #12289: departure: datg.py runs in process (no DATG_CMD, no python3 child).
pub struct LiveDatg<'a> {
    /// The time the ledger stamps.
    pub clock: &'a dyn Clock,
}

impl CycleDatg for LiveDatg<'_> {
    fn datg(&self, project: &str, args: &[&str], state_dir: &Path) -> (i32, String) {
        let argv: Vec<String> = ["datg", "--project", project]
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        let env =
            crate::il::Env::from_process().with("DATG_STATE_DIR", &state_dir.to_string_lossy());
        let out = crate::il::run(&argv, &String::new, &env, self.clock);
        (out.code, out.stdout)
    }
}

/// What one run reads and drives.
pub struct Deps<'a> {
    /// tmux reads (`capture-pane`, `display-message`).
    pub tmux: &'a dyn SessionTmux,
    /// Keys into the pane.
    pub sender: &'a dyn PaneSender,
    /// `datg.py fresh` and `datg.py digest`.
    pub datg: &'a dyn CycleDatg,
    /// The time and every wait.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout (the script's `ROOT`; the resume line names
    /// `<checkout>/scripts/datg.py`).
    pub checkout: Option<&'a Path>,
    /// The home directory; the install's config dir falls back to it (#11821).
    pub home: &'a Path,
    /// `os.kill(pid, 0)` succeeds or fails with EPERM.
    pub alive: &'a dyn Fn(i64) -> bool,
    /// The Architect config's `owner_name`, read only by a live run whose
    /// schedule sets none ([`super::control::config_owner`]).
    pub owner: &'a dyn Fn() -> Result<String, String>,
}

/// Every path the script reads or writes (`out_paths()` and ctx-watch's).
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    pub(crate) schedule: PathBuf,
    pub(crate) jsonl: PathBuf,
    pub(crate) log: PathBuf,
    pub(crate) ckpt: PathBuf,
    pub(crate) alerts: PathBuf,
    pub(crate) sessions_dir: PathBuf,
    pub(crate) transcripts: PathBuf,
}

/// How a step stops: the script's `CycleError` (logged, its exit code) or
/// an error the script does not catch (one line, exit 1; a row only for a
/// live cycle that reached the `clear` step, #13289).
#[derive(Debug)]
pub(crate) enum Fail {
    /// `CycleError(message, code)`.
    Cycle(String, i32),
    /// `<Class>: <text>` of an uncaught exception.
    Fatal(String),
}

impl From<CtxWatchError> for Fail {
    fn from(e: CtxWatchError) -> Self {
        Self::Fatal(e.to_string())
    }
}

/// `Fail::Cycle`.
pub(crate) fn cycle_err(msg: impl Into<String>, code: i32) -> Fail {
    Fail::Cycle(msg.into(), code)
}

/// An `OSError` the script does not catch, on `path`.
pub(crate) fn os_fatal(e: &std::io::Error, path: &Path) -> Fail {
    Fail::Fatal(format!(
        "{}: {}",
        crate::writers::os_class(e),
        crate::writers::errno_text(e, &path.to_string_lossy())
    ))
}

/// One run: the dependencies, the paths, and the stderr it collects.
pub(crate) struct Cx<'a> {
    pub(crate) d: &'a Deps<'a>,
    pub(crate) p: Paths,
    pub(crate) stderr: RefCell<String>,
}

impl Cx<'_> {
    /// `clock()`.
    pub(crate) fn now(&self) -> f64 {
        self.d.clock.now_unix()
    }

    /// `sleep(n)`.
    pub(crate) fn sleep(&self, secs: u64) {
        self.d.clock.sleep(std::time::Duration::from_secs(secs));
    }

    /// One stderr line.
    pub(crate) fn eprint(&self, line: &str) {
        let mut e = self.stderr.borrow_mut();
        e.push_str(line);
        e.push('\n');
    }

    /// One `ctx-cycle: warning: ...` line (#12289: the script is silent).
    pub(crate) fn warn(&self, text: &str) {
        self.eprint(&format!("ctx-cycle: warning: {text}"));
    }

    /// `say(session, msg)`: one line of `ctx-cycle.log`.
    pub(crate) fn say(&self, session: &str, msg: &str) -> Result<(), Fail> {
        let line = format!("{} {session} {msg}", iso(self.now())?);
        append(&self.p.log, &line)
    }

    /// `read_jsonl(path)`: every line that parses. #12289: an unreadable
    /// file, a bad line or a line that is not an object warns once per read
    /// (the script skips silently, or crashes on a non-object later).
    pub(crate) fn read_jsonl(&self, path: &Path) -> Vec<Json> {
        self.try_read_jsonl(path).unwrap_or_else(|e| {
            self.warn(&format!(
                "{} is unreadable ({e}); read as empty",
                path.display()
            ));
            Vec::new()
        })
    }

    /// [`Cx::read_jsonl`] that hands back a read error other than NotFound
    /// (a missing file is no rows). #12289 D6: gate 7 fails closed on it.
    pub(crate) fn try_read_jsonl(&self, path: &Path) -> std::io::Result<Vec<Json>> {
        let text = match std::fs::read(path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut rows = Vec::new();
        let mut bad = 0;
        for line in text.split_inclusive('\n') {
            match Json::parse(line.trim_end_matches(['\n', '\r'])) {
                Ok(v @ Json::Obj(_)) => rows.push(v),
                _ => bad += 1,
            }
        }
        if bad > 0 {
            self.warn(&format!(
                "{} has {bad} line(s) that are not JSON objects; skipped",
                path.display()
            ));
        }
        Ok(rows)
    }

    /// The ctx-watch readers' warning sink: their lines go to stderr as they are.
    pub(crate) fn sink(&self) -> impl Fn(&str) + '_ {
        move |line: &str| self.eprint(line)
    }
}

/// `append(path, line)`: `makedirs`, then one line in append mode.
pub(crate) fn append(path: &Path, line: &str) -> Result<(), Fail> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| os_fatal(&e, dir))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| os_fatal(&e, path))?;
    writeln!(f, "{line}").map_err(|e| os_fatal(&e, path))
}

/// `json.dumps(v)`: default separators, `ensure_ascii`.
pub(crate) fn dumps(v: &Json) -> String {
    ascii(&v.dump_spaced())
}

/// Python `repr(v)` of a JSON value (`str()` of a dict or list).
pub(crate) fn repr(v: &Json) -> String {
    match v {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Int(n) => n.to_string(),
        Json::Float(f) => py_float_repr(*f),
        Json::Str(s) => py_repr(s),
        Json::Arr(a) => format!("[{}]", a.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Json::Obj(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `len(v)` for the values the script measures (`v or []`).
pub(crate) fn py_len(v: Option<&Json>) -> Result<usize, Fail> {
    match v {
        None => Ok(0),
        Some(x) if !x.truthy() => Ok(0),
        Some(Json::Arr(a)) => Ok(a.len()),
        Some(Json::Obj(m)) => Ok(m.len()),
        Some(Json::Str(s)) => Ok(s.chars().count()),
        Some(other) => Err(Fail::Fatal(format!(
            "TypeError: object of type {} has no len()",
            if matches!(other, Json::Float(_)) {
                "'float'"
            } else {
                "'int'"
            }
        ))),
    }
}

/// `out_paths()`, `load_schedule()`'s path and ctx-watch's registry and
/// transcript roots: each variable when set and non-empty, else its default
/// under the checkout, else a refusal (exit 1).
pub(crate) fn paths(d: &Deps<'_>, prog: &str) -> Result<Paths, Outcome> {
    let var = |name: &str| (d.env)(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let rooted = |name: &str, rel: &str| -> Result<PathBuf, Outcome> {
        match (var(name), d.checkout) {
            (Some(v), _) => Ok(v),
            (None, Some(root)) => Ok(root.join(rel)),
            // #12289: departure: no variable and no checkout refuses (exit 1).
            (None, None) => Err(no_checkout(prog, &format!(" (or set {name})"))),
        }
    };
    let inbox = rooted("SUPERVISOR_INBOX_DIR", "inbox")?;
    let schedule = rooted("IL_SCHEDULE", "local/il-schedule.json")?;
    let jsonl = rooted("CTX_CYCLE_JSONL", "local/usage/ctx-cycle.jsonl")?;
    let (sessions, base) = (var("SESSIONS_DIR"), var("TRANSCRIPT_BASE"));
    let projects = match (&sessions, &base) {
        (Some(_), Some(_)) => None,
        _ => {
            // #12289: departure: the install's config dir (#11821), where the script reads `~`.
            let dir = install_paths::config_dir(d.home, d.env).map_err(|e| Outcome {
                stdout: String::new(),
                stderr: format!("{prog}: {e}\n"),
                code: 1,
            })?;
            Some(projects_dir(&dir.path))
        }
    };
    let from_config = |leaf: &str| {
        projects
            .as_ref()
            .map(|p| p.with_file_name(leaf))
            .unwrap_or_default()
    };
    Ok(Paths {
        schedule,
        log: var("CTX_CYCLE_LOG").unwrap_or_else(|| inbox.join("ctx-cycle.log")),
        ckpt: var("CTX_CHECKPOINT_DIR").unwrap_or_else(|| inbox.join("ctx-checkpoints")),
        alerts: inbox.join("ctx-cycle-alerts.jsonl"),
        jsonl,
        sessions_dir: sessions.unwrap_or_else(|| from_config("sessions")),
        transcripts: base.unwrap_or_else(|| from_config("projects")),
    })
}
