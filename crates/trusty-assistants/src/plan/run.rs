//! `ta plan run`: the portable plan runner (#12836).
//!
//! Why: a plan must fire while nobody runs `ta plan tick` by hand. One
//! long-lived process is the runner on macOS (a launchd agent, see
//! [`super::agent`]) and in a container (the process itself).
//! What: [`run_loop`] ticks every instance home, then waits for the first
//! of: the next due plan, a plan-store change from [`super::watch`], the
//! safety check, or shutdown. #13293 (owner ruling Du6): a change wakes the
//! runner at once; the only periodic timer is [`SAFETY_CHECK`], one pass at
//! most every ten minutes in case a change event was missed. It returns
//! when `shutdown` completes; the CLI wires SIGTERM and SIGINT to it and
//! exits 0. It writes nothing but the plan stores and the assistants' own
//! files. #14729: [`run_loop_guarded`] asks a guard before
//! every pass and returns [`RunEnd::Refused`] when it refuses, so a host
//! whose role turns dev while the runner is up claims no further slot.
//! Test: `super::tests::run_tests` — the whole module; `tests/plan_runner.rs`
//! (`plan_run_exits_zero_on_sigterm`).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::time::Instant;

use super::store::{Plan, PlanState, PlanStore};
use super::tick::{Poster, TickReport, homes_under, tick_checks, tick_plans};
use super::watch::{EventSink, StoreEvents, StoreWatch, WATCH_FAILED};

/// The shortest sleep before a due plan, so a store that keeps failing
/// cannot spin the loop.
pub(super) const MIN_WAIT: Duration = Duration::from_secs(1);

/// The interval of the one periodic safety check.
///
/// Why (#13293, owner ruling Du6): a file watch can miss a change — a store
/// written into a directory before notify watches it, an inotify overflow,
/// a network mount, a dead watcher thread. One pass every ten minutes
/// bounds that miss, re-arms the watch (a dead one included), retries a claim a crash left
/// `running`, and bounds lateness after macOS system sleep (the monotonic
/// clock pauses in sleep).
/// What: ten minutes, counted from the last safety check, not from the last
/// pass, so frequent due plans cannot postpone a re-arm.
/// Test: `super::tests::run_tests::the_safety_check_is_at_least_ten_minutes`,
/// `super::tests::run_tests::a_missed_wake_is_caught_by_the_safety_check`.
pub const SAFETY_CHECK: Duration = Duration::from_secs(600);

/// The earliest wake time ([`Plan::wake_at`]) of an active plan under `root`, if any.
async fn earliest(root: &Path) -> Option<DateTime<Utc>> {
    let mut best: Option<DateTime<Utc>> = None;
    for home in homes_under(root).ok()? {
        let Ok(fold) = PlanStore::for_home(&home).fold().await else {
            continue;
        };
        for t in fold
            .live()
            .filter(|p| p.state == PlanState::Active)
            .filter_map(Plan::wake_at)
        {
            best = Some(best.map_or(t, |b| b.min(t)));
        }
    }
    best
}

/// How long to sleep at `now` before the plan due at `due`: never less than
/// [`MIN_WAIT`]. #13293: no rescan cap; [`SAFETY_CHECK`] is a separate timer.
/// Test: `super::tests::run_tests::a_due_plan_wait_is_floored_and_never_capped`.
pub fn wait_for(due: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    (due - now).to_std().unwrap_or(Duration::ZERO).max(MIN_WAIT)
}

/// Sleep until `deadline`; with none, never complete.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Arm `watch` on `sink`; a failure is handed to `report`. Whether it armed.
fn arm<W: StoreWatch>(
    watch: &mut W,
    sink: &EventSink,
    report: &mut impl FnMut(&TickReport),
) -> bool {
    match watch.arm(sink) {
        Ok(()) => true,
        Err(why) => {
            report(&fault_report(&why));
            false
        }
    }
}

/// The report for a watch fault or a failed arm.
fn fault_report(why: &str) -> TickReport {
    TickReport {
        errors: vec![format!(
            "{WATCH_FAILED}: {why}; re-arming it at the next safety check"
        )],
        ..TickReport::default()
    }
}

/// How a run loop ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// `shutdown` completed.
    Shutdown,
    /// The guard refused a pass; why. That pass and every later one did not run.
    Refused(String),
}

/// [`run_loop_guarded`] with a guard that never refuses.
/// Test: `super::tests::run_tests` — the whole module.
pub async fn run_loop<W, S, R>(
    root: &Path,
    poster: &dyn Poster,
    events: StoreEvents,
    watch: W,
    shutdown: S,
    report: R,
) -> RunEnd
where
    W: StoreWatch,
    S: Future<Output = ()>,
    R: FnMut(&TickReport),
{
    run_loop_guarded(root, poster, events, watch, shutdown, report, || None).await
}

