//! The `poller` check: the poller that owns the wake duty is running.
//!
//! Why: after the cutover the Python `fleet-poll.py` is gone, so a check for
//! its process would fail for ever; before it, the Rust scheduler only
//! shadows. `local/meta/cutover.json` names which of the two is live
//! (Architect ruling on #12087).
//! What: with the marker absent or `shadow`, `check_poller(c)` as the script
//! has it: a `fleet-poll.py` process, and `poll-state.json` no older than
//! twice its `--interval`. With `live`, [`rust`]: a `trusty-architect-sched
//! daemon` process, a liveness file written within [`STALE_AFTER_S`] by a
//! daemon in `live` mode, and `poll-state.json` no older than two poll
//! intervals plus one cycle's time bound, both from `registry.json` (a cycle
//! may run up to that bound). A marker or registry that cannot be read is a
//! failure line.
//! Test: `the_python_poller_rule_holds_with_no_marker_or_a_shadow_marker`,
//! `a_live_marker_checks_the_rust_poller`,
//! `a_heartbeat_from_the_future_or_from_shadow_mode_is_a_failure`,
//! `a_disabled_poll_job_is_a_failure_line`,
//! `an_unreadable_cutover_marker_is_a_failure_line`.

use std::path::Path;

use super::child::run;
use super::{Cx, DEFAULT_INTERVAL, Verdict};
use crate::ilcron::Crash;
use crate::poller::pyfmt::py_int;
use crate::sched::cutover::{Mode, read_mode};
use crate::sched::daemon::{STALE_AFTER_S, read_alive};
use crate::sched::{Layout, Registry};
use crate::writers::os_class;

/// The scheduler's program name in the process list.
const SCHED: &str = "trusty-architect-sched";

/// `os.path.getmtime(path)`.
pub(super) fn mtime(path: &Path) -> std::io::Result<f64> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path)?;
    Ok(m.mtime() as f64 + 1e-9 * m.mtime_nsec() as f64)
}

/// `ps -axo command`, one process per line; its exit code is not read.
fn processes(cx: &Cx<'_>) -> Result<String, Crash> {
    run(cx, &cx.o.commands.ps, &[], None, cx.o.limits.child).map(|d| d.stdout)
}

pub(super) fn check(cx: &Cx<'_>) -> Verdict {
    let layout = Layout::new(cx.o.checkout, cx.o.checkout);
    match read_mode(&layout) {
        Err(e) => Ok(Some(format!("poller: cutover marker unreadable: {e}"))),
        Ok(Mode::Shadow) => python(cx),
        Ok(Mode::Live) => rust(cx, &layout),
    }
}

/// Seconds since the last cycle wrote its state, or the failure line.
fn cycle_age(cx: &Cx<'_>) -> Result<f64, String> {
    mtime(&cx.inbox.join("poll-state.json"))
        .map(|t| cx.now - t)
        .map_err(|e| format!("poller: poll-state.json unreadable ({})", os_class(&e)))
}

/// `check_poller(c)`: the Python poller.
fn python(cx: &Cx<'_>) -> Verdict {
    let ps = processes(cx)?;
    let Some(proc) = crate::pystr::splitlines(&ps)
        .into_iter()
        .find(|l| l.contains("fleet-poll.py") && !l.contains("--once") && !l.contains("grep"))
    else {
        return Ok(Some("poller: no fleet-poll.py process".to_owned()));
    };
    let mut words = proc.split_whitespace().skip_while(|w| *w != "--interval");
    let interval = words.nth(1).and_then(py_int).unwrap_or(DEFAULT_INTERVAL);
    Ok(match cycle_age(cx) {
        Err(line) => Some(line),
        Ok(age) if age > 2.0 * interval as f64 => Some(format!(
            "poller: last cycle {}s ago, over 2x the {interval}s interval",
            age as i64
        )),
        Ok(_) => None,
    })
}

/// The Rust poller: the scheduler daemon and its `poll --once` cycles.
fn rust(cx: &Cx<'_>, layout: &Layout) -> Verdict {
    let daemon = |l: &str| {
        let mut words = l.split_whitespace();
        let program = words.next().map(Path::new).and_then(Path::file_name);
        program.is_some_and(|p| p == SCHED) && words.any(|w| w == "daemon")
    };
    if !processes(cx)?.lines().any(daemon) {
        return Ok(Some(format!("poller: no {SCHED} daemon process")));
    }
    let Some(alive) = read_alive(layout) else {
        return Ok(Some("poller: sched.alive missing or unreadable".to_owned()));
    };
    // Read after the file: the checks before this one take longer than a beat,
    // so against the run's own start a healthy beat would lie in the future.
    let beat = cx.o.clock.now_unix() - alive.unix as f64;
    if beat < 0.0 {
        return Ok(Some(format!(
            "poller: the scheduler's last beat is {}s in the future",
            -beat as i64
        )));
    }
    if beat > STALE_AFTER_S as f64 {
        return Ok(Some(format!(
            "poller: the scheduler's last beat was {}s ago, over {STALE_AFTER_S}s",
            beat as i64
        )));
    }
    // A shadowing daemon wakes nobody.
    if alive.mode != "live" {
        return Ok(Some(format!(
            "poller: the scheduler runs in {:?} mode, and the cutover marker says live",
            alive.mode
        )));
    }
    let poll = match Registry::load(&layout.registry()) {
        Ok(r) => r.poll,
        Err(e) => return Ok(Some(format!("poller: registry.json unreadable: {e}"))),
    };
    if !poll.enabled {
        return Ok(Some(
            "poller: the poll job is disabled in registry.json".to_owned(),
        ));
    }
    let limit = poll
        .every_s
        .saturating_mul(2)
        .saturating_add(poll.timeout_s);
    Ok(match cycle_age(cx) {
        Err(line) => Some(line),
        Ok(age) if age > limit as f64 => Some(format!(
            "poller: last cycle {}s ago, over {limit}s (2x the {}s interval and one {}s cycle)",
            age as i64, poll.every_s, poll.timeout_s
        )),
        Ok(_) => None,
    })
}
