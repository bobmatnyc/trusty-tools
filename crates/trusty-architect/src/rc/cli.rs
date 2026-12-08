//! `trusty-architect-rc`: `restore <session>...`, `disconnect <session>`,
//! `url <session>` (#12281).
//!
//! Why: one binary in place of the three rc scripts, with the scripts'
//! arguments, stdout lines and exit codes.
//! What: [`run`] dispatches on the verb. `restore` and `disconnect` log to
//! `RC_RESTORE_LOG`, else `<checkout>/inbox/relaunch.log` (restore creates
//! the directory first); `url` reads `RC_URL_LOG`, else the same file. With
//! neither the variable nor a checkout, the run is refused (exit 1). A log
//! that cannot be opened is exit 1 before any tmux call. [`run_live`] adds
//! the real tmux, from [`crate::questions::LIVE_TMUX`] only.
//! Test: `tests/rc_parity.rs` (`every_golden_case_replays_against_the_port`,
//! `an_unwritable_log_refuses_before_any_tmux_call`).

use std::path::{Path, PathBuf};

use super::disconnect::disconnect;
use super::pane::{LiveTmux, NoTmux};
use super::restore::restore;
use super::urls::latest_url;
use super::{Ctx, Log, RcTmux};
use crate::Clock;
use crate::questions::TmuxCli;
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// The program name in messages.
pub const PROG: &str = "trusty-architect-rc";

/// What one run reads.
pub struct Deps<'a> {
    /// The tmux the `restore` and `disconnect` verbs drive.
    pub tmux: &'a dyn RcTmux,
    /// Log stamps and waits.
    pub clock: &'a dyn Clock,
    /// The environment (`RC_*`, `TMUX_SOCKET`).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout, for the default log path.
    pub checkout: Option<&'a Path>,
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `${NAME:-<checkout>/inbox/relaunch.log}`, or the refusal.
fn log_path(d: &Deps<'_>, name: &str) -> Result<PathBuf, Outcome> {
    match ((d.env)(name).filter(|v| !v.is_empty()), d.checkout) {
        (Some(v), _) => Ok(PathBuf::from(v)),
        (None, Some(root)) => Ok(root.join("inbox").join("relaunch.log")),
        (None, None) => Err(no_checkout(PROG, &format!(" (or set {name})"))),
    }
}

/// Runs `argv` (the verb first); see the module docs.
pub fn run(argv: &[String], d: &Deps<'_>) -> Outcome {
    let rest = argv.get(1..).unwrap_or_default();
    match argv.first().map(String::as_str) {
        Some("restore") => {
            if rest.is_empty() {
                return done(
                    String::new(),
                    format!("usage: {PROG} restore <session>...\n"),
                    1,
                );
            }
            with_log(d, true, |ctx| restore(ctx, PROG, rest))
        }
        Some("disconnect") => match rest.first().filter(|s| !s.is_empty()) {
            None => done(
                String::new(),
                format!("{PROG}: 1: usage: {PROG} disconnect <session>\n"),
                1,
            ),
            Some(s) => with_log(d, false, |ctx| disconnect(ctx, PROG, s)),
        },
        Some("url") => {
            let found = match (rest, log_path(d, "RC_URL_LOG")) {
                ([s], Ok(log)) => latest_url(s, &log),
                (_, Err(refused)) if rest.len() == 1 => return refused,
                _ => None,
            };
            match found {
                Some(u) => done(format!("{u}\n"), String::new(), 0),
                None => done(String::new(), String::new(), 1),
            }
        }
        _ => done(
            String::new(),
            format!("usage: {PROG} restore <session>... | disconnect <session> | url <session>\n"),
            2,
        ),
    }
}

/// Opens the log (after `mkdir -p` of its directory when `mkdir`), then runs `f`.
fn with_log(d: &Deps<'_>, mkdir: bool, f: impl FnOnce(&Ctx<'_>) -> Outcome) -> Outcome {
    let path = match log_path(d, "RC_RESTORE_LOG") {
        Ok(p) => p,
        Err(refused) => return refused,
    };
    if mkdir {
        // The script's `mkdir -p` failure is not fatal; the open decides.
        let _ = path.parent().map(std::fs::create_dir_all);
    }
    match Log::open(&path) {
        Ok(log) => f(&Ctx {
            tmux: d.tmux,
            clock: d.clock,
            env: d.env,
            log,
            tag_session: true,
        }),
        Err(e) => done(String::new(), format!("{PROG}: {e}\n"), 1),
    }
}

/// [`run`] against the real tmux: the first of
/// [`crate::questions::LIVE_TMUX`], `-S $TMUX_SOCKET` on the lib calls.
/// With no tmux binary, every tmux call fails and the session fails.
pub fn run_live(
    argv: &[String],
    clock: &dyn Clock,
    env: &dyn Fn(&str) -> Option<String>,
    checkout: Option<&Path>,
) -> Outcome {
    let live = TmuxCli::live().map(|t| LiveTmux::new(t.program(), env("TMUX_SOCKET")));
    let none;
    let tmux: &dyn RcTmux = match &live {
        Ok(t) => t,
        Err(e) => {
            none = NoTmux(e.to_string());
            &none
        }
    };
    run(
        argv,
        &Deps {
            tmux,
            clock,
            env,
            checkout,
        },
    )
}
