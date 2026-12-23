//! The cutover switch and its rollback.
//!
//! Why: wake duty lives in `poll-supervise.sh` today. The spike must show one
//! command that moves it to the scheduler and one that moves it back, and must
//! never double-wake or leave the fleet with no poller. The Architect throws
//! the switch after reading the parity report; nothing here runs on its own.
//! What: the mode lives in `local/meta/cutover.json` (absent = `shadow`); the
//! scheduler reads it every tick, so the marker is what moves the poll job
//! between the shadow dry-run and the live `poll --once`. [`cutover`] refuses
//! unless the parity report meets [`Thresholds`] (or `force`), the same
//! verdict `parity` prints, per-step rows included (#12301 wire-3e), waits
//! until no Python `relay.sh` runs, stops the supervisor session through
//! [`Ops`], looks for a relay that outlived it, then writes the marker. A
//! relay that still runs after [`RELAY_WAIT`], or relays that cannot be read,
//! refuse the cutover: the supervisor runs and the marker is as before. If the
//! marker write fails it restarts the supervisor. Between the stop and the
//! next start of either sender, and in a rollback, it marks every factory cue
//! the Python poller may have typed without a record as used up (#12301); if
//! that cannot be done no poller is started. [`rollback`] writes the `shadow`
//! marker first (the scheduler starts no live cycle after it, and a running
//! one sends no further factory cue), takes `inbox/poll.lock` so that no
//! Rust cycle is running, then runs `scripts/start-fleet-poll.sh` through
//! [`Ops`]. If the lock stays held for `poll.timeout_s` plus
//! [`ROLLBACK_MARGIN`] (#13852) it starts nothing: neither it nor the scheduler
//! sends until the rollback is run again (#12301 finding 1). When that timeout
//! is not known it waits [`STRAY_WAIT`] at most and flips the mode only with
//! the lock already in hand, so a poller that runs goes on. Both are idempotent and each appends a line to
//! `inbox/cutover.log`; a failure after which no poller may run appends one
//! alert too (#13844). [`SystemOps`] is the real stop and
//! start; tests inject a fake and use temp directories.
//! Test: `cutover_refuses_below_the_parity_threshold`, `cutover_flips_to_live_after_stopping_the_supervisor`,
//! `cutover_is_idempotent_when_already_live`, `rollback_flips_to_shadow_then_starts_the_supervisor`,
//! `cutover_restores_the_supervisor_when_the_marker_cannot_be_written`,
//! `cutover_waits_for_a_running_relay_then_goes_live`,
//! `cutover_refuses_when_a_relay_outlasts_the_bound`,
//! `cutover_refuses_when_the_relays_cannot_be_read` (tests/sched_cutover_relay.rs),
//! `cutover_refuses_a_failing_step_row`,
//! `drill_cutover_force_then_rollback_restores_shadow_and_supervisor`,
//! `stop_args_target_the_session_exactly_13643`,
//! `rollback_waits_for_a_running_cycle_and_its_next_send_is_refused`,
//! `rollback_with_the_lock_held_stays_shadow_and_starts_nothing`,
//! `rollback_waits_out_a_cycle_of_the_configured_timeout` (tests/sched_rollback_wait_13852.rs),
//! `rollback_with_an_unknown_timeout_outwaits_a_forked_copy_of_the_lock`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::daemon::{load_initial, read_alive};
use super::fresh::meta_alert;
use super::relay_wait::{self, RELAY_QUIET, RELAY_WAIT};
use super::state::write_atomic;
use super::{Layout, SchedError};
use super::{parity, parity_step};
use crate::classify::alerts::{clean, iso};
use crate::clock::Clock;
use crate::error::RunError;
use crate::poller::steps::ledger_factory_live::{SendRecords, hold_unrecorded, read_records};
use crate::poller::{PollLock, append_alerts};
use crate::process::{RunFailure, run_bounded};
use crate::questions::ExactTarget;

/// Who owns the wake duty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The Python poller wakes; the scheduler only shadows it.
    Shadow,
    /// The scheduler wakes (`poll --once` per cycle).
    Live,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    mode: String,
    at: String,
}

