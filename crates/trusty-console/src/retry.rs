//! Retry pacing and log-level edges for repeating failures (#12849).
//!
//! Why: a service whose `console_metrics` call timed out was re-polled on a
//! fixed 15 s cadence and logged two WARN lines per attempt, so 120 of 200 log
//! lines were the same two warnings (#12849).
//! What: [`exponential_delay`] turns a consecutive-failure count into a capped
//! doubling delay; [`PollBackoff`] applies it to a poll loop and resets on
//! success; [`FailureEdge`] reports whether a failure starts a failing run or a
//! success ends one, so a caller logs WARN once, INFO on recovery, and DEBUG
//! for every repeat ([`warn_or_debug!`]).
//! Test: `poll_backoff_doubles_to_the_cap_and_resets_on_success_12849`,
//! `failure_edge_fires_once_per_run_12849`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Log at WARN when `$first` is true, else at DEBUG, with the same fields.
///
/// Why: one call site per log line keeps the WARN and DEBUG forms identical.
/// Test: via `failure_edge_fires_once_per_run_12849` callers.
macro_rules! warn_or_debug {
    ($first:expr, $($arg:tt)+) => {
        if $first {
            tracing::warn!($($arg)+)
        } else {
            tracing::debug!($($arg)+)
        }
    };
}
pub(crate) use warn_or_debug;

/// The delay before retry number `failures`: `base * 2^(failures-1)`, capped.
///
/// Test: `poll_backoff_doubles_to_the_cap_and_resets_on_success_12849`.
pub fn exponential_delay(failures: u32, base: Duration, cap: Duration) -> Duration {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let delay = crate::mcp_handle::compute_backoff_delay(failures, ms(base), ms(cap));
    Duration::from_millis(delay)
}

/// Pacing for one poll loop: the normal interval while healthy, exponential
/// backoff from that interval while failing.
///
/// Why: a fixed cadence re-sent a 30 s call to a service that had just timed
/// out, every 15 s, for as long as it stayed slow (#12849).
/// What: [`Self::after_failure`] counts the failure and returns
/// `interval * 2^(n-1)` capped at `cap`; [`Self::after_success`] clears the
/// count and returns `interval`. With the console's 15 s interval and 120 s
/// cap the schedule is 15, 30, 60, 120, 120 … s.
/// Test: `poll_backoff_doubles_to_the_cap_and_resets_on_success_12849`.
#[derive(Debug, Clone)]
pub struct PollBackoff {
    interval: Duration,
    cap: Duration,
    failures: u32,
}

impl PollBackoff {
    /// A loop polling every `interval`, backing off to at most `cap`.
    #[must_use]
    pub fn new(interval: Duration, cap: Duration) -> Self {
        Self {
            interval,
            cap: cap.max(interval),
            failures: 0,
        }
    }

    /// Record a failed poll and return the delay before the next one.
    pub fn after_failure(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        exponential_delay(self.failures, self.interval, self.cap)
    }

    /// Record a successful poll and return the normal interval.
    pub fn after_success(&mut self) -> Duration {
        self.failures = 0;
        self.interval
    }
}

/// Whether a repeating operation is currently in a failing run.
///
/// Why: "one WARN when it starts failing, one INFO when it recovers, DEBUG in
/// between" needs one bit of memory per operation (#12849).
/// What: an `AtomicBool`, so a handle shared by the poller and the routes can
/// update it without a lock. [`Self::fail`] is true only for the first failure
/// of a run; [`Self::recover`] is true only for the success that ends one.
/// Test: `failure_edge_fires_once_per_run_12849`.
#[derive(Debug, Default)]
pub struct FailureEdge {
    failing: AtomicBool,
}

impl FailureEdge {
    /// Mark a failure; true when it starts a failing run.
    pub fn fail(&self) -> bool {
        !self.failing.swap(true, Ordering::Relaxed)
    }

    /// Mark a success; true when it ends a failing run.
    pub fn recover(&self) -> bool {
        self.failing.swap(false, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: #12849 — failures must back off exponentially with a cap and the
    /// schedule must start over after a success.
    /// What: 15 s interval, 120 s cap: 15, 30, 60, 120, 120, then a success
    /// returns 15 and the next failure 15 again.
    /// Test: this test.
    #[test]
    fn poll_backoff_doubles_to_the_cap_and_resets_on_success_12849() {
        let s = Duration::from_secs;
        let mut pace = PollBackoff::new(s(15), s(120));
        let run: Vec<Duration> = (0..5).map(|_| pace.after_failure()).collect();
        assert_eq!(run, vec![s(15), s(30), s(60), s(120), s(120)]);
        assert_eq!(pace.after_success(), s(15));
        assert_eq!(pace.after_failure(), s(15), "a success resets the schedule");
    }

    /// Why: #12849 — repeated identical failures must not repeat the WARN.
    /// What: three failures fire once; two successes fire once; a new failure
    /// after the recovery fires again.
    /// Test: this test.
    #[test]
    fn failure_edge_fires_once_per_run_12849() {
        let edge = FailureEdge::default();
        assert!(!edge.recover(), "a healthy start has nothing to recover");
        assert_eq!(
            [edge.fail(), edge.fail(), edge.fail()],
            [true, false, false]
        );
        assert_eq!([edge.recover(), edge.recover()], [true, false]);
        assert!(edge.fail(), "a new run after recovery warns again");
    }
}
