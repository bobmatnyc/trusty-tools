//! How many GitHub reads the cleanup sweep may spend, and on which entries
//! (#12409).
//!
//! Why: once the sweep authenticates, it asked `gh pr view` (one GraphQL call)
//! for every pending registry entry on every tick. The live registry holds
//! ~1850 pending entries, so a five-minute cadence spent ~22k calls an hour
//! against a 5000-point budget the PR watch and every agent session share.
//!
//! What: [`ReadBudget`] holds the sweep's cross-tick read state:
//! - a token bucket of [`READ_BURST`] reads refilled at one per
//!   [`READ_REFILL`] — at most 180 reads an hour plus one burst, whatever the
//!   tick cadence;
//! - per entry, the next time it may be read: an entry that read as not merged
//!   (or failed to read) waits [`MISS_BASE`], doubling per miss up to
//!   [`MISS_MAX`];
//! - least-recently-read-first ordering, so a capped tick never starves the
//!   tail of the registry;
//! - a rate-limit suspension that ends the tick and doubles up to
//!   [`RATE_LIMIT_MAX`];
//! - one log line per distinct read error per [`ERROR_LOG_WINDOW`].
//!
//! Test: the sibling `read_budget_tests.rs`; the sweep wiring in
//! `sweep_tests.rs`.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::registry::OpenedPr;

/// Reads the bucket holds when full — the most one tick can spend.
pub const READ_BURST: u32 = 15;
/// One read token comes back per this interval (15 per five minutes).
pub const READ_REFILL: Duration = Duration::from_secs(20);
/// The wait after an entry's first not-merged read, doubled per later miss.
pub const MISS_BASE: Duration = Duration::from_secs(15 * 60);
/// The longest an entry waits between reads.
pub const MISS_MAX: Duration = Duration::from_secs(6 * 60 * 60);
/// The first suspension after a GitHub rate-limit answer, doubled per repeat.
pub const RATE_LIMIT_BASE: Duration = Duration::from_secs(15 * 60);
/// The longest rate-limit suspension.
pub const RATE_LIMIT_MAX: Duration = Duration::from_secs(2 * 60 * 60);
/// A read error with the same wording is logged at most once per window.
pub const ERROR_LOG_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Does this `gh` error text name a GitHub rate limit?
///
/// Why: a rate limit is host-wide like an auth failure, and every further read
/// in the tick deepens it.
/// What: case-insensitive match on the wording GitHub returns for the primary
/// and secondary limits.
/// Test: `rate_limit_wording_is_recognised`.
#[must_use]
pub fn is_rate_limit(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "rate limit",
        "abuse detection",
        "submitted too quickly",
        "http 429",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

/// `base * 2^(n - 1)`, saturating at `max`; `n` is at least 1.
fn doubled(base: Duration, max: Duration, n: u32) -> Duration {
    let steps = n.saturating_sub(1).min(16);
    base.saturating_mul(1u32 << steps).min(max)
}

/// One entry's read history.
struct Slot {
    last_read: Instant,
    misses: u32,
    next_read: Instant,
}

/// Mutable state behind the budget's lock.
struct State {
    tokens: u32,
    refilled_at: Option<Instant>,
    slots: HashMap<(String, u64), Slot>,
    rate_strikes: u32,
    rate_limited_until: Option<Instant>,
    errors_logged: HashMap<String, Instant>,
    missing_roots_logged: usize,
}

/// The sweep's GitHub read budget. See the module doc.
///
/// What: a mutex over the state; a poisoned lock is recovered, as in
/// [`super::auth_backoff::AuthBackoff`].
/// Test: `read_budget_tests`.
pub struct ReadBudget {
    burst: u32,
    refill: Duration,
    state: Mutex<State>,
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self::with_limits(READ_BURST, READ_REFILL)
    }
}

/// The schedule key: `owner/repo` is matched case-insensitively, as the
/// registry does.
fn key(entry: &OpenedPr) -> (String, u64) {
    (entry.repo.to_ascii_lowercase(), entry.pr)
}

/// A read error's wording with every digit run folded, so one failure mode
/// across many pull requests is one log key.
fn error_key(detail: &str) -> String {
    let mut out = String::new();
    let mut in_digits = false;
    for c in detail.chars().take(240) {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('N');
            }
            in_digits = true;
        } else {
            out.push(c);
            in_digits = false;
        }
    }
    out
}

impl ReadBudget {
    /// A budget of `burst` reads refilled one per `refill`; a zero `refill`
    /// refills the whole bucket on every check (tests).
    #[must_use]
    pub fn with_limits(burst: u32, refill: Duration) -> Self {
        Self {
            burst,
            refill,
            state: Mutex::new(State {
                tokens: burst,
                refilled_at: None,
                slots: HashMap::new(),
                rate_strikes: 0,
                rate_limited_until: None,
                errors_logged: HashMap::new(),
                missing_roots_logged: 0,
            }),
        }
    }