/// The mode in `cutover.json`; absent is [`Mode::Shadow`].
///
/// # Errors
/// [`SchedError::Io`] / [`SchedError::Parse`] when the marker is unreadable or
/// names an unknown mode: the mode is never guessed.
pub fn read_mode(layout: &Layout) -> Result<Mode, SchedError> {
    let path = layout.cutover();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Mode::Shadow),
        Err(e) => return Err(SchedError::io(format!("read {}", path.display()), e)),
    };
    let parse = |detail: String| SchedError::Parse {
        what: path.display().to_string(),
        detail,
    };
    let m: Marker = serde_json::from_str(&text).map_err(|e| parse(e.to_string()))?;
    match m.mode.as_str() {
        "shadow" => Ok(Mode::Shadow),
        "live" => Ok(Mode::Live),
        other => Err(parse(format!("unknown mode {other:?}"))),
    }
}

fn write_mode(layout: &Layout, mode: &str, now: i64) -> Result<(), SchedError> {
    let marker = Marker {
        mode: mode.to_owned(),
        at: iso(now as f64),
    };
    let text =
        serde_json::to_string_pretty(&marker).map_err(|e| SchedError::Cutover(e.to_string()))?;
    write_atomic(&layout.cutover(), text.as_bytes())
}

fn log_line(layout: &Layout, now: i64, msg: &str) {
    let path = layout.cutover_log();
    let line = format!("{} {msg}\n", iso(now as f64));
    let wrote = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&path)
        })
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = wrote {
        tracing::error!(error = %e, "cutover.log not written");
    }
}

/// Why: no poller may run after these refusals, so a person must learn of
/// them from the alert log too (#12301).
/// What: logs `msg` in `cutover.log`, appends one `meta_miss` alert with
/// `alert` (its first 200 characters) and returns `msg` as the error. The
/// fingerprint is `<verb>-<epoch>-<pid>`, so a reader that de-duplicates
/// keeps every refusal (#13844). A write that fails is reported on stderr and
/// does not replace the error.
/// Test: `tests/sched_cutover_refusal_alert.rs`.
fn refuse(layout: &Layout, now: i64, verb: &str, alert: &str, msg: String) -> SchedError {
    log_line(layout, now, &format!("{verb}: {msg}"));
    let path = layout.alerts();
    let fingerprint = format!("{verb}-{now}-{}", std::process::id());
    let alert = meta_alert(now, &fingerprint, &clean(alert));
    let wrote = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| append_alerts(&path, &[alert]));
    if let Err(e) = wrote {
        tracing::error!(error = %e, "alert not written");
    }
    SchedError::Cutover(msg)
}

/// What a switch reads and does outside the scheduler's own files.
pub trait Ops {
    /// Stops the `tm-architect-poll` session (and so `poll-supervise.sh` and
    /// its poller) and returns once they have ended. Success when they were
    /// already stopped.
    ///
    /// # Errors
    /// A message when tmux could not be asked or refused, or the poller's end
    /// cannot be proved.
    fn stop_supervisor(&self) -> Result<String, String>;
    /// Runs `scripts/start-fleet-poll.sh` (idempotent).
    ///
    /// # Errors
    /// A message when the script could not run or exited non-zero.
    fn start_supervisor(&self) -> Result<String, String>;
    /// The pids of the `relay.sh` runs of the Python side, empty when none.
    ///
    /// # Errors
    /// A message when that cannot be told.
    fn running_relays(&self) -> Result<Vec<u32>, String>;
}

/// The real [`Ops`]: tmux and the start script.
#[derive(Debug, Clone)]
pub struct SystemOps {
    /// The Architect root.
    pub root: PathBuf,
    /// `TMUX_SOCKET`, passed as `-S`.
    pub socket: Option<String>,
    /// The supervisor's tmux session.
    pub session: String,
}

const OPS_TIMEOUT: Duration = Duration::from_secs(20);

/// What [`rollback`] waits on top of `poll.timeout_s`, after which the
/// scheduler kills a cycle: 2 s between SIGTERM and SIGKILL, one 5 s tick and
/// the 10 s a stopping daemon takes to collect its killed runs are 17 s; the
/// rest is for a loaded host. The daemon's stop wait adds nothing, as the
/// cycle's own timeout runs on during it.
// #13852: a fixed 150 s total gave up while a longer permitted cycle still ran.
pub const ROLLBACK_MARGIN: Duration = Duration::from_secs(30);
/// How long [`rollback`] waits for the lock when the timeout of a cycle is not
/// known. A process forked while a cycle held the lock has a copy of it until
/// its exec, some milliseconds, also when that cycle has ended (#13852).
const STRAY_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(100);

