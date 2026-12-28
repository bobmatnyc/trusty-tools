//! The one outstanding rescan retry of an index (#7396, #14284).
//!
//! Why: split from `watch_rescan`, which holds the pass itself, to keep both
//! files under the line cap.
//! What: [`rescan_follow_up`] decides whether a pass owes a retry.
//! [`RescanRetry`] is shared by an index's watch loops, and [`RescanGate`] is
//! one loop's handle on it.
//! Test: `crate::service::watch_rescan::watch_rescan_tests::watch_rescan_14284_tests`.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;

use crate::service::indexed_files::IndexedFiles;
use crate::service::watch_rescan::{retry_backoff, RescanError, RescanStats};
use crate::service::watcher::WatchEvent;

/// What the watch loop owes after a reconcile pass finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RescanFollowUp {
    /// Every walked file is reconciled or given up (#14513). Clear the
    /// consecutive-failure count.
    InSync,
    /// The tree is still not in sync. Schedule a retry as this attempt number.
    Retry {
        /// 1-based consecutive-failure count, which drives [`retry_backoff`].
        attempt: u32,
    },
}

/// Map a finished reconcile pass to the watch loop's next step.
///
/// Why: a pass falls short in two ways — it returns [`RescanError`], or it
/// returns `Ok` having skipped files it could not read — and the loop answered
/// them differently. The partial case reset the failure count and scheduled
/// nothing, so a transiently unreadable file was reindexed only if some later
/// event happened to touch it. That is the same silent staleness a dropped
/// `Flag::Rescan` produces, reached through this module's own error handling
/// instead of through the lost events, so it gets the same answer: re-arm.
///
/// What: returns [`RescanFollowUp::InSync`] only for an `Ok` whose
/// [`RescanStats::is_complete`] holds; every other outcome is a retry at
/// `consecutive_failures + 1`. Keeping the decision here rather than in the
/// loop's match arms is what makes it one decision instead of three.
///
/// #14513: a file given up does not count against `is_complete`, so it
/// re-walks the tree a bounded number of times. Every other shortfall is still
/// retried for good: the alternative is a daemon that believes an index is in
/// sync when it is not.
///
/// Test: `rescan_follow_up_clears_the_counter_only_when_the_tree_is_in_sync`,
/// `rescan_partial_pass_schedules_a_retry_that_fires`,
/// `an_unproven_deletion_is_retried_beside_an_unreadable_file`.
pub(crate) fn rescan_follow_up(
    outcome: Result<&RescanStats, &RescanError>,
    consecutive_failures: u32,
) -> RescanFollowUp {
    if matches!(outcome, Ok(stats) if stats.is_complete()) {
        RescanFollowUp::InSync
    } else {
        RescanFollowUp::Retry {
            attempt: consecutive_failures.saturating_add(1),
        }
    }
}

/// The one retry an index has outstanding, shared by its watch loops (#14284).
///
/// Why: every pass covers every root of the index, so one timer serves them
/// all. A timer per failed pass, each re-arming itself, never went away.
/// What: the live loops' channels, and what is outstanding. The timer sends to
/// the first loop still running when it fires, so stopping one root's watch
/// loses no retry. In memory only; [`IndexedFiles`] carries it, because that
/// is what the loops of one index already share.
/// Test: `one_retry_timer_serves_every_root_watch_of_an_index`.
#[derive(Default)]
pub(crate) struct RescanRetry(std::sync::Mutex<RetryState>);

#[derive(Default)]
struct RetryState {
    loops: Vec<UnboundedSender<WatchEvent>>,
    /// Raised whenever `outstanding` is replaced, so a timer that lost the
    /// race with its own abort does not fire.
    serial: u64,
    outstanding: Outstanding,
}

#[derive(Default)]
enum Outstanding {
    #[default]
    Nothing,
    /// The one timer that is running.
    Timer(tokio::task::AbortHandle),
    /// The timer fired: its `Rescan` waits in this loop's channel.
    Queued(UnboundedSender<WatchEvent>),
}

impl RescanRetry {
    fn lock(&self) -> std::sync::MutexGuard<'_, RetryState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue the `Rescan` timer `serial` was started for, unless replaced.
    fn fire(&self, serial: u64) {
        let mut state = self.lock();
        if state.serial != serial {
            return;
        }
        state.loops.retain(|tx| !tx.is_closed());
        let live = state
            .loops
            .iter()
            .find(|tx| tx.send(WatchEvent::Rescan).is_ok());
        let queued = live.cloned().map(Outstanding::Queued);
        state.outstanding = queued.unwrap_or_default();
    }
}

impl RetryState {
    /// Stop the running timer, if any, and forget what is outstanding.
    fn clear(&mut self) {
        if let Outstanding::Timer(timer) = std::mem::take(&mut self.outstanding) {
            timer.abort();
        }
        self.serial += 1;
    }

