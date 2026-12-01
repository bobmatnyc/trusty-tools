//! `trusty-architect-session session-relaunch | self-clear | fleet-restart`:
//! the control verbs (#12289, epic #12025, W3a-2).
//!
//! Why: ports `session-relaunch.sh`, `self-clear.sh` and `fleet-restart.sh`,
//! frozen at Architect commit `0fbbc81eed`, so the poller can drop them at
//! cutover. The poller still spawns the scripts until then.
//! What: [`run`] dispatches on the verb. Every tmux read goes through
//! [`SessionTmux`], every key and `rename-window` through [`PaneSender`],
//! `kill-server` and `tm sessions resume` through [`FleetControl`], and every
//! other process through [`Host`]. [`run_live`] wires [`DryRunSender`] and
//! [`DryRunFleet`]: the binary sends no keys and kills nothing (AC1). Each
//! verb runs its gates, then stops before its first key with a
//! `<name> SKIP dry run` line and the keys it would send.
//! Departures, each named at its site with `#12289`: the checkout is the one
//! at or above the working directory (the scripts used their own location);
//! a tmux call that cannot run fails the verb (exit 1); the owner's name in
//! the relay marker comes from the rig config; tmux's stderr is not appended
//! to `restart.log`; the `INT`/`TERM` traps of `self-clear.sh` are not
//! ported (the live path is unwired); a missing session argument is a usage
//! line, not bash's unbound-variable error.
//! Test: `tests/session_control_parity.rs`, `tests/session_dry_run.rs`.

use std::path::Path;
use std::time::Duration;

use super::host::LiveHost;
use super::{
    DryRunFleet, DryRunSender, FleetControl, LiveReads, PaneSender, SessionTmux, fleet, host::Host,
    relaunch, self_clear,
};
use crate::Clock;
use crate::spec_drift::Outcome;

/// The program name in messages.
pub const PROG: &str = "trusty-architect-session";

/// The verbs [`run`] answers.
pub const CONTROL_VERBS: [&str; 3] = ["session-relaunch", "self-clear", "fleet-restart"];

/// What one control run reads and drives.
pub struct ControlDeps<'a> {
    /// tmux reads (`capture-pane`, `list-sessions`, `display`, `display-message`).
    pub tmux: &'a dyn SessionTmux,
    /// Keys and `rename-window` into a pane.
    pub sender: &'a dyn PaneSender,
    /// `kill-server` and `tm sessions resume`.
    pub fleet: &'a dyn FleetControl,
    /// Every other process the scripts start.
    pub host: &'a dyn Host,
    /// The time and every wait.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout (the scripts' `SUPERVISOR_DIR` / `ROOT`).
    pub checkout: Option<&'a Path>,
    /// The owner's name for the relay marker, from the rig config.
    pub owner: &'a str,
}

pub(crate) fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `$NAME` when set and non-empty (`${NAME:-...}`).
pub(crate) fn var(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name).filter(|v| !v.is_empty())
}

/// `sleep <secs>`; a value `sleep` rejects waits not at all.
pub(crate) fn sleep_text(clock: &dyn Clock, secs: &str) {
    let d = secs
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|s| Duration::try_from_secs_f64(s).ok());
    if let Some(d) = d {
        clock.sleep(d);
    }
}

/// `date -u +<fmt>` at the clock's time.
pub(crate) fn stamp(clock: &dyn Clock, fmt: &str) -> String {
    let secs = clock.now_unix().floor() as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format(fmt).to_string())
        .unwrap_or_default()
}

/// `awk '{print $2}'` of `<pane> <line>`: the line's first word.
pub(crate) fn first_word(line: &str) -> String {
    line.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The `would send` lines of a dry run, one per tmux argv.
pub(crate) fn would(calls: &[Vec<String>]) -> String {
    calls
        .iter()
        .map(|a| format!("would send: tmux {}\n", a.join(" ")))
        .collect()
}

/// Runs `argv` (the verb first).
pub fn run(argv: &[String], d: &ControlDeps<'_>) -> Outcome {
    let rest = argv.get(1..).unwrap_or_default();
    match argv.first().map(String::as_str) {
        Some(v @ "session-relaunch") => relaunch::run(&format!("{PROG} {v}"), rest, d),
        Some(v @ "self-clear") => self_clear::run(&format!("{PROG} {v}"), rest, d),
        Some(v @ "fleet-restart") => fleet::run(&format!("{PROG} {v}"), rest, d),
        _ => done(
            String::new(),
            format!(
                "usage: {PROG} session-relaunch [--stop-tasks] [--rc] [--il <dir> [--il-session <name>]] \
                 <session> [log] | self-clear [--live] | fleet-restart [--force] [--rc] \
                 [--wait-server SECONDS] <session>...\n"
            ),
            2,
        ),
    }
}

/// [`run`] against the real tmux for reads and [`DryRunSender`] /
/// [`DryRunFleet`] for every write: the binary sends nothing (#12289 AC1).
pub fn run_live(
    argv: &[String],
    clock: &dyn Clock,
    env: &dyn Fn(&str) -> Option<String>,
    checkout: Option<&Path>,
    home: &Path,
) -> Outcome {
    // #12289: the scripts' own tmux calls carry `-S` in their argv, so the
    // reader adds no socket of its own.
    let reads = LiveReads::new(None);
    // #12289: departure: the marker's name is the rig config's owner_name,
    // never a name in this crate.
    let owner = checkout
        .and_then(|c| crate::architect_config::load(c, env).ok())
        .map(|c| c.owner_name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Owner".to_owned());
    let host = LiveHost {
        checkout,
        home,
        env,
        clock,
    };
    run(
        argv,
        &ControlDeps {
            tmux: &reads,
            sender: &DryRunSender,
            fleet: &DryRunFleet,
            host: &host,
            clock,
            env,
            checkout,
            owner: &owner,
        },
    )
}