fn bounded(cmd: Command, what: &str) -> Result<(bool, String), String> {
    match run_bounded(cmd, OPS_TIMEOUT) {
        Ok(f) => Ok((
            f.status.success(),
            String::from_utf8_lossy(&[f.stdout, f.stderr].concat())
                .trim()
                .to_owned(),
        )),
        Err(RunFailure::Timeout) => Err(format!("{what} timed out")),
        Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => Err(format!("{what}: {e}")),
    }
}

impl SystemOps {
    /// The `tmux` argv that stops the supervisor session, and nothing else.
    ///
    /// Why: a hand-formatted `=<s>` reads `tm-x.y-poll` as pane `y-poll` of
    /// `tm-x` on tmux 3.7 (#13643). What: `[-S <socket>] kill-session -t
    /// <ExactTarget::session>`. Test: `stop_args_target_the_session_exactly_13643`.
    fn stop_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(s) = &self.socket {
            args.extend(["-S".to_owned(), s.clone()]);
        }
        // #13643: one exact-target spelling, shared with every other site.
        let target = ExactTarget::session(&self.session);
        args.extend(["kill-session", "-t", target.as_target()].map(str::to_owned));
        args
    }
}

impl Ops for SystemOps {
    fn stop_supervisor(&self) -> Result<String, String> {
        let mut cmd = Command::new("tmux");
        cmd.args(self.stop_args());
        // These texts are the alert too: what is known and the repair come first.
        let refused = |e: String| {
            format!(
                "the supervisor may still run, mode as before: run the cutover again once tmux \
                 answers; {e}"
            )
        };
        let (ok, text) = bounded(cmd, "tmux kill-session").map_err(refused)?;
        // A missing session is the stopped state: tmux says so on stderr.
        if ok || text.contains("can't find session") || text.contains("no server running") {
            // #12301: its send records are judged next, so it must be gone.
            relay_wait::wait_for_poller_exit(&self.root, OPS_TIMEOUT).map_err(|e| {
                format!(
                    "session {} is stopped, nothing restarts the poller, mode as before: run \
                     cutover or rollback again once it has ended; {e}",
                    self.session
                )
            })?;
            Ok(format!("stopped {}", self.session))
        } else {
            Err(refused(format!("tmux kill-session: {text}")))
        }
    }

    fn start_supervisor(&self) -> Result<String, String> {
        let mut cmd = Command::new("bash");
        cmd.arg(self.root.join("scripts/start-fleet-poll.sh"))
            .current_dir(&self.root);
        let (ok, text) = bounded(cmd, "start-fleet-poll.sh")?;
        if ok {
            Ok(text)
        } else {
            Err(format!("start-fleet-poll.sh failed: {text}"))
        }
    }

    fn running_relays(&self) -> Result<Vec<u32>, String> {
        relay_wait::running_relays()
    }
}

/// The parity a cutover needs.
#[derive(Debug, Clone, Copy)]
pub struct Thresholds {
    /// Look back this many seconds.
    pub since_s: i64,
    /// Joined cycles at least (120 is two hours at 60 s).
    pub min_cycles: u64,
    /// Matched share of compared items, percent.
    pub min_match_pct: f64,
    /// Skip the parity check (named loudly in the log).
    pub force: bool,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            since_s: 7200,
            min_cycles: 120,
            min_match_pct: 95.0,
            force: false,
        }
    }
}

/// Moves the wake duty to the scheduler.
///
/// # Errors
/// [`SchedError::Cutover`] when parity is below the thresholds, the
/// supervisor cannot be stopped, or a Python relay still runs after
/// [`RELAY_WAIT`] or cannot be ruled out, or the factory send records or the
/// store cannot be read (the mode and the supervisor are as before); the
/// records cannot be judged or written once the supervisor is stopped (the
/// mode is as before, the supervisor stays stopped); parity read errors as
/// [`parity::load`]. A refusal at or after the stop that starts no poller,
/// or whose restart of the supervisor fails, also appends one alert.
pub fn cutover(
    layout: &Layout,
    ops: &dyn Ops,
    th: &Thresholds,
    now: i64,
) -> Result<String, SchedError> {
    cutover_within(layout, ops, th, now, RELAY_WAIT)
}

