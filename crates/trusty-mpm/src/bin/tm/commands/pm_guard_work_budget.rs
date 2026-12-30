//! One bound on the work a guard hook spends on one tool call.
//!
//! Why: a PreToolUse hook that runs past its timeout refuses nothing, so a
//! guard must decide every call in bounded time. Each rule's own limits bound
//! that rule, not their product, and a wall-clock deadline depends on the host.
//! What still reaches the deadline is `pm_guard_text_clock`'s.
//! What: [`open`] gives this thread [`CALL_LIMIT`] units for the one call a
//! hook process judges. The loops whose work can outgrow the command call
//! [`spend`], at about one unit per byte read, before they do the work. The
//! first charge past the limit, and every charge after it, unwinds with
//! [`Spent`]. The hooks catch it (`pm_guard_refusal::fail_closed`,
//! `egress_guard::deny_on_panic`) and refuse the call for every session with
//! [`refusal`]. With no open budget, as in the daemon and the rules' own unit
//! tests, a charge does nothing.
//! Test: `pm_guard_work_budget_tests.rs`.

use std::any::Any;
use std::cell::Cell;

/// The units one tool call may spend.
///
/// Why this value: a release build reads 100 to 400 million units in a second,
/// and the hook's deadline is 8 seconds. The most one of 49,129 recorded
/// commands took is 75 million; a 2 MB `rm` command takes 310 million.
pub(crate) const CALL_LIMIT: u64 = 400_000_000;

/// The units one path resolution costs: a few file-system calls.
pub(crate) const RESOLVE: usize = 4_096;

/// The units one `clap` parse of the `tm` command line costs.
pub(crate) const CLI_PARSE: usize = 100_000;

/// What unwinds when the budget is spent.
struct Spent;

thread_local! {
    /// The units left on this thread; `None` when no budget is open.
    static LEFT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Open the budget of one tool call on this thread.
pub(crate) fn open(limit: u64) {
    LEFT.set(Some(limit));
}

/// Charge `units` ahead of the work they stand for.
///
/// What: unwinds with [`Spent`], past the panic hook, when the budget has
/// less left. The budget then stays spent, so a rule that catches an unwind
/// of its own cannot go on.
/// Test: `a_spent_budget_stays_spent`, `no_open_budget_is_no_limit`.
pub(crate) fn spend(units: usize) {
    if !try_spend(units) {
        std::panic::resume_unwind(Box::new(Spent));
    }
}

/// [`spend`] for a callback that may not unwind: `false` when spent.
pub(crate) fn try_spend(units: usize) -> bool {
    #[cfg(test)]
    crate::commands::pm_guard_text_clock::tests::step();
    let Some(left) = LEFT.get() else {
        return true;
    };
    let rest = left.checked_sub(units as u64);
    LEFT.set(Some(rest.unwrap_or(0)));
    // A budget at zero is spent: the next charge, of any size, unwinds.
    rest.is_some_and(|rest| rest > 0)
}

/// The refusal text for a caught unwind, when it is a spent budget; closes
/// the budget, so the code that reports the refusal runs without one.
pub(crate) fn refusal(caught: &(dyn Any + Send)) -> Option<&'static str> {
    caught.is::<Spent>().then(|| {
        LEFT.set(None);
        REASON
    })
}

/// What a refusal for a spent budget tells the caller.
const REASON: &str = "this command takes more work to read than the guard spends on one call, so \
     the guard cannot establish what it writes or runs. Split it into several calls, use fewer \
     variables, values and substitutions, or write long text to a file first.";

#[cfg(test)]
#[path = "pm_guard_work_budget_tests.rs"]
mod tests;
