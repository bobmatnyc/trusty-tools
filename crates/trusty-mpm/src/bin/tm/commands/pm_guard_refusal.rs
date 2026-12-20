//! How `tm hook --pm-guard` prints its decision, and what a guard that fails
//! still lets through (#10600, #10641).
//!
//! Why: Claude Code reads a non-zero hook exit as a non-blocking error, so a
//! guard that panicked out of `main` let the tool call through, and a guard
//! still judging at the 10 s hook timeout is cancelled. `onFailure: "block"`
//! on the hook entry (#10600, `session_launch::settings`) turns both into a
//! refusal of EVERY tool, which locks a session out of its own repair
//! (#12435: only the Architect's entry still carries it; a PM or agent entry
//! fails open). This
//! module decides in-process first: in the Architect's session a failure
//! refuses writes and lets the fixed recovery allowlist through
//! (`pm_guard_recovery`); in a PM or agent session it allows the call
//! (#12435, `FailMode`). One failure refuses in every session: the time ran
//! out while the guard read the command's text ([`OUT_OF_TIME`]). It also gives every
//! deny site one call that audits under the policy's own label (#10641).
//! What: [`Decision`] lets exactly one decision object reach stdout; [`emit`]
//! prints through the process-wide one. [`refuse`] audits and emits a deny.
//! [`run`] records nothing itself: `pm_guard` records its payload with
//! [`record_payload`], [`spawn_watchdog`] decides at [`GUARD_DEADLINE`] from
//! process start (release builds only, [`watchdog_enabled`]), and
//! [`fail_closed`] decides a panic or an error in every build.
//! Test: `pm_guard_refusal_tests.rs`.

use std::fmt::Display;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use serde_json::Value;
use trusty_mpm::core::guard_policy::{self, GuardPolicy};

use crate::commands::pm_guard_deny_log::{DenyContext, audit_denied_tool};
use crate::commands::pm_guard_recovery::{FailMode, failure_verdict, recovery_allows};
use crate::commands::pm_guard_response::build_pm_guard_deny_response;
use crate::commands::pm_guard_text_clock::{TEXT_CLOCK, TextClock};
use crate::commands::pm_guard_work_budget as work_budget;

/// By when, from process start, the guard decides or the watchdog does.
///
/// Why (#10641): Claude Code cancels the hook 10 s after it SPAWNS it, and
/// `started` is taken at the first line of `main`, after exec and loading. The
/// guard's own budgets sum past 8 s only when a call stacks the 5 s stdin read
/// (`hook_stdin::PM_GUARD_STDIN_TIMEOUT`) on more than one 2–2.5 s daemon call
/// plus the 2 s audit POST; one daemon call after a slow read (7.5 s) still
/// decides itself. The 2 s left covers spawn-to-`main` latency under load and
/// the print, flush and exit, which take milliseconds.
/// Release builds only: see [`watchdog_enabled`].
/// Test: `the_deadline_leaves_a_margin_inside_the_hook_timeout`.
pub(crate) const GUARD_DEADLINE: Duration = Duration::from_secs(8);

/// Whether [`run`] arms the watchdog: release builds only (#10641).
///
/// Why: an unoptimized debug `tm` judges a 1 MB command in 8.2–9.37 s under a
/// loaded test run (`MEGABYTE_RUN_CEILING` in
/// `tests/tm_hook_pm_guard_stdin_7975.rs`), so the watchdog would replace a
/// content verdict with GP-049. The Architect ruled (option 3): no watchdog in
/// debug builds. There a stall falls through to Claude Code's 10 s hook
/// timeout (#12435: it refuses only in the Architect's session); the panic and
/// error arms still apply the allowlist.
/// What: `!cfg!(debug_assertions)`.
/// Test: `the_watchdog_is_armed_in_release_builds_only`.
pub(crate) const fn watchdog_enabled() -> bool {
    !cfg!(debug_assertions)
}

/// One process's single `PreToolUse` decision.
///
/// Why: stdout may carry exactly one object, and both the guard and the
/// watchdog may want to decide. The first to take the lock decides; the other
/// prints nothing.
/// Test: `a_slow_judgement_is_decided_by_the_watchdog`,
/// `emit_marks_the_decision_so_a_later_panic_prints_nothing`.
pub(crate) struct Decision {
    decided: Mutex<bool>,
}

