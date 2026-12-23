//! Delivery timing for the queue: the wall clock, `not_before`, the ack
//! deadline, capped backoff with jitter, and the timer's sleep (epic #13150
//! phase P1b, plan v3.1 section B).
//!
//! Why: a scheduled message must not be sent before its time, an unacked
//! send must be retried on a bounded schedule, and a message nobody accepts
//! must stop being sent. Every number here is a constant, not configuration
//! (plan v3.1 P1b "Adds").
//! What: [`Clock`] gives UTC epoch milliseconds from `SystemTime`; monotonic
//! time is never used for a due time, because on macOS it stops during system
//! sleep. [`check_not_before`] refuses a time beyond [`MAX_HORIZON_SECS`].
//! [`next_due_ms`] gives the time a sent message becomes sendable again:
//! the ack deadline, plus a capped exponential backoff with jitter unless the
//! send was the last one allowed. [`timer_sleep`] caps the timer's sleep at
//! [`MAX_TIMER_SLEEP`], so a sleep, wake or clock step is noticed within it.
//! Test: `super::retry_tests::seeded_jitter_delays_stay_under_the_cap`,
//! `super::retry_tests::a_horizon_over_400_days_is_refused`,
//! `super::retry_tests::a_simulated_sleep_delivers_once`.

use std::time::Duration;

use sha2::{Digest, Sha256};

/// How long a sent message waits for its ack before the send counts as
/// failed.
pub(crate) const ACK_TIMEOUT_MS: i64 = 30_000;
/// The first retry's delay after a failed send.
pub(crate) const BACKOFF_BASE_MS: i64 = 5_000;
/// The longest delay between a failed send and the next one.
pub(crate) const BACKOFF_CAP_MS: i64 = 300_000;
/// Jitter takes up to this share, in percent, off a delay; never adds to it.
pub(crate) const JITTER_PERCENT: i64 = 20;
/// Sends without an ack before a message is dead-lettered.
pub(crate) const MAX_ATTEMPTS: u32 = 5;
/// The timer's longest sleep between two wall-clock checks.
pub(crate) const MAX_TIMER_SLEEP: Duration = Duration::from_secs(30);
/// The furthest ahead a `not_before_unix` may be: 400 days.
pub(crate) const MAX_HORIZON_SECS: i64 = 400 * 86_400;
/// How long an acked message's receipt is kept for dedup: seven days.
pub(crate) const DELIVERED_RETENTION_MS: i64 = 7 * 86_400 * 1_000;

/// The daemon's wall clock, in UTC epoch milliseconds.
pub(crate) trait Clock: Send + Sync + 'static {
    /// Now.
    fn now_ms(&self) -> i64;
}

/// [`Clock`] over `SystemTime`.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// Why a `not_before_unix` was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum NotBeforeError {
    /// More than [`MAX_HORIZON_SECS`] ahead of the daemon's clock.
    #[error(
        "not_before_unix {at} is more than {MAX_HORIZON_SECS} s (400 days) ahead of the daemon's clock"
    )]
    BeyondHorizon {
        /// The requested time.
        at: i64,
    },
    /// Not a time this daemon can hold in milliseconds.
    #[error("not_before_unix {at} is out of range")]
    OutOfRange {
        /// The requested time.
        at: i64,
    },
}

/// Refuse a `not_before_unix` beyond the horizon or out of range; a past
/// time is accepted and is due at once.
///
/// # Errors
///
/// [`NotBeforeError`] naming the time.
pub(crate) fn check_not_before(
    not_before_unix: Option<i64>,
    now_ms: i64,
) -> Result<(), NotBeforeError> {
    let Some(at) = not_before_unix else {
        return Ok(());
    };
    if at.checked_mul(1_000).is_none() {
        return Err(NotBeforeError::OutOfRange { at });
    }
    // #13150 P1b: plan v3.1 B "Horizon".
    if at > now_ms.div_euclid(1_000).saturating_add(MAX_HORIZON_SECS) {
        return Err(NotBeforeError::BeyondHorizon { at });
    }
    Ok(())
}

/// A new message's first due time: its `not_before`, or now.
pub(crate) fn first_due_ms(not_before_unix: Option<i64>, now_ms: i64) -> i64 {
    not_before_unix.map_or(now_ms, |at| at.saturating_mul(1_000))
}

/// A per-send jitter seed from the message's identity and send number, so a
/// retry's delay is reproducible and two messages do not retry in step.
pub(crate) fn jitter_seed(recipient: &str, message_id: &str, attempt: u32) -> u64 {
    let mut hash = Sha256::new();
    hash.update(recipient.as_bytes());
    hash.update([0]);
    hash.update(message_id.as_bytes());
    hash.update([0]);
    hash.update(attempt.to_be_bytes());
    let bytes: [u8; 32] = hash.finalize().into();
    let mut first = [0u8; 8];
    first.copy_from_slice(&bytes[..8]);
    u64::from_be_bytes(first)
}

/// The delay after failed send number `failed` (1 is the first): the base
/// doubled per failure, capped at [`BACKOFF_CAP_MS`], less up to
/// [`JITTER_PERCENT`] chosen by `seed`.
///
/// Postcondition: `(100 - JITTER_PERCENT)% of the capped delay <= result <=
/// BACKOFF_CAP_MS`.
pub(crate) fn backoff_ms(failed: u32, seed: u64) -> i64 {
    let doublings = failed.saturating_sub(1).min(32);
    let full = BACKOFF_BASE_MS
        .saturating_mul(1_i64 << doublings)
        .min(BACKOFF_CAP_MS);
    let span = full * JITTER_PERCENT / 100;
    let cut = seed % (span.unsigned_abs() + 1);
    let delay = full - i64::try_from(cut).unwrap_or(span);
    debug_assert!(delay <= BACKOFF_CAP_MS && delay >= full - span);
    delay
}

/// When a message sent at `now_ms` as send number `attempt` becomes
/// sendable again, if its ack does not arrive: the ack deadline, plus the
/// backoff unless `attempt` was the last send allowed, in which case the
/// deadline is when it is dead-lettered.
pub(crate) fn next_due_ms(now_ms: i64, attempt: u32, seed: u64) -> i64 {
    let deadline = now_ms.saturating_add(ACK_TIMEOUT_MS);
    if attempt >= MAX_ATTEMPTS {
        return deadline;
    }
    deadline.saturating_add(backoff_ms(attempt, seed))
}

/// How long the timer sleeps at `now_ms` when the next due time after now
/// is `next_due_ms`: until it, at least 1 ms, at most [`MAX_TIMER_SLEEP`].
pub(crate) fn timer_sleep(now_ms: i64, next_due_ms: Option<i64>) -> Duration {
    let Some(due) = next_due_ms else {
        return MAX_TIMER_SLEEP;
    };
    let wait = u64::try_from(due.saturating_sub(now_ms))
        .unwrap_or(0)
        .max(1);
    Duration::from_millis(wait).min(MAX_TIMER_SLEEP)
}