    /// Replace whatever is outstanding with one timer for `attempt`.
    fn arm(&mut self, retry: &Arc<RescanRetry>, attempt: u32) {
        self.clear();
        let (retry, serial, delay) = (Arc::clone(retry), self.serial, retry_backoff(attempt));
        let timer = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            retry.fire(serial);
        });
        self.outstanding = Outstanding::Timer(timer.abort_handle());
    }
}

/// One watch loop's handle on its index's [`RescanRetry`].
///
/// Why (#7396): the undecidable-admission path in
/// [`crate::service::index_admission::apply_modified`] asks for a rescan once
/// per delivered event, and a broken mount or a directory the daemon lost
/// access to answers every event in a batch that way. Arming a timer per event
/// would put N detached timers and N full-tree reconciles on one watch task for
/// one cause — and a full-tree reconcile is the most expensive thing this
/// module does.
/// What: at most one timer runs per index (#14284). The loop calls
/// [`Self::disarm`] as it takes a [`WatchEvent::Rescan`] off its channel, so a
/// defer raised while a pass is running can still arm the next one.
/// Test: `crate::service::index_admission::tests::three_undecidable_events_schedule_exactly_one_rescan`,
/// `repeated_failed_rescans_leave_exactly_one_retry_timer`.
pub(crate) struct RescanGate {
    retry: Arc<RescanRetry>,
    tx: UnboundedSender<WatchEvent>,
}

impl RescanGate {
    /// A gate with a retry of its own, for one channel.
    pub(crate) fn new(tx: UnboundedSender<WatchEvent>) -> Self {
        Self::for_index(tx, &IndexedFiles::new())
    }

    /// The gate of one watch loop, on the retry of the index `files` tracks.
    ///
    /// Test: `one_retry_timer_serves_every_root_watch_of_an_index`.
    pub(crate) fn for_index(tx: UnboundedSender<WatchEvent>, files: &IndexedFiles) -> Self {
        let retry = Arc::clone(files.rescan_retry());
        let mut state = retry.lock();
        state.loops.retain(|tx| !tx.is_closed());
        state.loops.push(tx.clone());
        drop(state);
        Self { retry, tx }
    }

    /// Arm the retry a [`crate::service::watch_rescan::RescanFollowUp::Retry`] decision ordered.
    ///
    /// Why: `attempt` is the consecutive-failure count that drives
    /// [`retry_backoff`], and a failed pass must always be re-armed, so this
    /// caller is never suppressed.
    /// What: replaces the index's running timer, so defers raised before it
    /// fires fold into it and a second timer never exists (#14284).
    pub(crate) fn arm_retry(&self, attempt: u32) {
        self.retry.lock().arm(&self.retry, attempt);
    }

    /// Ask for a rescan on behalf of an admission the filesystem could not decide.
    ///
    /// What: arms at the base delay only when nothing is outstanding, and
    /// reports whether this call was the one that armed it. A deferred save is
    /// a fresh request rather than a consecutive failure, so the attempt number
    /// stays 1; the backoff counter belongs to the reconcile arm that owns it.
    /// A `Rescan` queued to a loop that has stopped is not outstanding.
    pub(crate) fn request(&self) -> bool {
        let mut state = self.retry.lock();
        let covered = match &state.outstanding {
            Outstanding::Nothing => false,
            Outstanding::Timer(_) => true,
            Outstanding::Queued(tx) => !tx.is_closed(),
        };
        if !covered {
            state.arm(&self.retry, 1);
        }
        !covered
    }

    /// Drop what is outstanding: the pass now starting discharges it, whoever
    /// armed it. Called as a `Rescan` leaves the channel.
    pub(crate) fn disarm(&self) {
        self.retry.lock().clear();
    }
}

impl Drop for RescanGate {
    /// Hand a retry this loop may owe to another loop of the index (#14284).
    ///
    /// Why: a loop stopped with a `Rescan` queued, or inside its pass, takes
    /// the index's only retry with it.
    /// What: with no timer running, no `Rescan` queued elsewhere and another
    /// loop alive, arms one. The cost is one extra pass when a root's watch
    /// stops with nothing owed.
    /// Test: `one_retry_timer_serves_every_root_watch_of_an_index`.
    fn drop(&mut self) {
        let other =
            |tx: &UnboundedSender<WatchEvent>| !tx.is_closed() && !tx.same_channel(&self.tx);
        let mut state = self.retry.lock();
        let covered = match &state.outstanding {
            Outstanding::Nothing => false,
            Outstanding::Timer(_) => true,
            Outstanding::Queued(tx) => other(tx),
        };
        let handover = !covered && state.loops.iter().any(other);
        // A runtime that has gone has no loop left to serve.
        if handover && tokio::runtime::Handle::try_current().is_ok() {
            state.arm(&self.retry, 1);
        }
    }
}