/// [`cutover`] with the bound of each wait for running relays given.
///
/// # Errors
/// As [`cutover`].
pub fn cutover_within(
    layout: &Layout,
    ops: &dyn Ops,
    th: &Thresholds,
    now: i64,
    wait: Duration,
) -> Result<String, SchedError> {
    if read_mode(layout)? == Mode::Live {
        return Ok("already live: nothing to do".to_owned());
    }
    let how = if th.force {
        "FORCED, parity not checked".to_owned()
    } else {
        let rep = parity::load(layout, now - th.since_s)?;
        // See MB1595: the same verdict `parity` prints.
        if !rep.passes(th) {
            // #12301 wire-3e: the per-step rows are part of the verdict; name the failing ones.
            let failing = rep.steps.failing(th);
            let steps = if failing.is_empty() {
                String::new()
            } else {
                format!("; per-step rows failing: {}", failing.join(", "))
            };
            // #13660: a refusal names the steps the gate cannot see, as a pass does.
            let lists = parity_step::evidence_lists(&rep.steps, th);
            return Err(SchedError::Cutover(format!(
                "parity below the threshold ({} cycles of {} needed, alerts {:.1}% and wakes {:.1}% \
                 matched of {:.1}% needed{steps}; {lists}); pass --force to override",
                rep.cycles,
                th.min_cycles,
                rep.alert_pct(),
                rep.wake_pct(),
                th.min_match_pct
            )));
        }
        // #12301: a pass names the steps the gate cannot see on alert evidence.
        format!("parity ok; {}", parity_step::evidence_lists(&rep.steps, th))
    };
    let unchanged =
        |e: String| SchedError::Cutover(format!("{e}; nothing changed, run the cutover again"));
    // #12301: read before the stop, so what cannot be read stops nothing.
    let records = read_records(&layout.root)
        .map_err(|e| unchanged(format!("the factory cues cannot be judged: {e}")))?;
    // #12301 gap 7: do not cut off a cue that is being typed. A relay can
    // still start after the last look; `hold_cues` deals with its cue.
    relay_wait::wait_for_none(ops, wait, RELAY_QUIET).map_err(unchanged)?;
    let stopped = ops
        .stop_supervisor()
        .map_err(|e| refuse(layout, now, "cutover", &format!("cutover refused: {e}"), e))?;
    // Before either sender can run: the marker, and the restart below.
    let alert = "NO POLLER RUNS: cutover stopped it, then could not judge the factory cues. \
                 Repair (inbox/cutover.log), then run cutover or rollback again";
    let held = hold_cues(layout, now, "cutover", alert, Some(records))?;
    // A relay may outlive its poller, so the marker waits for that one too.
    let moved = relay_wait::wait_for_none(ops, wait, Duration::ZERO).and_then(|()| {
        write_mode(layout, "live", now).map_err(|e| format!("marker not written ({e})"))
    });
    if let Err(e) = moved {
        let refusal = |restart: &str| format!("{e}; supervisor restart: {restart}{held}");
        return Err(match ops.start_supervisor() {
            Ok(m) => SchedError::Cutover(refusal(&m)),
            // #13844: "known", as a start that timed out may have worked.
            Err(m) => {
                let alert = format!(
                    "NO POLLER IS KNOWN TO RUN: cutover stopped it, then refused, and the restart \
                     failed. Repair (inbox/cutover.log), then run rollback: {m}; {e}"
                );
                refuse(layout, now, "cutover", &alert, refusal(&m))
            }
        });
    }
    log_line(
        layout,
        now,
        &format!("cutover: wake duty moved to the scheduler ({how}); {stopped}"),
    );
    Ok(format!(
        "live: the scheduler now wakes ({how}); {stopped}{held}"
    ))
}

