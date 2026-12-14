//! Inputs an [`AgentLoop`] reads at each turn boundary: the cancel flag, the
//! external stop signal, and (#12707) the `session.send` steering inbox.
//!
//! Why: the three share one contract — read once per iteration, before the
//! next `chat` call, never mid-call — and `mod.rs` sits at the 500-SLOC cap.
//! A child module of `agent_loop`, so the `impl AgentLoop` below reaches the
//! loop's private fields exactly as `mod.rs` does.
//! What: [`SteerInbox`], plus the `with_cancel_flag`, `with_stop_signal` and
//! `with_steer_inbox` builders and the loop's steering helpers.
//! Test: `agent_loop::tests::cancel_flag_aborts_before_next_turn`,
//! `agent_loop::tests::stop_signal_aborts_before_next_turn`,
//! `agent_loop::tests::steering::*`.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{AgentLoop, Transcript};

/// Messages sent to a running session, waiting for the loop's next turn
/// boundary (#12707).
///
/// Why: `session.send` arrives on a connection task while the run's loop
/// works on another; the two need one shared queue the sender fills and the
/// loop drains.
/// What: a cloneable handle over one `Arc<Mutex<Vec<String>>>`. Every clone
/// sees the same queue. A poisoned lock is recovered: a `Vec<String>` has no
/// invariant a panicking holder can break.
/// Test: `registry_tests::send_during_a_running_task_reaches_its_inbox`,
/// `agent_loop::tests::steering::steer_sent_during_a_tool_turn_reaches_the_next_request`.
#[derive(Clone, Debug, Default)]
pub struct SteerInbox {
    queue: Arc<Mutex<Vec<String>>>,
}

impl SteerInbox {
    /// Queue one message for the loop's next turn boundary.
    pub fn push(&self, text: &str) {
        self.lock().push(text.to_string());
    }

    /// Remove and return every queued message, oldest first.
    pub fn take_all(&self) -> Vec<String> {
        std::mem::take(&mut *self.lock())
    }

    /// Whether no message is waiting.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AgentLoop {
    /// Attach a cancellation flag checked once per turn boundary (#2056).
    ///
    /// Why: `session.cancel` on an in-flight daemon-driven run must stop the
    /// loop cooperatively; sharing one `Arc<AtomicBool>` between the caller and
    /// every loop it spawns (PM + any delegated sub-agent loops) is the
    /// cheapest possible cancellation signal.
    /// What: Builder-style setter; returns `self` for chaining. The flag is
    /// checked with `Ordering::Relaxed` — only "has it been set at all" matters,
    /// not fine-grained memory ordering with other state.
    /// Test: `agent_loop::tests::cancel_flag_aborts_before_next_turn`.
    pub fn with_cancel_flag(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Attach an external stop condition checked once per turn boundary
    /// (#2265 fix #5).
    ///
    /// Why: Some callers know, independently of this loop's own turn/timeout
    /// budget, that a shared external condition has made further turns
    /// pointless — `run_task`'s PM loop is the motivating case: once its
    /// shared `redelegation::RedelegationCapSignal` latches (the engineer
    /// delegation retry decorator has exhausted `MAX_REDELEGATIONS`), every
    /// subsequent `delegate_to_agent` call is a guaranteed dead end, so the
    /// PM must stop issuing them rather than silently burning its remaining
    /// `max_turns` one doomed tool call at a time (the exact bake-off L1
    /// regression this fix closes). Modelled as a boolean-returning closure,
    /// not a narrower `RedelegationCapSignal`-specific hook, so `agent_loop`
    /// stays generic and does not need to depend on `run_task`.
    /// What: Builder-style setter; returns `self` for chaining. Checked with
    /// the SAME turn-boundary placement as [`Self::with_cancel_flag`] — once
    /// per iteration, before the next `chat` call, never mid-tool-call — so a
    /// tool dispatch already in flight always completes and is answered
    /// first.
    /// Test: `agent_loop::tests::stop_signal_aborts_before_next_turn`.
    pub fn with_stop_signal(mut self, signal: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.stop_signal = Some(signal);
        self
    }

    /// Attach the inbox `session.send` fills while this loop runs (#12707).
    ///
    /// Why: a message sent to a working session must change what the run
    /// does, not only land in the event log.
    /// What: builder-style setter; returns `self` for chaining. At each turn
    /// boundary the loop appends every queued message to the transcript as a
    /// `user` turn, so the next LLM request carries it. A turn that would end
    /// the run with no tool calls continues instead when a message waits and
    /// a turn is left. Limit: the inbox is read only at a turn boundary. A
    /// run blocked inside one long LLM call or tool call (a delegation
    /// included) sees the message only after that call returns; a message
    /// that arrives after the run's last boundary is not read by this run.
    /// Test: `agent_loop::tests::steering::steer_sent_during_a_tool_turn_reaches_the_next_request`,
    /// `agent_loop::tests::steering::steer_sent_during_the_final_turn_continues_the_run`.
    pub fn with_steer_inbox(mut self, inbox: SteerInbox) -> Self {
        self.steer = Some(inbox);
        self
    }

    /// Append every queued steering message to `transcript` as a `user` turn
    /// (#12707), oldest first; a no-op with no inbox or an empty one.
    /// Test: `agent_loop::tests::steering::steer_sent_during_a_tool_turn_reaches_the_next_request`.
    pub(super) fn take_steering(&self, transcript: &mut Transcript) {
        let Some(inbox) = &self.steer else {
            return;
        };
        for text in inbox.take_all() {
            tracing::debug!(agent = self.agent_name(), "steering message taken up");
            transcript.push_user(&text);
        }
    }

    /// Whether a steering message waits and the run has a turn left to read
    /// it (#12707).
    /// Test: `agent_loop::tests::steering::steer_sent_during_the_final_turn_continues_the_run`.
    pub(super) fn steering_pending(&self, turns_left: u32) -> bool {
        turns_left > 1 && self.steer.as_ref().is_some_and(|inbox| !inbox.is_empty())
    }
}
