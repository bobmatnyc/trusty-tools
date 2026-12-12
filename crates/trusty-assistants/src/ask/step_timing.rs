//! Per-step timing of a thread ask, and one line for a slow one (#13419).
//!
//! Why: a phone turn waited 36 s after the last model reply with no record
//! of where; the per-phase lines of [`super::ask_timing`] end at the model's
//! first token and the daemon's [`super::daemon`] turn line has no steps.
//! The daemon wraps its whole turn, submit to the turn's timing line, in
//! [`recorded`], so a plain ask, the lock wait and the reply write are timed.
//! What: [`recorded`] runs an ask with a [`StepClock`] in a task-local, as
//! [`super::ask_timing::recording_first_model_event`] does for its slot.
//! [`timed`] and [`sync`] record one named step each; outside [`recorded`]
//! they only run the work. A step's time excludes the steps run inside it,
//! so the model loop does not also count its tool calls. When the ask ends,
//! or is dropped, a total over [`SLOW_ASK_MS`] logs one [`StepClock::slow_line`]
//! at warn: step names and milliseconds only, never question or reply text.
//! The clock is tokio's, so a paused test clock drives it.
//! Test: `tests::step_timing_tests`.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

/// An ask whose total is over this many milliseconds logs its slowest step.
pub(crate) const SLOW_ASK_MS: u128 = 60_000;

/// A monotonic millisecond source: tokio's clock, or a test's fake.
pub(crate) trait Clock: Send + Sync {
    /// Milliseconds since the clock's own start.
    fn now_ms(&self) -> u128;
}

/// Tokio's clock, started when the ask is.
struct TokioClock(tokio::time::Instant);

impl Clock for TokioClock {
    fn now_ms(&self) -> u128 {
        self.0.elapsed().as_millis()
    }
}

tokio::task_local! {
    // #13419: the clock of the thread ask this task runs.
    static STEPS: Arc<StepClock>;
}

/// The recorded steps, and the inner-step time of each step still open.
#[derive(Default)]
struct Steps {
    done: Vec<(String, u128)>,
    open: Vec<u128>,
}

/// The step clock of one ask.
///
/// Why: #13419 — the slowest step of a slow ask must be named from data.
/// What: [`StepClock::open`] starts a step; dropping the [`OpenStep`] records
/// it with its own time, its inner steps' time taken out and added to its
/// parent. Steps record in the order they end.
/// Test: `tests::step_timing_tests::the_clock_names_the_slowest_step_over_sixty_seconds`,
/// `tests::step_timing_tests::the_clock_is_silent_at_sixty_seconds_or_less`.
pub(crate) struct StepClock {
    clock: Box<dyn Clock>,
    steps: Mutex<Steps>,
}

impl StepClock {
    /// A clock reading `clock`, with no steps.
    pub(crate) fn new(clock: Box<dyn Clock>) -> Self {
        Self {
            clock,
            steps: Mutex::default(),
        }
    }

    /// Start the step `name`; it records when the returned guard drops.
    pub(crate) fn open(self: &Arc<Self>, name: &str) -> OpenStep {
        self.lock().open.push(0);
        OpenStep {
            clock: Arc::clone(self),
            name: name.to_string(),
            started: self.clock.now_ms(),
        }
    }

    /// The `(name, ms)` of each recorded step, in the order they ended.
    pub(crate) fn steps(&self) -> Vec<(String, u128)> {
        self.lock().done.clone()
    }

    /// `ask steps: total_ms=<n> slowest=<name> ms=<n>` when the total is over
    /// [`SLOW_ASK_MS`], else `None`. With no step recorded the slowest is
    /// `none` at 0 ms.
    pub(crate) fn slow_line(&self) -> Option<String> {
        let total = self.clock.now_ms();
        if total <= SLOW_ASK_MS {
            return None;
        }
        let steps = self.lock();
        let (name, ms) = steps
            .done
            .iter()
            .max_by_key(|(_, ms)| *ms)
            .map_or(("none", 0), |(name, ms)| (name.as_str(), *ms));
        Some(format!(
            "ask steps: total_ms={total} slowest={name} ms={ms}"
        ))
    }

    /// Log the full step list at debug, then [`Self::slow_line`] at warn.
    fn log(&self) {
        let list: Vec<String> = self
            .steps()
            .iter()
            .map(|(name, ms)| format!("{name}:{ms}"))
            .collect();
        tracing::debug!("ask step list: {}", list.join(","));
        if let Some(line) = self.slow_line() {
            tracing::warn!("{line}");
        }
    }

    /// The steps; a poisoned lock still holds valid timings.
    fn lock(&self) -> std::sync::MutexGuard<'_, Steps> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record `name`, started at `started`, with its inner steps' time out.
    fn close(&self, name: String, started: u128) {
        let total = self.clock.now_ms().saturating_sub(started);
        let mut steps = self.lock();
        let inner = steps.open.pop().unwrap_or(0);
        if let Some(parent) = steps.open.last_mut() {
            *parent = parent.saturating_add(total);
        }
        steps.done.push((name, total.saturating_sub(inner)));
    }
}

/// A started step; dropping it records the step, so a step whose work is
/// dropped mid-way (a loop timeout) still closes in order.
pub(crate) struct OpenStep {
    clock: Arc<StepClock>,
    name: String,
    started: u128,
}

impl Drop for OpenStep {
    fn drop(&mut self) {
        self.clock
            .close(std::mem::take(&mut self.name), self.started);
    }
}

/// Logs the clock's lines when the ask ends or is dropped.
struct LogOnDrop(Arc<StepClock>);

impl Drop for LogOnDrop {
    fn drop(&mut self) {
        self.0.log();
    }
}

/// Run `work`, an ask, with a step clock started now.
///
/// Why: #13419 — see the module doc.
/// What: [`timed`] and [`sync`] inside `work` record into this clock. When
/// `work` ends, or is dropped (a client that left), the step list logs at
/// debug, and a total over [`SLOW_ASK_MS`] logs one warn line. Inside an
/// outer `recorded` (the daemon's whole turn) `work` only joins the outer
/// clock, so a turn logs one line.
/// Test: `tests::step_timing_tests::a_slow_thread_ask_with_a_save_logs_its_slowest_step_once`,
/// `tests::step_timing_tests::a_thread_ask_of_sixty_seconds_logs_no_step_line`,
/// `tests::step_timing_tests::a_slow_tool_call_is_named_as_the_slowest_step`,
/// `daemon::tests::turn_steps_tests::a_slow_reply_write_after_a_fast_thread_ask_logs_one_step_line`.
pub(crate) async fn recorded<F: Future>(work: F) -> F::Output {
    // #13419: the daemon's turn clock already runs; its line covers this ask.
    if STEPS.try_with(|_| ()).is_ok() {
        return work.await;
    }
    let clock = Arc::new(StepClock::new(Box::new(TokioClock(
        tokio::time::Instant::now(),
    ))));
    let _log = LogOnDrop(Arc::clone(&clock));
    STEPS.scope(clock, work).await
}

/// Await `work` as the step `name` of the current ask, if one is recorded.
pub(crate) async fn timed<F: Future>(name: &str, work: F) -> F::Output {
    let _step = STEPS.try_with(|clock| clock.open(name)).ok();
    work.await
}

/// Run `work` as the step `name` of the current ask, if one is recorded.
pub(crate) fn sync<T>(name: &str, work: impl FnOnce() -> T) -> T {
    let _step = STEPS.try_with(|clock| clock.open(name)).ok();
    work()
}