/// Why: whichever poller runs next must not type a cue again that the stopped
/// Python poller may have typed without a record (#12301).
/// What: [`hold_unrecorded`], with one log line when it held a cue. Returns
/// the text for the operator, empty when there is nothing to tell.
/// Test: `cutover_holds_a_cue_typed_without_a_record`,
/// `rollback_after_a_crashed_cutover_holds_the_cue`.
///
/// # Errors
/// The records cannot be judged or written; `alert` and the reason are then
/// one alert. The caller starts no poller: the Python one reads unreadable
/// records as none and types every due cue again.
fn hold_cues(
    layout: &Layout,
    now: i64,
    verb: &str,
    alert: &str,
    records: Option<SendRecords>,
) -> Result<String, SchedError> {
    let held = hold_unrecorded(&layout.root, records).map_err(|e| {
        let msg = format!(
            "the factory cues cannot be judged: {e}; the mode is shadow and no poller was \
             started, because it could type a cue twice; unless a Python poller is still up, \
             nothing wakes the fleet until this is repaired and the cutover or the rollback is \
             run again"
        );
        refuse(layout, now, verb, &format!("{alert}: {e}"), msg)
    })?;
    if held.is_empty() {
        return Ok(String::new());
    }
    let msg = format!(
        "factory cue of {} may have been typed without a record: it is not sent again for this \
         due time; look at the input box of the pane",
        held.join(", ")
    );
    log_line(layout, now, &format!("{verb}: {msg}"));
    Ok(format!("; {msg}"))
}

/// Moves the wake duty back to `poll-supervise.sh`.
///
/// # Errors
/// [`SchedError::Cutover`] when a Rust cycle still holds the poll lock after
/// the wait of [`cycle_bound`], the lock cannot be taken, or the supervisor
/// cannot be started, or the factory send records cannot be judged (the mode is
/// already `shadow`, so the scheduler is not waking either); or when that wait
/// is not known and the lock is not free within 2 s (the mode is as before). Each of these
/// appends one alert.
pub fn rollback(
    layout: &Layout,
    ops: &dyn Ops,
    now: i64,
    config: &Path,
    clock: &dyn Clock,
) -> Result<String, SchedError> {
    let unknown = match cycle_bound(layout, config) {
        Ok(wait) => return rollback_within(layout, ops, now, wait, clock),
        Err(e) => format!("the timeout of a running cycle is not known: {e}"),
    };
    // #13852: without a bound the wait could end too early, with no poller
    // left. So the mode flips only once no cycle can be running; until then a
    // poller that holds the lock goes on.
    let _lock = lock_within(layout, STRAY_WAIT, clock).map_err(|e| {
        let msg = format!(
            "{unknown}; the poll lock is not free ({e}): the mode is as before and no poller was \
             started; repair the config, or wait for the cycle to end, and run the rollback again"
        );
        let alert = format!(
            "rollback refused, mode as before, no poller started: the cycle timeout is unknown and \
             the poll lock not free. Repair (inbox/cutover.log), run rollback again: {unknown}"
        );
        refuse(layout, now, "rollback", &alert, msg)
    })?;
    tracing::error!("rollback: {unknown}; no cycle runs, so it goes on");
    log_line(
        layout,
        now,
        &format!("rollback: {unknown}; no cycle runs, so it goes on"),
    );
    write_mode(layout, "shadow", now)?;
    let done = start_python(layout, ops, now)?;
    Ok(format!("{done}; {unknown}"))
}

/// Why: a rollback that gives up while a permitted cycle still runs leaves no
/// poller (#13852).
/// What: `poll.timeout_s` of `config` plus [`ROLLBACK_MARGIN`].
/// Test: `rollback_waits_out_a_cycle_of_the_configured_timeout`,
/// `rollback_with_an_unknown_timeout_never_stops_a_running_poller`.
///
/// # Errors
/// `config` cannot be read or is not valid, or the scheduler's last liveness
/// record names another config: its cycles then have another timeout.
fn cycle_bound(layout: &Layout, config: &Path) -> Result<Duration, SchedError> {
    let (reg, sha) = load_initial(config)?;
    if read_alive(layout).is_some_and(|a| a.config_sha != sha) {
        return Err(SchedError::Cutover(format!(
            "the scheduler last ran with another config than {}",
            config.display()
        )));
    }
    Ok(Duration::from_secs(reg.poll.timeout_s).saturating_add(ROLLBACK_MARGIN))
}