impl Decision {
    /// An undecided decision.
    pub(crate) const fn new() -> Self {
        Self {
            decided: Mutex::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, bool> {
        self.decided.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write `decision` on `out` and mark it decided, unless already decided.
    ///
    /// What: `true` when this call wrote. The lock is held across the write,
    /// so a second decider waits and then finds the first one's answer. A
    /// write error is ignored: the reader is gone, so no object can reach it.
    /// #10641: pass an UNLOCKED writer; the one lock order is this mutex,
    /// then the writer's own lock (`emit` and `spawn_watchdog` both comply).
    pub(crate) fn print_once(&self, out: &mut dyn Write, decision: &dyn Display) -> bool {
        let mut decided = self.lock();
        if *decided {
            return false;
        }
        let _ = writeln!(out, "{decision}");
        let _ = out.flush();
        *decided = true;
        true
    }

    /// Mark it decided with nothing printed (an allow); `true` when this call did.
    pub(crate) fn claim(&self) -> bool {
        let mut decided = self.lock();
        !std::mem::replace(&mut *decided, true)
    }

    /// Whether a decision has been made.
    pub(crate) fn is_decided(&self) -> bool {
        *self.lock()
    }
}

/// The process-wide decision every pm-guard print goes through.
static DECISION: Decision = Decision::new();

/// The payload `pm_guard` read, for the failure arms' allowlist.
static PAYLOAD: OnceLock<Value> = OnceLock::new();

/// Record the payload the guard read (#10641): the failure arms judge it.
///
/// #13861: it also marks the payload's arrival on [`TEXT_CLOCK`], so a late
/// payload's text is judged against the time it had.
pub(crate) fn record_payload(payload: &Value) {
    let _ = PAYLOAD.set(payload.clone());
    TEXT_CLOCK.payload_arrived();
}

/// Print one `PreToolUse` decision object on stdout, unless one is out.
///
/// Test: `emit_marks_the_decision_so_a_later_panic_prints_nothing`.
pub(crate) fn emit(decision: impl Display) {
    // #10641: lock order is DECISION, then stdout, everywhere: an unlocked
    // handle here, so `print_once` takes DECISION before `writeln!` takes stdout.
    DECISION.print_once(&mut std::io::stdout(), &decision);
}

/// Audit a refusal under `policy`'s audit label, then print its deny (#10641).
///
/// Why: the audit label and the printed policy id come from the same entry.
/// What: `audit_denied_tool(refused, policy.rule, reason)`, then [`emit`].
/// Test: `every_pm_guard_deny_names_its_policy_id` (the deny body).
pub(crate) async fn refuse(refused: &DenyContext<'_>, policy: &GuardPolicy, reason: &str) {
    audit_denied_tool(refused, policy.rule, reason).await;
    emit(build_pm_guard_deny_response(policy, reason));
}

/// The refusal for a command whose text the guard was still reading at the
/// deadline.
const OUT_OF_TIME: &str = "the check of this command ran out of time while the guard read it, so \
     the guard cannot establish what it writes or runs. Run it again, or split it into several \
     calls.";

/// What the guard answers at its deadline; `None` allows.
///
/// Why: a command may not pass because its text takes too long to read. A
/// deadline spent on a disk, daemon or process read keeps the answer of
/// [`failure_verdict`], so a hung disk does not stop a session's shell.
/// What: [`OUT_OF_TIME`] in every session when `text_ran_out`
/// ([`TextClock::ran_out`]), bar the recovery allowlist.
/// Test: `time_spent_reading_the_text_refuses_in_every_session`,
/// `time_spent_outside_the_text_keeps_the_answer`.
fn deadline_verdict(text_ran_out: bool, payload: Option<&Value>, mode: FailMode) -> Option<Value> {
    if text_ran_out && !payload.is_some_and(recovery_allows) {
        let policy = &guard_policy::UNCLASSIFIABLE_COMMAND;
        return Some(build_pm_guard_deny_response(policy, OUT_OF_TIME));
    }
    let how = "it did not decide before its deadline";
    // #12435: `mode` decides whether the timeout refuses at all.
    failure_verdict(&guard_policy::GUARD_TIMEOUT, how, payload, mode)
}

/// Start the thread that decides at `wait` if nothing has (#10641).
///
/// Why: a judgement can block its thread (a CPU-bound scan, a slow
/// filesystem), so only another OS thread can decide in time.
/// What: after `wait`, applies [`deadline_verdict`] with what `text` says and
/// `mode` to `payload()`: a deny is printed through
/// `decision`, an allow claims it. Both do nothing once decided. Then
/// `on_expire` runs — `exit(0)` in production, so a printed decision is not
/// discarded by Claude Code's cancel.
/// Test: `a_slow_judgement_is_decided_by_the_watchdog`,
/// `a_pm_session_watchdog_allows_a_write_12435`.
pub(crate) fn spawn_watchdog(
    decision: &'static Decision,
    wait: Duration,
    text: &'static TextClock,
    mode: FailMode,
    payload: impl FnOnce() -> Option<Value> + Send + 'static,
    mut out: impl Write + Send + 'static,
    on_expire: impl FnOnce() + Send + 'static,
) {
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        // First of all, so it tells what the guard did at the deadline.
        let text_ran_out = text.ran_out(wait);
        match deadline_verdict(text_ran_out, payload().as_ref(), mode) {
            Some(deny) => {
                decision.print_once(&mut out, &deny);
            }
            None => {
                decision.claim();
            }
        }
        on_expire();
    });
}

/// Run one guard pass; on a panic or an error return the deny to print.
///
/// Why: see the module doc. `already_printed` and `payload` are parameters
/// so a test can drive every arm without the process-wide state.
/// What: polls `run` under `catch_unwind`. A completed run, or a failure
/// after a decision was printed, is `None`; otherwise [`failure_verdict`]
/// under [`guard_policy::GUARD_FAILURE`] and `mode` — `None` (allow) for a
/// PM or agent session (#12435) or the recovery allowlist, else the deny.
/// Test: `a_panicking_guard_denies`, `an_erroring_guard_denies`,
/// `a_failing_guard_allows_a_recovery_command`,
/// `a_completed_guard_keeps_its_own_answer`,
/// `a_pm_session_guard_error_or_panic_allows_12435`.
pub(crate) async fn fail_closed<F>(
    run: F,
    mode: FailMode,
    already_printed: impl Fn() -> bool,
    payload: impl Fn() -> Option<Value>,
) -> Option<Value>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let how = match AssertUnwindSafe(run).catch_unwind().await {
        Ok(Ok(())) => return None,
        Ok(Err(err)) => format!("it failed ({err:#})"),
        Err(_) => "it panicked".to_owned(),
    };
    if already_printed() {
        return None;
    }
    failure_verdict(&guard_policy::GUARD_FAILURE, &how, payload().as_ref(), mode)
}

