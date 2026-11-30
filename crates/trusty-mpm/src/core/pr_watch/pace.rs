//! Per-PR poll back-off for the daemon's PR watch (#11233).
//!
//! Why: a watched PR that sits unchanged (waiting on review, CI settled)
//! still cost a read every tick. Polling it less often spends less of the
//! host's GitHub budget, while a bounded wait keeps a merge or a new push
//! noticed within a few minutes.
//! What: [`Pace`] counts a PR's consecutive unchanged polls. The wait after
//! one is the base interval doubled per unchanged poll, capped at
//! [`BACKOFF_MAX_SECS`]; any change resets it to the base interval, where the
//! PR is polled every tick as before. At the 60 s default the waits after the
//! first, second and later unchanged polls are 120, 240 and 240 s: a poll
//! records its result before waiting, so the count is already 1 for the first
//! wait. Pure: the caller passes `now`.
//! Test: `an_unchanged_pr_backs_off_to_the_cap_and_resets_on_change`,
//! `pace_waits_double_to_the_cap`.

/// The longest wait between two polls of an unchanged PR, in seconds.
///
/// Why: at the 60 s default the first unchanged poll is followed by a 120 s
/// wait, then 240 s (this cap) thereafter, so a merge or a push on a quiet PR
/// is noticed within four minutes plus one tick. A changed poll resets to
/// every tick.
pub const BACKOFF_MAX_SECS: u64 = 240;

/// One PR's back-off state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// Consecutive polls that found nothing changed.
    unchanged: u32,
    /// The unix time the next poll is due, when `unchanged > 0`.
    next_at: u64,
}

/// The wait after `unchanged` unchanged polls at base interval `base_s`.
///
/// What: `base_s` at zero; else `base_s * 2^unchanged`, capped at
/// `max(BACKOFF_MAX_SECS, base_s)` so an override above the cap is kept.
/// Test: `pace_waits_double_to_the_cap`.
pub fn wait_secs(base_s: u64, unchanged: u32) -> u64 {
    let cap = BACKOFF_MAX_SECS.max(base_s);
    base_s.saturating_mul(1u64 << unchanged.min(16)).min(cap)
}

impl Pace {
    /// Whether the PR is due a poll at `now`.
    ///
    /// What: always at the base interval, so a changing PR is read every tick.
    /// Backed off, due once `now` is within half a base interval of
    /// `next_at`, so a tick landing a second early is not skipped.
    pub fn due(&self, now: u64, base_s: u64) -> bool {
        self.unchanged == 0 || now.saturating_add(base_s / 2) >= self.next_at
    }

    /// Record a poll at `now`; `changed` resets the back-off.
    pub fn after_poll(&mut self, now: u64, base_s: u64, changed: bool) {
        self.unchanged = if changed {
            0
        } else {
            self.unchanged.saturating_add(1)
        };
        self.next_at = now.saturating_add(wait_secs(base_s, self.unchanged));
    }
}