/// The poll lock within `wait`: held, no Rust cycle is running.
fn lock_within(layout: &Layout, wait: Duration, clock: &dyn Clock) -> Result<PollLock, RunError> {
    let path = layout.poll_lock();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|source| RunError::Io {
            what: format!("create {}", dir.display()),
            source,
        })?;
    }
    // The time slept, not the wall clock: a clock step must not end the wait.
    let mut waited = Duration::ZERO;
    loop {
        match PollLock::acquire(&path) {
            Err(RunError::AlreadyRunning { .. }) if waited < wait => {
                clock.sleep(LOCK_RETRY);
                waited += LOCK_RETRY;
            }
            done => return done,
        }
    }
}

/// [`rollback`] with the wait for the poll lock given.
///
/// # Errors
/// As [`rollback`].
pub fn rollback_within(
    layout: &Layout,
    ops: &dyn Ops,
    now: i64,
    wait: Duration,
    clock: &dyn Clock,
) -> Result<String, SchedError> {
    write_mode(layout, "shadow", now)?;
    // #12301 finding 1: two pollers with relay.sh between them can type one
    // cue twice, so Python starts only while no Rust cycle can be running.
    // The lock is held over the start; later cycles read the shadow marker.
    let _lock = lock_within(layout, wait, clock).map_err(|e| {
        let msg = format!(
            "mode is shadow, supervisor not started: no poll lock within {} s ({e}); unless a \
             Python poller is still up or the lock's holder polls, nothing wakes the fleet until \
             the rollback is run again",
            wait.as_secs()
        );
        // #13844: `serve` holds the lock for its whole life, so the holder may poll.
        let alert = format!(
            "NO POLLER RUNS unless the Python one or the poll lock's holder does: rollback got no \
             lock, started none. Repair (inbox/cutover.log), run rollback again: {e}"
        );
        refuse(layout, now, "rollback", &alert, msg)
    })?;
    start_python(layout, ops, now)
}

/// The end of a rollback: the cues are judged, then the supervisor starts. The
/// caller holds the poll lock and has written the `shadow` marker.
fn start_python(layout: &Layout, ops: &dyn Ops, now: i64) -> Result<String, SchedError> {
    // A cutover that died after its stop left a cue unjudged.
    // The Python poller may be up: a rollback does not look for it.
    let alert = "NO POLLER RUNS unless the Python one was still up: rollback could not judge the \
                 factory cues, started none. Repair (inbox/cutover.log), run rollback again";
    let held = hold_cues(layout, now, "rollback", alert, None)?;
    let started = ops.start_supervisor().map_err(|e| {
        // #13844: "known", as the Python poller may be up or a timed-out start have worked.
        let alert = format!(
            "NO POLLER IS KNOWN TO RUN: mode is shadow and the start script of the rollback \
             failed. Repair (inbox/cutover.log), then run rollback again: {e}"
        );
        let msg = format!("mode is shadow but the supervisor did not start: {e}");
        refuse(layout, now, "rollback", &alert, msg)
    })?;
    log_line(
        layout,
        now,
        &format!("rollback: wake duty back on poll-supervise.sh; {started}"),
    );
    Ok(format!(
        "shadow: poll-supervise.sh owns the wake duty; {started}{held}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #13643: a dotted `<ARCHITECT_SESSION>-poll` is killed as `=<s>:`, so
    /// tmux 3.7 does not read it as a pane of a shorter session; an ordinary
    /// name keeps the exact `=<s>`.
    #[test]
    fn stop_args_target_the_session_exactly_13643() {
        let ops = |session: &str, socket: Option<&str>| SystemOps {
            root: PathBuf::from("/arch"),
            socket: socket.map(str::to_owned),
            session: session.to_owned(),
        };
        assert_eq!(
            ops("tm-x.y-poll", Some("/tmp/s")).stop_args(),
            ["-S", "/tmp/s", "kill-session", "-t", "=tm-x.y-poll:"]
        );
        assert_eq!(
            ops("tm-architect-poll", None).stop_args(),
            ["kill-session", "-t", "=tm-architect-poll"]
        );
    }
}
