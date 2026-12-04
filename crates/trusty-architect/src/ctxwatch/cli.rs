//! `ctx-watch.py [--json] [--now ISO] [--no-state] [--session NAME]` (#12294).
//!
//! Why: the drop-in for the script's command line, its stdout lines, its
//! two written files and its exit codes.
//! What: [`run`] parses argv as `argparse` does (usage errors exit 2, a bad
//! `--now` exits 2), resolves the paths ([`paths`]) and runs [`step`]:
//! load the schedule and the debounce state, [`super::evaluate`], then,
//! unless `--no-state`, write the state with `.tmp` + rename in
//! `json.dump`'s bytes and append one proxy row per evaluated session.
//! Candidates print one JSON line each, or one `indent=1` list (`--json`).
//! An error the script would not catch prints `ctx-watch: <Class>: <text>`
//! and exits 1 with nothing written (#12294: the script prints a traceback).
//! Test: `ctxwatch_goldens_replay_against_the_port`, `the_binary_runs_ctx_watch`.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::eval::{Paths, Reads};
use super::{Candidate, CtxWatchError, Warn, ascii, evaluate, load_schedule, parse_iso};
use crate::Clock;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::il::json::Json;
use crate::install_paths;
use crate::pyjson_file::{LoadError, load};
use crate::self_ctx::projects_dir;
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// The program name the script's messages carry.
pub const PROG: &str = "ctx-watch.py";

const USAGE: &str =
    "usage: ctx-watch.py [-h] [--json] [--now NOW] [--no-state] [--session SESSION]\n";

const HELP_BODY: &str = "\nEvaluate clear signals S1-S5 (SPEC-IL-01 section 7).\n\noptions:\n  \
-h, --help         show this help message and exit\n  \
--json             one JSON list instead of one line per candidate\n  \
--now NOW          ISO time to evaluate at (default: now)\n  \
--no-state         write no debounce state or proxy rows\n  \
--session SESSION  only this session\n";

const OPTS: [Opt; 5] = [
    HELP,
    Opt {
        long: "--json",
        short: None,
        value: false,
    },
    Opt {
        long: "--now",
        short: None,
        value: true,
    },
    Opt {
        long: "--no-state",
        short: None,
        value: false,
    },
    Opt {
        long: "--session",
        short: None,
        value: true,
    },
];

/// What one run reads.
pub struct Deps<'a> {
    /// The time when `--now` is not given.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout (the script's `ROOT`), for the default paths.
    pub checkout: Option<&'a Path>,
    /// The home directory; the install's config dir falls back to it (#11821).
    pub home: &'a Path,
    /// `os.kill(pid, 0)` succeeds or fails with EPERM.
    pub alive: &'a dyn Fn(i64) -> bool,
}

