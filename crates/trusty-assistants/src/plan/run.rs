//! `ta plan run`: the portable plan runner (#12836).
//!
//! Why: a plan must fire while nobody runs `ta plan tick` by hand. One
//! long-lived process is the runner on macOS (a launchd agent, see
//! [`super::agent`]) and in a container (the process itself).
//! What: [`run_loop`] ticks every instance home, then sleeps until the
//! earliest next run, but never longer than [`RESCAN`], so a plan another
//! process adds is seen within that bound (Architect: a bounded re-read of
//! the plan file, no file watcher). It returns when `shutdown` completes;
//! the CLI wires SIGTERM and SIGINT to it and exits 0. It writes nothing
//! but the plan stores and the assistants' own files.
//! Test: `super::tests::run_tests` — the whole module; `tests/plan_cli.rs`
//! (`plan_run_exits_zero_on_sigterm`).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::store::{PlanState, PlanStore, RunState};
use super::tick::{Poster, TickReport, homes_under, tick_homes};

/// The longest the runner sleeps before re-reading the stores.
/// Test: `super::tests::run_tests::the_rescan_bound_is_under_a_minute`.
pub const RESCAN: Duration = Duration::from_secs(30);

/// The shortest sleep between passes, so a store that keeps failing cannot
/// spin the loop.
const MIN_WAIT: Duration = Duration::from_secs(1);

/// The earliest next run of an active plan under `root`, if any.
async fn earliest(root: &Path, durable: bool) -> Option<DateTime<Utc>> {
    let mut best: Option<DateTime<Utc>> = None;
    for home in homes_under(root).ok()? {
        let Ok(fold) = PlanStore::for_home(&home).fold().await else {
            continue;
        };
        for t in fold
            .live()
            .filter(|p| p.state == PlanState::Active)
            .filter(|p| !durable || p.last_state != Some(RunState::Running))
            .filter_map(|p| p.next_run)
        {
            best = Some(best.map_or(t, |b| b.min(t)));
        }
    }
    best
}

/// How long to sleep at `now` before the next pass.
/// Test: `super::tests::run_tests::the_wait_is_bounded_by_the_rescan`.
pub fn wait_for(earliest: Option<DateTime<Utc>>, now: DateTime<Utc>, rescan: Duration) -> Duration {
    let until = earliest.map_or(rescan, |t| (t - now).to_std().unwrap_or(Duration::ZERO));
    until.clamp(MIN_WAIT.min(rescan), rescan)
}

/// Tick every home under `root` until `shutdown` completes.
///
/// What: each pass ticks with the wall clock, hands the report to
/// `report`, then sleeps [`wait_for`]. `shutdown` is polled during the pass
/// and the sleep; a pass it interrupts is dropped, and the slot it had
/// claimed stays `running` (retried, or settled failed when the next slot
/// fires).
/// Test: `super::tests::run_tests::run_picks_up_a_plan_added_by_another_writer`,
/// `super::tests::run_tests::shutdown_during_a_post_returns_at_once`.
pub async fn run_loop<S, R>(
    root: &Path,
    poster: &dyn Poster,
    rescan: Duration,
    shutdown: S,
    mut report: R,
) where
    S: Future<Output = ()>,
    R: FnMut(&TickReport),
{
    tokio::pin!(shutdown);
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
        let wait = wait_for(earliest(root, poster.durable()).await, Utc::now(), rescan);
        tokio::select! {
            () = &mut shutdown => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}