/// Run the guard under the work budget of one call.
///
/// Why: a command too long to read must be refused in every session, and
/// before the deadline: a parse at its deadline can hold gigabytes.
/// What: opens the budget, and turns the unwind of a spent one into a refusal.
/// Any other unwind goes on to [`fail_closed`].
/// Test: `tests/tm_hook_work_budget.rs`.
async fn within_budget(
    url: &str,
    guard: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    work_budget::open(work_budget::CALL_LIMIT);
    let caught = match AssertUnwindSafe(guard).catch_unwind().await {
        Ok(outcome) => return outcome,
        Err(caught) => caught,
    };
    let Some(reason) = work_budget::refusal(&*caught) else {
        std::panic::resume_unwind(caught);
    };
    let payload = PAYLOAD.get().unwrap_or(&Value::Null);
    let refused = DenyContext::from_payload(url, payload);
    refuse(&refused, &guard_policy::UNCLASSIFIABLE_COMMAND, reason).await;
    Ok(())
}

/// `tm hook --pm-guard` entry point: `pm_guard::pm_guard` that fails closed,
/// bar the recovery allowlist, in the Architect's session and open in a PM or
/// agent session (#12435).
///
/// What: reads [`FailMode::ambient`] once. When [`watchdog_enabled`] (release builds), arms [`spawn_watchdog`]
/// for what is left of [`GUARD_DEADLINE`]; runs the guard under
/// [`fail_closed`], emits a returned deny, then claims the decision so the
/// watchdog cannot decide during shutdown. Always `Ok`.
/// Test: `hook_mode_runs_the_guard_through_this_wrapper`,
/// `the_watchdog_is_armed_in_release_builds_only`; the guard end to
/// end in `tests/tm_hook_pm_guard.rs`.
pub(crate) async fn run(url: &str, started: std::time::Instant) -> anyhow::Result<()> {
    let payload = || PAYLOAD.get().cloned();
    // #12435: only the Architect's launch stamp keeps the failure arms closed.
    let mode = FailMode::ambient();
    // #10641: decide before Claude Code's 10 s cancel, so the allowlist
    // applies — release builds only (Architect ruling, option 3). A plain
    // `if` on a const, not `#[cfg]`, so the debug build still compiles and
    // lints the watchdog path.
    if watchdog_enabled() {
        let wait = GUARD_DEADLINE.saturating_sub(started.elapsed());
        let (clock, out) = (&TEXT_CLOCK, std::io::stdout());
        spawn_watchdog(&DECISION, wait, clock, mode, payload, out, || {
            std::process::exit(0)
        });
    }
    // #10600: a guard that panics or errors decides here; it never exits non-zero.
    let guard = within_budget(url, crate::commands::pm_guard::pm_guard(url, started));
    if let Some(deny) = fail_closed(guard, mode, || DECISION.is_decided(), payload).await {
        emit(deny);
    }
    DECISION.claim();
    Ok(())
}

#[cfg(test)]
#[path = "pm_guard_refusal_tests.rs"]
mod tests;