/// `os.kill(pid, 0)` liveness, EPERM counting as alive: the real [`Deps::alive`].
pub fn live_pid(pid: i64) -> bool {
    crate::poller::ctx::pid_alive(pid)
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// The script's `paths()`: each variable when set and non-empty, else its
/// default under the checkout. #12294: the session registry and transcripts
/// default under the install's config dir ([`install_paths::config_dir`],
/// #11821) where the script reads `~`; a default with no checkout refuses
/// the run (exit 1). #12433 (bundled #10571): `ARCHITECT_INBOX_DIR`, the
/// poller's inbox, outranks `SUPERVISOR_INBOX_DIR`.
/// Test: `architect_inbox_dir_outranks_supervisor_inbox_dir`.
///
/// # Errors
/// The exit-1 [`Outcome`] for a missing checkout or an unresolvable config dir.
pub fn paths(d: &Deps<'_>) -> Result<Paths, Outcome> {
    let var = |name: &str| (d.env)(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let rooted = |name: &str, rel: &str| -> Result<PathBuf, Outcome> {
        match (var(name), d.checkout) {
            (Some(v), _) => Ok(v),
            (None, Some(root)) => Ok(root.join(rel)),
            // #12294: departure: no variable and no checkout refuses (exit 1).
            (None, None) => Err(no_checkout("ctx-watch", &format!(" (or set {name})"))),
        }
    };
    // #12433: the poller's inbox first, as the bundled copy reads it.
    let inbox = match var("ARCHITECT_INBOX_DIR") {
        Some(dir) => dir,
        None => rooted("SUPERVISOR_INBOX_DIR", "inbox")?,
    };
    let schedule = rooted("IL_SCHEDULE", "local/il-schedule.json")?;
    let proxy = rooted("CTX_PROXY_LOG", "local/usage/ctx-proxy.jsonl")?;
    let cycle_jsonl = rooted("CTX_CYCLE_JSONL", "local/usage/ctx-cycle.jsonl")?;
    let (sessions, base) = (var("SESSIONS_DIR"), var("TRANSCRIPT_BASE"));
    let projects = match (&sessions, &base) {
        (Some(_), Some(_)) => None,
        _ => {
            // #12294: departure: the install's config dir (#11821), where the script reads `~`.
            let dir = install_paths::config_dir(d.home, d.env)
                .map_err(|e| done(String::new(), format!("ctx-watch: {e}\n"), 1))?;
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
        state: inbox.join("ctx-watch-state.json"),
        proxy,
        cycle_jsonl,
        sessions_dir: sessions.unwrap_or_else(|| from_config("sessions")),
        transcripts: base.unwrap_or_else(|| from_config("projects")),
    })
}

fn os_fatal(e: &std::io::Error, path: &Path) -> CtxWatchError {
    CtxWatchError::Fatal {
        class: crate::writers::os_class(e),
        text: crate::writers::errno_text(e, &path.to_string_lossy()),
    }
}

/// `save_json_atomic(path, obj)`: `<path>.tmp`, then `os.replace`, in
/// `json.dump`'s default bytes (the Python poller writes the same file).
/// #12294 W3e-2: `il-cron` saves its state with it too.
pub(crate) fn save_json_atomic(path: &Path, obj: &Json) -> Result<(), CtxWatchError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| os_fatal(&e, dir))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, ascii(&obj.dump_spaced())).map_err(|e| os_fatal(&e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| os_fatal(&e, path))
}

/// One cycle's result: the candidates, and the error that withheld the
/// debounce state when `ctx-watch-state.json` exists but does not load.
#[derive(Debug, Clone, PartialEq)]
pub struct Stepped {
    /// The candidates to print.
    pub candidates: Vec<Candidate>,
    /// Why the debounce state was not loaded nor written, S2 and S4 withheld.
    pub state_error: Option<String>,
}

/// The signals whose debounce lives in `ctx-watch-state.json`.
const DEBOUNCED: [&str; 2] = ["S2", "S4"];

/// The debounce state: `{}` when the file is missing, the object it holds,
/// or `Err` naming why a file that exists does not load as an object.
// #12294: departure: fail closed on an unreadable debounce state (Architect 12:14Z)
fn load_state(path: &Path) -> Result<Json, String> {
    match load(path) {
        Ok(v @ Json::Obj(_)) => Ok(v),
        Ok(_) => Err(format!("{} is not a JSON object", path.display())),
        Err(LoadError::NotFound(_)) => Ok(Json::Obj(Vec::new())),
        Err(LoadError::Other(why)) => Err(format!("{} does not load ({why})", path.display())),
    }
}

