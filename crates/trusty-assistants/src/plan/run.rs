//! `ta plan run`: the portable plan runner (#12836).
//!
//! Why: a plan must fire while nobody runs `ta plan tick` by hand. One
//! long-lived process is the runner on macOS (a launchd agent, see
//! [`super::agent`]) and in a container (the process itself).
//! What: [`run_loop`] ticks every instance home, then waits for the first
//! of: the next due plan, a plan-store change from [`super::watch`], or
//! shutdown. #13293: there is no periodic rescan; with no plan due and no
//! change, the runner does nothing until a store changes. A watch fault
//! re-arms the watch with a backoff and runs one catch-up pass. A new store
//! directory runs one more catch-up pass [`NEW_DIR_SETTLE`] after its wake.
//! It returns
//! when `shutdown` completes; the CLI wires SIGTERM and SIGINT to it and
//! exits 0. It writes nothing but the plan stores and the assistants' own
//! files.
//! Test: `super::tests::run_tests` — the whole module; `tests/plan_runner.rs`
//! (`plan_run_exits_zero_on_sigterm`).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::time::Instant;

use super::store::{PlanState, PlanStore};
use super::tick::{Poster, TickReport, homes_under, tick_homes};
use super::watch::{NEW_DIR_SETTLE, Rearm, StoreEvents, StoreWatch};

/// The shortest sleep before a due plan, so a store that keeps failing
/// cannot spin the loop; also the first re-arm backoff (#13293).
pub(super) const MIN_WAIT: Duration = Duration::from_secs(1);

/// The earliest next run of an active plan under `root`, if any.
async fn earliest(root: &Path) -> Option<DateTime<Utc>> {
    let mut best: Option<DateTime<Utc>> = None;
    for home in homes_under(root).ok()? {
        let Ok(fold) = PlanStore::for_home(&home).fold().await else {
            continue;
        };
        for t in fold
            .live()
            .filter(|p| p.state == PlanState::Active)
            .filter_map(|p| p.next_run)
        {
            best = Some(best.map_or(t, |b| b.min(t)));
        }
    }
    best
}

/// How long to sleep at `now` before the plan due at `due`: never less than
/// [`MIN_WAIT`], and (#13293) never capped.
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

/// Tick every home under `root` until `shutdown` completes.
///
/// What: arms `watch` before the first pass, so no change between the arm
/// and the first fold is lost. Each pass ticks with the wall clock and hands
/// the report to `report`. It then waits for the next due plan (no sleep at
/// all when none is due), a store change on `events`, or shutdown. A change
/// during a pass leaves a permit, so it causes one more pass. A fault from
/// `events` (or a failed arm) disarms the watch and is reported once; the
/// watch is re-armed after [`MIN_WAIT`], doubling on each failure, and one
/// catch-up pass follows the arm that works. A wake caused by a new store
/// directory schedules one catch-up pass [`NEW_DIR_SETTLE`] later; more new
/// directories before it runs add none. `shutdown` is polled during
/// the pass and the wait; a pass it interrupts is dropped, and the slot it
/// had claimed stays `running` (retried, or settled failed when the next
/// slot fires).
/// Test: `super::tests::run_tests::run_picks_up_a_plan_added_by_another_writer`,
/// `super::tests::run_tests::no_pass_runs_without_a_store_change_or_a_due_plan`,
/// `super::tests::run_tests::a_watcher_error_rearms_and_runs_one_catch_up_pass`,
/// `super::tests::run_tests::a_new_home_gets_one_delayed_catch_up_pass`,
/// `super::tests::run_tests::shutdown_during_a_post_returns_at_once`.
pub async fn run_loop<W, S, R>(
    root: &Path,
    poster: &dyn Poster,
    mut events: StoreEvents,
    mut watch: W,
    shutdown: S,
    mut report: R,
) where
    W: StoreWatch,
    S: Future<Output = ()>,
    R: FnMut(&TickReport),
{
    tokio::pin!(shutdown);
    let sink = events.sink();
    let mut rearm = Rearm::default();
    // #13293: the one pending new-directory catch-up pass, if any.
    let mut settle_at: Option<Instant> = None;
    // #13293: armed before the first pass, never after it.
    if let Err(why) = watch.arm(&sink) {
        report(&rearm.fault(&why));
    }
    loop {
        let homes = homes_under(root).unwrap_or_else(|e| {
            report(&TickReport {
                runs: Vec::new(),
                errors: vec![e.to_string()],
            });
            Vec::new()
        });
        // #12836 critic fix 2: a signal mid-pass ends the loop at once; the
        // claim in flight is left `running` for the next runner to settle.
        let pass = tokio::select! {
            () = &mut shutdown => return,
            pass = tick_homes(&homes, poster, Utc::now()) => pass,
        };
        report(&pass);
        // #13293: a sleep only when a plan is due; no rescan bound.
        let due = earliest(root)
            .await
            .map(|t| Instant::now() + wait_for(t, Utc::now()));
        loop {
            tokio::select! {
                () = &mut shutdown => return,
                () = sink.changed.notified() => {
                    // #13293: a plans.jsonl written before notify watches a
                    // new directory sends no event; one later pass reads it.
                    if sink.take_new_dir() && settle_at.is_none() {
                        settle_at = Some(Instant::now() + NEW_DIR_SETTLE);
                    }
                    break;
                }
                () = until(due) => break,
                () = until(settle_at) => {
                    settle_at = None;
                    break;
                }
                Some(why) = events.faults.recv(), if !rearm.faulted() => {
                    // #13293: one report per fault; the watch stays down
                    // until the re-arm below.
                    watch.disarm();
                    report(&rearm.fault(&why));
                }
                () = until(rearm.retry_at()) => {
                    // Faults queued by the dropped watcher are this fault's.
                    events.drain_faults();
                    match watch.arm(&sink) {
                        Ok(()) => {
                            rearm.armed();
                            break;
                        }
                        Err(why) => rearm.retry_failed(&why),
                    }
                }
            }
        }
    }
}
