//! Tests for `pm_guard_text_clock.rs`.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::commands::pm_guard_bash::{
    Pane, PaneProbe, evaluate_architect_pane, split_heredoc_bodies,
};

thread_local! {
    /// The stretches this thread marked.
    static STRETCHES: Cell<usize> = const { Cell::new(0) };
    /// This thread's clock, so tests that run beside it do not share one.
    static CLOCK: &'static TextClock = Box::leak(Box::new(TextClock::new()));
    /// What [`step`] runs, once.
    static PAUSE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

/// [`reading`] in a test build.
pub(super) fn on_this_thread<T>(read: impl FnOnce() -> T) -> T {
    STRETCHES.set(STRETCHES.get() + 1);
    this_thread().reading(read)
}

/// The clock [`reading`] uses on this thread.
pub(crate) fn this_thread() -> &'static TextClock {
    CLOCK.with(|clock| *clock)
}

/// Run `pause` at the next [`step`] of this thread.
pub(crate) fn pause_at_next_step(pause: impl FnOnce() + 'static) {
    PAUSE.set(Some(Box::new(pause)));
}

/// A step of the guard's counted work (`work_budget::spend`,
/// `scan_work::charge`).
pub(crate) fn step() {
    if let Some(pause) = PAUSE.take() {
        pause();
    }
}

/// No tmux server runs.
pub(crate) struct NoPanes;

impl PaneProbe for NoPanes {
    fn architect_live(&self) -> Result<bool, String> {
        Ok(false)
    }
    fn panes(&self, _server: &[String]) -> Result<Vec<Pane>, String> {
        Ok(Vec::new())
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
}

const LIMIT: Duration = Duration::from_millis(200);

/// A clock on which earlier stretches took `ended`.
fn clock(ended: Duration) -> TextClock {
    let clock = TextClock::new();
    clock.lock().ended = ended;
    clock
}

/// Both halves of the rule: a stretch runs now, and text took half the limit.
#[test]
fn only_a_long_stretch_that_is_still_running_ran_out() {
    // Nothing is marked: the time went to a disk, daemon or process read.
    assert!(!clock(Duration::ZERO).ran_out(LIMIT));
    // Text took long, but the deadline falls in another read.
    assert!(!clock(LIMIT).ran_out(LIMIT));
    // The time went to another read, and text reading has only begun.
    let fresh = clock(Duration::ZERO);
    assert!(!fresh.reading(|| fresh.ran_out(Duration::from_secs(3_600))));
    // Text took long, and it still runs.
    let long = clock(LIMIT / 2);
    assert!(long.reading(|| long.ran_out(LIMIT)));
    let one = clock(Duration::ZERO);
    assert!(one.reading(|| {
        std::thread::sleep(LIMIT / 2);
        one.ran_out(LIMIT)
    }));
}

#[test]
fn nested_stretches_and_unwinds_end_the_stretch_once() {
    let clock = clock(LIMIT);
    clock.reading(|| {
        clock.reading(|| ());
        assert!(clock.ran_out(LIMIT), "the outer stretch still runs");
    });
    assert!(!clock.ran_out(LIMIT));
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        clock.reading(|| std::panic::resume_unwind(Box::new(())))
    }));
    assert!(unwound.is_err());
    assert!(!clock.ran_out(LIMIT), "an unwind ends the stretch");
}

/// The parse of a command, the `tm` verb walk, the tmux walk and the search
/// for here-document operators are on the clock.
#[test]
fn the_text_readers_are_on_the_clock() {
    use crate::commands::pm_guard_bash::fleet_relaunch::evaluate_fleet_relaunch;
    use crate::commands::pm_guard_secret_script::presence_key::evaluate_script_body_presence_key;

    let stretches = |read: &dyn Fn()| {
        let before = STRETCHES.get();
        read();
        STRETCHES.get() - before
    };
    let cwd = std::path::Path::new("/no-such-dir");
    let parse = || drop(evaluate_script_body_presence_key("echo a", cwd));
    assert!(stretches(&parse) > 0, "the parse");
    let walk = || drop(evaluate_fleet_relaunch("echo a"));
    assert!(stretches(&walk) > 0, "the verb walk");
    let tmux = || drop(evaluate_architect_pane("echo a", &NoPanes));
    assert_eq!(stretches(&tmux), 1, "the tmux walk");
    let heredocs = || drop(split_heredoc_bodies("cat <<E\na\nE\n"));
    assert_eq!(stretches(&heredocs), 1, "the here-document operators");
}
