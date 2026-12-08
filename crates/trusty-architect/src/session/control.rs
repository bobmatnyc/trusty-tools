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
//! the relay marker is the config's `owner_name` ([`relaunch_owner`]; #12433:
//! as the bundled copy, an unset name drops it, and a config that does not
//! load is logged as `IL-CONFIG` and exits 1);
//! tmux's stderr is not appended to `restart.log`; a `kill-server` that
//! cannot run is logged as `kill-server failed: <error>`; the `INT`/`TERM` traps of `self-clear.sh` are not
//! ported (the live path is unwired); a missing session argument is a usage
//! line, not bash's unbound-variable error.
//!
//! Ported, not replaced by a tm command (#12289 AC2, from #12037). Compared:
//! `tm fleet relaunch` (`crates/trusty-mpm/src/bin/tm/cli/actions/fleet.rs:66-83`,
//! `crates/trusty-mpm/src/bin/tm/commands/fleet/relaunch.rs:1-19`) and
//! `tm architect restart` (`crates/trusty-mpm/src/bin/tm/cli/actions/architect.rs:166-176`,
//! `crates/trusty-mpm/src/bin/tm/commands/fleet/restart.rs:1-26`). There is no
//! `tm fleet restart`.
//! - Target: both tm verbs act on the Architect's own session only;
//!   `session-relaunch.sh` restarts any named PM pane, and `fleet-restart.sh`
//!   kills the whole tmux server and resumes every listed session through
//!   `tm sessions resume`. No tm verb restarts the server.
//! - Mechanism: `tm fleet relaunch` stops `claude` by SIGTERM then SIGKILL
//!   and starts a recorded launch (`relaunch.rs:413-417`); the script types
//!   `/exit`, then `tm`, then `/rename`, optional `/remote-control`, and
//!   `/tm-session-resume` or the `--il` resume line.
//! - Caller: `tm fleet relaunch` refuses inside Claude Code
//!   (`crates/trusty-mpm/src/bin/tm/commands/fleet/mod.rs:163`), and GP-013
//!   denies it to every hooked session, the Architect included
//!   (`crates/trusty-mpm/src/core/guard_policy_entries.rs:160-168`). The
//!   scripts run from the Architect, a hooked session.
//! - Gates: `tm architect restart` requires a fresh ledger checkpoint and an
//!   idle box; `session-relaunch.sh` gates on the input box and `--il`
//!   ledger, `fleet-restart.sh` on the unlisted-session guard.
//!
//! Decision: ported. Neither tm verb restarts a non-Architect pane or the
//! server, and the Architect cannot run `tm fleet relaunch` at all.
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
    /// The owner's name for the relay marker. Called only by
    /// `session-relaunch --il`; an `Err` is the verb's exit-1 message.
    // #12289: resolved lazily so the other verbs never fail on the config.
    pub owner: &'a dyn Fn() -> Result<String, String>,
}

/// `architect_config.py owner-name` as `session-relaunch.sh --il` runs it
/// (#12433, bundled #10571 S2): `owner_name`, `""` when unset.
///
/// Why: the relay marker's name is instance data; the bundled script reads it
/// through the config loader and drops it when none is set.
/// What: [`crate::architect_config::load`] at `checkout`; `Err` is the line
/// the script's `2>>"$L"` writes to the relaunch log.
/// Test: `relaunch_il_reads_the_owner_like_the_bundled_script`, the
/// `rel_il_owner_*` and `rel_il_config_*` cases of `relaunch_goldens_replay`.
///
/// # Errors
/// `architect_config: <error>` when the config does not load.
pub fn relaunch_owner(
    checkout: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let root = checkout.ok_or("architect_config: no Architect checkout")?;
    crate::architect_config::load(root, env)
        .map(|c| c.owner_name)
        .map_err(|e| format!("architect_config: {e}"))
}

/// Why: the `ctx-cycle` relay marker names the owner, and the port invents no name.
/// What: `owner_name` from the Architect config (`local/architect.json`, or
/// `ARCHITECT_CONFIG`, with `ARCHITECT_OWNER_NAME` over it); an unreadable
/// config, no checkout, or an unset name is an `Err` naming the cause.
/// Test: `relaunch_il_reads_the_owner_like_the_bundled_script` (the unset case).
///
/// # Errors
/// The message the verb prints before it exits 1.
pub fn config_owner(
    checkout: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let root = checkout.ok_or("no Architect checkout to read owner_name from")?;
    let c = crate::architect_config::load(root, env)
        .map_err(|e| format!("the relay marker needs owner_name: {e}"))?;
    if c.owner_name.is_empty() {
        return Err(format!(
            "the relay marker needs owner_name: {}: owner_name is unset \
             (set it there or in ARCHITECT_OWNER_NAME)",
            c.path
        ));
    }
    Ok(c.owner_name)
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
    // #12433: the bundled `architect_config.py owner-name` read.
    let owner = || relaunch_owner(checkout, env);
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
            // #12289: wiring a live sender or fleet requires porting the
            // INT/TERM/HUP traps (wake-suppress cleanup) first.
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
