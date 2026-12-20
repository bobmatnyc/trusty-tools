//! How long a guard call has spent reading command text, told apart from disk,
//! daemon and process reads.
//!
//! Why: a guard at its deadline must refuse a command whose text takes too
//! long to read, or a command built for that passes unread. It must not refuse
//! because a disk or the daemon hangs: that would stop every shell call.
//! What: #13887: every rule that reads a Bash command's text runs as a
//! [`stretch`] (or inside [`reading`]), whatever walk it does; a disk, daemon
//! or process read inside it runs [`outside`], which pauses the stretch. A
//! read nobody wrapped in a rule keeps the deadline's other answer only when
//! it is marked; the rule entries are listed in the sweep test.
//! [`TextClock::ran_out`] is asked by the watchdog
//! (`pm_guard_refusal::spawn_watchdog`).
//! Test: `pm_guard_text_clock_tests.rs`
//! (`every_step_of_every_rule_is_on_the_clock_13887`).

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The text-reading time of one guard call.
pub(crate) struct TextClock(Mutex<State>);

struct State {
    /// When the stretch running now began.
    since: Option<Instant>,
    /// The time of the stretches that ended.
    ended: Duration,
    /// #13887: how many text stretches are open.
    reading: usize,
    /// #13887: how many disk, daemon or process reads are open.
    outside: usize,
    /// #13861: when the payload arrived; the text has had only the time since.
    arrived: Option<Instant>,
}

impl State {
    /// Whether text is being read now: a stretch is open and no read pauses it.
    fn running(&self) -> bool {
        self.reading > 0 && self.outside == 0
    }
}

/// The clock of this process's one guard call.
pub(crate) static TEXT_CLOCK: TextClock = TextClock::new();

/// An open text stretch or outside read; dropping it closes it, also on unwind.
#[must_use = "the stretch ends when this is dropped"]
pub(crate) struct Open<'a> {
    clock: &'a TextClock,
    outside: bool,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let outside = self.outside;
        self.clock.shift(|state| {
            let depth = if outside {
                &mut state.outside
            } else {
                &mut state.reading
            };
            *depth = depth.saturating_sub(1);
        });
    }
}

impl TextClock {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(State {
            since: None,
            ended: Duration::ZERO,
            reading: 0,
            outside: 0,
            arrived: None,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Apply `change`, then start or end the running stretch as it says.
    fn shift(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.lock();
        let was = state.running();
        change(&mut state);
        match (was, state.running()) {
            (false, true) => state.since = Some(Instant::now()),
            (true, false) => {
                if let Some(since) = state.since.take() {
                    state.ended += since.elapsed();
                }
            }
            _ => {}
        }
    }

    /// Open a stretch that reads only text; it counts once however nested.
    /// Test: `nested_stretches_and_unwinds_end_the_stretch_once`.
    pub(crate) fn open(&self) -> Open<'_> {
        self.shift(|state| state.reading += 1);
        Open {
            clock: self,
            outside: false,
        }
    }

    /// #13887: open a disk, daemon or process read, which pauses any stretch.
    /// Test: `an_outside_read_pauses_the_stretch_and_an_unwind_resumes_it_13887`.
    pub(crate) fn open_outside(&self) -> Open<'_> {
        self.shift(|state| state.outside += 1);
        Open {
            clock: self,
            outside: true,
        }
    }

    /// Run `read`, a stretch that reads only text, on the clock. A stretch
    /// inside another one counts once; an unwind ends the stretch.
    /// Test: `nested_stretches_and_unwinds_end_the_stretch_once`.
    pub(crate) fn reading<T>(&self, read: impl FnOnce() -> T) -> T {
        let _stretch = self.open();
        read()
    }

    /// #13887: run `io`, a disk, daemon or process read, off the clock.
    /// Test: `an_outside_read_pauses_the_stretch_and_an_unwind_resumes_it_13887`.
    pub(crate) fn outside<T>(&self, io: impl FnOnce() -> T) -> T {
        let _io = self.open_outside();
        io()
    }

    /// #13861: mark that the payload arrived; the first mark stands.
    ///
    /// Why: the deadline counts from process start, so a payload that arrives
    /// late, by a slow stdin or a pause of the process before it, leaves its
    /// text less time than the limit.
    /// What: records `now` once; [`TextClock::ran_out`] then measures the
    /// half against the time since this mark.
    /// Test: `a_late_payload_whose_text_still_runs_ran_out_13861`.
    pub(crate) fn payload_arrived(&self) {
        let mut state = self.lock();
        state.arrived.get_or_insert_with(Instant::now);
    }

    /// Whether reading text is what used up `limit`: it is going on now, and
    /// it took at least half of the time the text had.
    ///
    /// Why the half: a hung disk can use up the time and come back just before
    /// the deadline, and the stretch after it is then no slow command.
    /// What: #13861: the text had `limit`, or the time since
    /// [`TextClock::payload_arrived`] when that is shorter. Never more than
    /// `limit`, so this answers `true` wherever the limit alone did.
    /// Test: `only_a_long_stretch_that_is_still_running_ran_out`,
    /// `a_late_payload_whose_text_still_runs_ran_out_13861`.
    pub(crate) fn ran_out(&self, limit: Duration) -> bool {
        let state = self.lock();
        let had = state.arrived.map_or(limit, |at| at.elapsed().min(limit));
        state
            .since
            .is_some_and(|since| state.ended + since.elapsed() >= had / 2)
    }
}

/// This process's clock; in a test build, the test thread's own.
fn clock() -> &'static TextClock {
    #[cfg(test)]
    return tests::this_thread();
    #[cfg(not(test))]
    &TEXT_CLOCK
}

/// [`TextClock::reading`] on this process's clock.
pub(crate) fn reading<T>(read: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    tests::count_stretch();
    clock().reading(read)
}

/// #13887: [`TextClock::open`] on this process's clock, for a rule entry.
pub(crate) fn stretch() -> Open<'static> {
    #[cfg(test)]
    tests::count_stretch();
    clock().open()
}

/// #13887: [`TextClock::outside`] on this process's clock.
pub(crate) fn outside<T>(io: impl FnOnce() -> T) -> T {
    clock().outside(io)
}

#[cfg(test)]
#[path = "pm_guard_text_clock_tests.rs"]
pub(crate) mod tests;
