//! Per-engine skip after a failure, held in process memory only.
//!
//! Why: from some networks an engine fails every request (Google CSE answers
//! this Mac only after the 3 s timeout), so without a skip every search pays
//! that engine's full timeout. #12413 (Architect ruling 07:43Z): in-process
//! state only, no file and no setting.
//! What: [`Skips`] maps an engine to the instant its skip ends: a timeout
//! skips it for `TIMEOUT_SUSPENSION` (60 s), a refusal for
//! `ENGINE_SUSPENSION` (600 s). The clock is a parameter, so tests need no
//! sleeps. `SearchOptions::skip_failed_engines` turns the whole mechanism off.
//! Test: `timeout_skips_60_s_then_retries`, `refusal_skips_600_s_then_retries`,
//! `a_new_failure_replaces_the_old_skip`.

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use crate::config::{ENGINE_SUSPENSION, TIMEOUT_SUSPENSION};

/// Why an engine is being skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The engine did not answer within `ENGINE_TIMEOUT`.
    Timeout,
    /// The engine refused us (403, 429, 202 or a CAPTCHA page).
    Refused,
}

impl Failure {
    fn pause(self) -> Duration {
        match self {
            Failure::Timeout => TIMEOUT_SUSPENSION,
            Failure::Refused => ENGINE_SUSPENSION,
        }
    }
}

/// The engines currently skipped, and until when.
#[derive(Debug, Default)]
pub(crate) struct Skips {
    until: Vec<(&'static str, Instant)>,
}

/// The process-wide skip table used by `search`.
pub(crate) static SKIPS: Mutex<Skips> = Mutex::new(Skips { until: Vec::new() });

impl Skips {
    /// How long `engine` is still skipped at `now`, or `None` to ask it.
    pub(crate) fn remaining(&self, engine: &str, now: Instant) -> Option<Duration> {
        let (_, until) = self.until.iter().find(|(name, _)| *name == engine)?;
        until
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }

    /// Starts (or restarts) `engine`'s skip at `now`.
    pub(crate) fn record(&mut self, engine: &'static str, failure: Failure, now: Instant) {
        self.until.retain(|(name, _)| *name != engine);
        self.until.push((engine, now + failure.pause()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn timeout_skips_60_s_then_retries() {
        let start = Instant::now();
        let mut skips = Skips::default();
        skips.record("yahoo", Failure::Timeout, start);
        assert_eq!(skips.remaining("yahoo", start), Some(60 * SECOND));
        assert_eq!(skips.remaining("yahoo", start + 59 * SECOND), Some(SECOND));
        assert_eq!(
            skips.remaining("yahoo", start + 60 * SECOND),
            None,
            "retried at expiry"
        );
        assert_eq!(
            skips.remaining("duckduckgo", start),
            None,
            "other engines unaffected"
        );
    }

    #[test]
    fn refusal_skips_600_s_then_retries() {
        let start = Instant::now();
        let mut skips = Skips::default();
        skips.record("duckduckgo", Failure::Refused, start);
        assert_eq!(skips.remaining("duckduckgo", start), Some(600 * SECOND));
        assert_eq!(
            skips.remaining("duckduckgo", start + 599 * SECOND),
            Some(SECOND)
        );
        assert_eq!(
            skips.remaining("duckduckgo", start + 600 * SECOND),
            None,
            "retried at expiry"
        );
    }

    #[test]
    fn a_new_failure_replaces_the_old_skip() {
        let start = Instant::now();
        let mut skips = Skips::default();
        skips.record("yahoo", Failure::Refused, start);
        skips.record("yahoo", Failure::Timeout, start + SECOND);
        assert_eq!(skips.remaining("yahoo", start + SECOND), Some(60 * SECOND));
    }
}
