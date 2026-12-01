//! `architect-start.sh [--rc]`: the shell part of the post-launch step (#12290 W3b-1).
//!
//! Why: the poller must run at 600 s and Remote Control must be on, or a
//! fresh install is half-deployed.
//! What: [`report`] runs `<checkout>/scripts/start-fleet-poll.sh --interval
//! 600` (which does nothing when the poller session exists), says whether
//! `tm-architect` is running, and with `--rc` runs `<checkout>/scripts/
//! rc-restore.sh tm-architect` when it is. #12290: a poller start or an RC
//! restore that fails or cannot run makes the command exit 1 after the rest
//! of its output (the script always exits 0). #12290: a `tmux` that cannot
//! run is one `architect-start: tmux cannot run` line on stderr, exit 1,
//! before the poller or RC step (the script says "not running" and exits 0).
//! Test: `bootstrap_goldens_replay_against_the_port` (`start-*`),
//! `start_fails_when_the_poller_does_not_start`, `start_fails_when_rc_restore_fails`,
//! `start_fails_when_tmux_cannot_run`.

use std::path::Path;

use super::{Deps, done, root, run_child, tmux};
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
    // #12290: departure: a tmux that cannot run exits 1 before the poller and RC steps.
    let Some(probe) = tmux(d.environ, &["has-session", "-t", "=tm-architect"]) else {
        err.push_str("architect-start: tmux cannot run\n");
        return 1;
    };
    let mut ok = script(
        root,
        "start-fleet-poll.sh",
        &["--interval", "600"],
        d,
        out,
        err,
    );
    if probe.code == 0 {
        out.push_str("running: tm-architect\n");
        if rc {
            ok &= script(root, "rc-restore.sh", &["tm-architect"], d, out, err);
        }
    } else {
        out.push_str("not running: tm-architect. Launch: tm sessions resume tm-architect (or tm fleet init), then re-run with --rc.\n");
    }
    // #12290: a failed poller start or RC restore exits 1 (the script exits 0).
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
