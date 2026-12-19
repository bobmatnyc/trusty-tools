//! How long a guard call has spent reading command text, told apart from disk,
//! daemon and process reads.
//!
//! Why: a guard at its deadline must refuse a command whose text takes too
//! long to read, or a command built for that passes unread. It must not refuse
//! because a disk or the daemon hangs: that would stop every shell call.
//! What: [`reading`] marks a stretch that reads only the text it was given and
//! touches no file, process or socket. Only such stretches count, so a read
//! nobody marked keeps the deadline's other answer. [`TextClock::ran_out`] is
//! asked by the watchdog (`pm_guard_refusal::spawn_watchdog`).
//! Test: `pm_guard_text_clock_tests.rs`.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The text-reading time of one guard call.
pub(crate) struct TextClock(Mutex<State>);

struct State {
    /// When the stretch running now began.
    since: Option<Instant>,
    /// The time of the stretches that ended.
    ended: Duration,
}

/// The clock of this process's one guard call.
pub(crate) static TEXT_CLOCK: TextClock = TextClock::new();

impl TextClock {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(State {
            since: None,
            ended: Duration::ZERO,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `read`, a stretch that reads only text, on the clock. A stretch
    /// inside another one counts once; an unwind ends the stretch.
    /// Test: `nested_stretches_and_unwinds_end_the_stretch_once`.
    pub(crate) fn reading<T>(&self, read: impl FnOnce() -> T) -> T {
        struct Stretch<'a>(&'a TextClock);
        impl Drop for Stretch<'_> {
            fn drop(&mut self) {
                let mut state = self.0.lock();
                if let Some(since) = state.since.take() {
                    state.ended += since.elapsed();
                }
            }
        }
        let outermost = {
            let mut state = self.lock();
            let outermost = state.since.is_none();
            state.since.get_or_insert_with(Instant::now);
            outermost
        };
        let _stretch = outermost.then(|| Stretch(self));
        read()
    }

    /// Whether reading text is what used up `limit`: it is going on now, and
    /// it took at least half of the limit.
    ///
    /// Why the half: a hung disk can use up the time and come back just before
    /// the deadline, and the stretch after it is then no slow command.
    /// Test: `only_a_long_stretch_that_is_still_running_ran_out`.
    pub(crate) fn ran_out(&self, limit: Duration) -> bool {
        let state = self.lock();
        state
            .since
            .is_some_and(|since| state.ended + since.elapsed() >= limit / 2)
    }
}

/// [`TextClock::reading`] on this process's clock.
pub(crate) fn reading<T>(read: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    return tests::on_this_thread(read);
    #[cfg(not(test))]
    TEXT_CLOCK.reading(read)
}

#[cfg(test)]
#[path = "pm_guard_text_clock_tests.rs"]
pub(crate) mod tests;