    /// Start a tick: refill the bucket and return the entries due a read at
    /// `now`, least recently read first.
    ///
    /// What: refills for the time elapsed since the last refill (a zero refill
    /// interval refills it whole), drops each entry whose next-read time is
    /// still ahead, orders the rest by last read (never read first, then
    /// registry order), and forgets the history of entries no longer pending.
    /// Test: `a_capped_tick_reads_the_least_recently_read_first`,
    /// `the_bucket_caps_a_tick_and_refills_with_time`.
    pub fn due(&self, now: Instant, pending: Vec<OpenedPr>) -> Vec<OpenedPr> {
        let mut st = self.lock();
        self.refill(&mut st, now);
        let live: std::collections::HashSet<_> = pending.iter().map(key).collect();
        st.slots.retain(|k, _| live.contains(k));
        let mut due: Vec<(Option<Instant>, OpenedPr)> = pending
            .into_iter()
            .filter_map(|e| match st.slots.get(&key(&e)) {
                Some(slot) if now < slot.next_read => None,
                Some(slot) => Some((Some(slot.last_read), e)),
                None => Some((None, e)),
            })
            .collect();
        // Stable: equal keys keep registry order.
        due.sort_by_key(|(last, _)| *last);
        due.into_iter().map(|(_, e)| e).collect()
    }

    /// Take one read token; `false` means the tick must stop reading.
    ///
    /// What: `false` while a rate-limit suspension is open or the bucket is
    /// empty; only [`Self::due`], at the start of a tick, refills it.
    /// Test: `the_bucket_caps_a_tick_and_refills_with_time`.
    pub fn take(&self, now: Instant) -> bool {
        let mut st = self.lock();
        if let Some(until) = st.rate_limited_until {
            if now < until {
                return false;
            }
            st.rate_limited_until = None;
        }
        if st.tokens == 0 {
            return false;
        }
        st.tokens -= 1;
        true
    }

    fn refill(&self, st: &mut State, now: Instant) {
        let Some(at) = st.refilled_at else {
            st.refilled_at = Some(now);
            return;
        };
        if self.refill.is_zero() {
            st.tokens = self.burst;
            st.refilled_at = Some(now);
            return;
        }
        let gained = now.saturating_duration_since(at).as_nanos() / self.refill.as_nanos();
        if gained == 0 {
            return;
        }
        let gained = u32::try_from(gained).unwrap_or(u32::MAX);
        st.tokens = st.tokens.saturating_add(gained).min(self.burst);
        st.refilled_at = Some(if st.tokens == self.burst {
            now
        } else {
            at + self.refill.saturating_mul(gained)
        });
    }

    /// Record that `entry` was read and is still pending: push its next read
    /// out by the doubled miss interval.
    ///
    /// Test: `a_not_merged_entry_backs_off_and_doubles`.
    pub fn record_miss(&self, now: Instant, entry: &OpenedPr) {
        let mut st = self.lock();
        let slot = st.slots.entry(key(entry)).or_insert(Slot {
            last_read: now,
            misses: 0,
            next_read: now,
        });
        slot.misses = slot.misses.saturating_add(1);
        slot.last_read = now;
        slot.next_read = now + doubled(MISS_BASE, MISS_MAX, slot.misses);
    }

    /// Forget `entry`'s history — it was cleaned and stamped.
    pub fn forget(&self, entry: &OpenedPr) {
        self.lock().slots.remove(&key(entry));
    }

    /// Record that `gh` answered; clears the rate-limit strikes.
    pub fn record_answer(&self) {
        self.lock().rate_strikes = 0;
    }

    /// Record a rate-limit answer: suspend every read for the doubled window.
    /// Returns the window, for the one log line the tick writes before it stops.
    ///
    /// Test: `a_rate_limit_suspends_reads_and_doubles`.
    pub fn record_rate_limit(&self, now: Instant) -> Duration {
        let mut st = self.lock();
        st.rate_strikes = st.rate_strikes.saturating_add(1);
        let window = doubled(RATE_LIMIT_BASE, RATE_LIMIT_MAX, st.rate_strikes);
        st.rate_limited_until = Some(now + window);
        window
    }

    /// Whether to log this read error: `true` once per distinct wording (digit
    /// runs folded) per [`ERROR_LOG_WINDOW`].
    ///
    /// Test: `a_read_error_is_logged_once_per_wording_per_window`.
    pub fn should_log_error(&self, now: Instant, detail: &str) -> bool {
        let mut st = self.lock();
        st.errors_logged
            .retain(|_, at| now.saturating_duration_since(*at) < ERROR_LOG_WINDOW);
        let k = error_key(detail);
        if st.errors_logged.contains_key(&k) {
            return false;
        }
        st.errors_logged.insert(k, now);
        true
    }

    /// Whether to log the count of entries skipped for a missing checkout:
    /// `true` when it is non-zero and differs from the last count logged.
    ///
    /// Test: `the_missing_root_count_is_logged_only_when_it_changes`.
    pub fn should_log_missing_roots(&self, count: usize) -> bool {
        let mut st = self.lock();
        let changed = count != st.missing_roots_logged;
        st.missing_roots_logged = count;
        changed && count > 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "read_budget_tests.rs"]
mod read_budget_tests;
