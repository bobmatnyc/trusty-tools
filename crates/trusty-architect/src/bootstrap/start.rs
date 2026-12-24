//! `architect-start.sh [--rc]`: the shell part of the post-launch step (#12290 W3b-1).
//!
//! Why: the poller must run at the configured cadence and Remote Control must
//! be on, or a fresh install is half-deployed. #12433: ported to the bundled
//! copy, where `poll_interval_s` is the one cadence source (#11369).
//! What: [`report`] loads `local/architect.json` ([`architect_config::load`]);
//! a file that does not load prints `architect_config: <error>` and `not
//! started: ...` on stderr and exits 1 before anything starts. It then runs
//! `<checkout>/scripts/start-fleet-poll.sh` with no `--interval` (the poller
//! reads `poll_interval_s`); a failure prints `not started: start-fleet-poll.sh
//! failed (see above)` and exits 1. Then it prints `poll interval: <n>s
//! (poll_interval_s)`, says whether the Architect session (`ARCHITECT_SESSION`,
//! default `tm-architect`; `-S $TMUX_SOCKET` when set) is running, and with
//! `--rc` runs `<checkout>/scripts/rc-restore.sh <session>` when it is.
//! Departures kept (#12290): an RC restore that fails or cannot run exits 1
//! (the script exits 0); a `tmux` that cannot run is one `architect-start:
//! tmux cannot run` line on stderr, exit 1, before the poller or RC step;
//! a poller script that cannot run names itself in one `architect-start:`
//! line where bash prints its own error.
//! Test: `bootstrap_goldens_replay_against_the_port` (`start-*`),
//! `start_reads_the_poll_interval_from_the_config`,
//! `start_stops_before_anything_when_the_config_does_not_load`,
//! `start_follows_architect_session_and_tmux_socket`,
//! `start_fails_when_the_poller_does_not_start`, `start_fails_when_rc_restore_fails`,
//! `start_fails_when_tmux_cannot_run`.

use std::path::Path;

use super::{Deps, done, root, run_child, tmux};
use crate::architect_config;
use crate::questions::ExactTarget;
use crate::spec_drift::Outcome;

/// Runs one checkout script, its streams appended; `false` when it fails or cannot run.
fn script(
    root: &Path,
    name: &str,
    args: &[&str],
    d: &Deps<'_>,
    out: &mut String,
    err: &mut String,
) -> bool {
    let path = root.join("scripts").join(name);
    let mut argv = vec![path.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    match run_child(&argv, None, d.environ, None) {
        Ok(r) => {
            out.push_str(&r.stdout);
            err.push_str(&r.stderr);
            r.code == 0
        }
        Err(e) => {
            err.push_str(&format!("architect-start: {}: {}\n", argv[0], e.text));
            false
        }
    }
}

/// Why: the step behind `architect-start` and `init --start`.
/// What: see the module doc; the streams go to `out` / `err`; the answer is the exit code.
/// Test: `bootstrap_goldens_replay_against_the_port`.
pub(crate) fn report(
    root: &Path,
    rc: bool,
    d: &Deps<'_>,
    out: &mut String,
    err: &mut String,
) -> i32 {
    // #12433: the cadence from poll_interval_s; an unloadable config stops before anything starts.
    let interval = match architect_config::load(root, d.env) {
        Ok(c) => c.poll_interval_s,
        Err(e) => {
            err.push_str(&format!(
                "architect_config: {e}\nnot started: local/architect.json does not load (see above)\n"
            ));
            return 1;
        }
    };
    // #12433: the session is ARCHITECT_SESSION (empty means unset), and TMUX_SOCKET picks the server.
    let session = (d.env)("ARCHITECT_SESSION")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "tm-architect".to_owned());
    let socket = (d.env)("TMUX_SOCKET").filter(|s| !s.is_empty());
    // #12433: the probe target is exact (`=<session>`, #8443), built by ExactTarget.
    // #13643: a dotted ARCHITECT_SESSION probes as `=<session>:` (tmux 3.7).
    let target = ExactTarget::session(&session);
    let mut probe_args: Vec<&str> = Vec::new();
    if let Some(s) = socket.as_deref() {
        probe_args.extend(["-S", s]);
    }
    probe_args.extend(["has-session", "-t", target.as_target()]);
    // #12290: departure: a tmux that cannot run exits 1 before the poller and RC steps.
    let Some(probe) = tmux(d.environ, &probe_args) else {
        err.push_str("architect-start: tmux cannot run\n");
        return 1;
    };
    // #12433: no --interval (the poller reads poll_interval_s); a failed start stops here.
    if !script(root, "start-fleet-poll.sh", &[], d, out, err) {
        err.push_str("not started: start-fleet-poll.sh failed (see above)\n");
        return 1;
    }
    out.push_str(&format!("poll interval: {interval}s (poll_interval_s)\n"));
    let mut ok = true;
    if probe.code == 0 {
        out.push_str(&format!("running: {session}\n"));
        if rc {
            // #12290: departure: a failed RC restore exits 1 (the script exits 0).
            ok = script(root, "rc-restore.sh", &[session.as_str()], d, out, err);
        }
    } else {
        out.push_str(&format!("not running: {session}. Launch: tm sessions resume {session} (or tm fleet init), then re-run with --rc.\n"));
    }
    i32::from(!ok)
}

/// `architect-start.sh [--rc]`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let root = match root(d, "architect-start") {
        Ok(r) => r,
        Err(o) => return o,
    };
    let (mut out, mut err) = (String::new(), String::new());
    let rc = args.first().map(String::as_str) == Some("--rc");
    let code = report(root, rc, d, &mut out, &mut err);
    done(out, err, code)
}

/// `architect_config.py poll-interval|owner-name` as `trusty-architect-session
/// architect-config`: [`architect_config::cli::run`] at the checkout (#12433).
pub fn config(args: &[String], d: &Deps<'_>) -> Outcome {
    match root(d, "architect-config") {
        Ok(r) => architect_config::cli::run("architect-config", args, r, d.env),
        Err(o) => o,
    }
}