/// `step(now, only, write)`: this cycle's candidates; with `write`, the
/// debounce state and the proxy rows are persisted.
///
/// Why: #12294 ruling (Architect 12:14Z): a debounce state that exists but
/// does not load would read as `{}` and re-fire every S2/S4 alert.
/// What: a missing state starts as `{}`. A state that exists but does not
/// load as an object is never written, the S2 and S4 candidates are
/// withheld (from the proxy rows' `fired` too), and [`Stepped::state_error`]
/// names the cause; the proxy rows are still appended.
/// Test: `a_corrupt_debounce_state_fails_closed`,
/// `a_missing_debounce_state_starts_empty_and_is_written`.
///
/// # Errors
/// [`CtxWatchError::Fatal`] from [`evaluate`] or a failed write.
pub fn step(
    now: f64,
    only: Option<&str>,
    write: bool,
    r: &Reads<'_>,
) -> Result<Stepped, CtxWatchError> {
    let p = r.paths;
    let sched = load_schedule(&p.schedule, r.warn);
    // #12294: departure: fail closed on an unreadable debounce state (Architect 12:14Z)
    let (mut wstate, state_error) = match load_state(&p.state) {
        Ok(v) => (v, None),
        Err(e) => (Json::Obj(Vec::new()), Some(e)),
    };
    let (mut cands, mut rows) = evaluate(&sched, now, &mut wstate, only, r)?;
    if state_error.is_some() {
        cands.retain(|c| !DEBOUNCED.contains(&c.signal));
        rows.iter_mut()
            .for_each(|row| row.fired.retain(|s| !DEBOUNCED.contains(s)));
    }
    if write {
        if state_error.is_none() {
            save_json_atomic(&p.state, &wstate)?;
        }
        if !rows.is_empty() {
            if let Some(dir) = p.proxy.parent() {
                std::fs::create_dir_all(dir).map_err(|e| os_fatal(&e, dir))?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&p.proxy)
                .map_err(|e| os_fatal(&e, &p.proxy))?;
            for row in &rows {
                writeln!(f, "{}", ascii(&row.to_json().dump_spaced()))
                    .map_err(|e| os_fatal(&e, &p.proxy))?;
            }
        }
    }
    Ok(Stepped {
        candidates: cands,
        state_error,
    })
}

/// `main(argv)`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let a = match argparse::parse(args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return done(format!("{USAGE}{HELP_BODY}"), String::new(), 0),
        Parsed::Error(msg) => return done(String::new(), argparse::error(USAGE, PROG, &msg), 2),
    };
    let now = match a.values[2].as_deref().filter(|s| !s.is_empty()) {
        None => d.clock.now_unix(),
        Some(s) => match parse_iso(s) {
            Some(t) => t,
            None => return done(String::new(), "ctx-watch: bad --now\n".into(), 2),
        },
    };
    let p = match paths(d) {
        Ok(p) => p,
        Err(out) => return out,
    };
    let stderr = RefCell::new(String::new());
    let warn: Warn<'_> = &|line: &str| {
        let mut s = stderr.borrow_mut();
        s.push_str(line);
        s.push('\n');
    };
    let reads = Reads {
        paths: &p,
        alive: d.alive,
        warn,
    };
    let only = a.values[4].as_deref();
    match step(now, only, !a.flags[3], &reads) {
        Ok(Stepped {
            candidates: cands,
            state_error,
        }) => {
            let stdout = if a.flags[1] {
                let list = Json::Arr(cands.iter().map(Candidate::to_json).collect());
                format!("{}\n", ascii(&list.dump_pretty()))
            } else {
                cands
                    .iter()
                    .map(|c| format!("{}\n", ascii(&c.to_json().dump_spaced())))
                    .collect()
            };
            let mut err = stderr.into_inner();
            match state_error {
                None => done(stdout, err, 0),
                // #12294: departure: fail closed on an unreadable debounce state (Architect 12:14Z)
                Some(e) => {
                    err.push_str(&format!(
                        "ctx-watch: error: debounce state {e}: not written, S2/S4 withheld\n"
                    ));
                    done(stdout, err, 1)
                }
            }
        }
        // #12294: departure: one line where the script prints a traceback.
        Err(e) => {
            let mut err = stderr.into_inner();
            err.push_str(&format!("ctx-watch: {e}\n"));
            done(String::new(), err, 1)
        }
    }
}