/// Tick every home under `root` until `shutdown` completes, or until
/// `may_fire` refuses.
///
/// What: arms `watch` before the first pass, so no change between the arm
/// and the first fold is lost. Each pass ticks with the wall clock and hands
/// the report to `report`. It then waits for the next due plan, a store
/// change on `events`, the [`SAFETY_CHECK`] deadline, or shutdown, and runs
/// the next pass. A change during a pass leaves a permit, so it causes one
/// more pass. A fault from `events` is reported, disarms the watch and runs
/// one pass at once. Every safety check drops and re-arms the watch before
/// its pass, so a watch that died silently lasts one interval at most; a
/// failed arm is reported and retried on the next check. `shutdown` is
/// polled during the pass and the wait; a pass it interrupts is dropped, and
/// the slot it had claimed stays `running` (retried, or settled failed when
/// the next slot fires). #14492: a dropped pass is still reported, with what
/// it had done by then, so a run settled before the stop keeps its line.
/// #12800: the ordinary plans are reported before the
/// checks start, so a stop during a look loses no line of a settled run; the
/// checks give a second report only when they have something to say.
/// #14729: `may_fire` is asked at the top of every pass, before
/// any claim; `Some(why)` ends the loop with [`RunEnd::Refused`].
/// Test: `super::tests::run_tests::a_refusing_guard_ends_the_loop_before_any_claim`,
/// `a_role_set_to_dev_stops_a_running_prod_runner` (`tests/plan_run_processes.rs`), `super::tests::run_tests::run_picks_up_a_plan_added_by_another_writer`,
/// `super::tests::run_tests::only_the_safety_check_runs_without_a_change_or_a_due_plan`,
/// `super::tests::run_tests::a_watcher_error_runs_one_pass_and_rearms_at_the_safety_check`,
/// `super::tests::run_tests::a_failing_arm_is_retried_only_at_the_safety_check`,
/// `super::tests::run_tests::a_silently_dead_watch_is_rearmed_at_the_next_safety_check`,
/// `super::tests::run_tests::shutdown_during_a_post_returns_at_once`,
/// `super::tests::run_tests::a_stop_during_the_handoff_notices_keeps_the_line_of_a_settled_plan`,
/// `super::tests::run_tests::a_stop_during_a_later_post_keeps_the_line_of_a_settled_plan`,
/// `super::tests::check_tick_tests::a_stop_during_a_look_keeps_the_line_of_a_settled_plan`.
pub async fn run_loop_guarded<W, S, R, G>(
    root: &Path,
    poster: &dyn Poster,
    mut events: StoreEvents,
    mut watch: W,
    shutdown: S,
    mut report: R,
    mut may_fire: G,
) -> RunEnd
where
    W: StoreWatch,
    S: Future<Output = ()>,
    R: FnMut(&TickReport),
    G: FnMut() -> Option<String>,
{
    tokio::pin!(shutdown);
    let sink = events.sink();
    // #13293: armed before the first pass, never after it.
    let mut armed = arm(&mut watch, &sink, &mut report);
    // #13293 (Du6): the one periodic timer; only a safety check moves it.
    let mut safety_at = Instant::now() + SAFETY_CHECK;
    loop {
        // #14729: the role is read again before every pass.
        if let Some(why) = may_fire() {
            return RunEnd::Refused(why);
        }
        let homes = homes_under(root).unwrap_or_else(|e| {
            report(&TickReport {
                errors: vec![e.to_string()],
                ..TickReport::default()
            });
            Vec::new()
        });
        // #12836 critic fix 2: a signal mid-pass ends the loop at once; the
        // claim in flight is left `running` for the next runner to settle.
        // #14492: `pass` outlives the dropped tick, with every settled run.
        let mut pass = TickReport::default();
        let readable = tokio::select! {
            () = &mut shutdown => None,
            homes = tick_plans(&homes, poster, Utc::now(), &mut pass) => Some(homes),
        };
        // #12800: before the checks, which wait on a store and a mailbox.
        report(&pass);
        let Some(readable) = readable else {
            return RunEnd::Shutdown;
        };
        let checks = tokio::select! {
            () = &mut shutdown => return RunEnd::Shutdown,
            checks = tick_checks(&readable, poster, Utc::now()) => checks,
        };
        if !(checks.runs.is_empty() && checks.errors.is_empty()) {
            report(&checks);
        }
        let due = earliest(root)
            .await
            .map(|t| Instant::now() + wait_for(t, Utc::now()));
        let safety_check = tokio::select! {
            () = &mut shutdown => return RunEnd::Shutdown,
            () = sink.changed.notified() => false,
            () = until(due) => false,
            () = tokio::time::sleep_until(safety_at) => true,
            Some(why) = events.faults.recv(), if armed => {
                // #13293: one report per fault; a pass now reads what the
                // watch may have dropped.
                watch.disarm();
                armed = false;
                report(&fault_report(&why));
                false
            }
        };
        if safety_check {
            safety_at = Instant::now() + SAFETY_CHECK;
            // #13293: re-arm at every safety check, healthy or not, so a
            // watch that died without an event cannot outlive one interval.
            // Faults queued by the dropped watcher are the old watch's.
            watch.disarm();
            events.drain_faults();
            armed = arm(&mut watch, &sink, &mut report);
        }
    }
}
