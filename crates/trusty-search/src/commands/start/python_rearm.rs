//! The graceful python embedder's whole lifecycle in one task (#12582).
//!
//! Why: once the python sidecar's supervisor gave up (`max_restarts`), the
//! swap-back watchdog fell back to ort and nothing tried python again for the
//! rest of the daemon's run (#11964 root cause, 2026-12-02: python was killed
//! over its footprint limit, five respawns timed out, and the daemon stayed on
//! ort until a restart). The owner called that one-way fallback a bug (#4125).
//! What: [`drive_python_lifecycle`] bootstraps python, watches it with the
//! swap-back watchdog, and after every fallback to ort re-arms it through
//! `graceful_bootstrap::retry_in_background` with state `FellBackToOrt`, so
//! `/health` shows the last error and the next retry time. The backoff round
//! is kept across cycles, so a python that keeps dying is retried less often
//! (2, 5, 10, then every 30 minutes), never in a tight loop. ort serves the
//! whole time. One task owns all of it, and the daemon attaches that task to
//! the switchable's `BootstrapControl`, so shutdown stops the watch and any
//! re-arm attempt in flight.
//! Test: `rearm_returns_to_python_after_confirmed_death`,
//! `rearm_failure_stays_on_ort_with_the_error_and_backs_off` in
//! `start/tests_12582.rs`.

use std::sync::Arc;
use std::time::Duration;

use crate::service::embedder_supervisor::{BootstrapState, SwitchableEmbedder};
use crate::service::SearchAppState;

use super::graceful_bootstrap::{drive_bootstrap, retry_in_background, PythonBootstrap};
use super::swap_back_watchdog::{drive_swap_back_watchdog, SwapBackOps, SwapBackOutcome};

/// Bootstrap python, watch it, and re-arm it after every fallback to ort.
///
/// Why: see the module docs.
/// What: runs [`drive_bootstrap`]; on a swap to python, loops: watch with
/// [`drive_swap_back_watchdog`], and on [`SwapBackOutcome::FellBack`] retry
/// python with [`retry_in_background`] until it swaps back. Returns on a
/// permanent bootstrap failure, a shutdown, a backend some other path moved,
/// or a fallback whose ort build failed (the backend is then left as the
/// watchdog left it).
/// Test: `rearm_returns_to_python_after_confirmed_death`,
/// `rearm_failure_stays_on_ort_with_the_error_and_backs_off` in
/// `start/tests_12582.rs`.
pub(super) async fn drive_python_lifecycle(
    switchable: Arc<SwitchableEmbedder>,
    state: SearchAppState,
    ops: Arc<dyn PythonBootstrap>,
    swap_ops: Arc<dyn SwapBackOps>,
    retries: u32,
    poll_interval: Duration,
) {
    let Some(mut teardown) = drive_bootstrap(
        Arc::clone(&switchable),
        state.clone(),
        Arc::clone(&ops),
        retries,
    )
    .await
    else {
        return;
    };
    // #12582: one backoff for the daemon's run, not one per death.
    let mut round = 0usize;
    loop {
        let outcome = drive_swap_back_watchdog(
            Arc::clone(&switchable),
            state.clone(),
            teardown,
            Arc::clone(&swap_ops),
            poll_interval,
        )
        .await;
        if outcome != SwapBackOutcome::FellBack {
            return;
        }
        // #12582: the fallback is never permanent; re-arm python while ort serves.
        let rearmed = retry_in_background(
            &switchable,
            &state,
            &ops,
            BootstrapState::FellBackToOrt,
            &mut round,
        )
        .await;
        match rearmed {
            Some(next) => {
                tracing::info!("python/MPS sidecar re-armed after a fallback to ort");
                teardown = next;
            }
            None => return,
        }
    }
}
