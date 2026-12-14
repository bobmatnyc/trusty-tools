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
/// loop drains. Once the loop stops taking input, a later message would be
/// acknowledged and never read, so the inbox closes and refuses it.
/// What: a cloneable handle over one `Arc<Mutex<..>>` holding the queue and a
/// `closed` flag. Every clone sees the same state. Push, take and close each
/// run under the one lock, so a push either lands before the close or is
/// refused. A poisoned lock is recovered: the state has no invariant a
/// panicking holder can break.
/// Test: `registry_tests::send_during_a_running_task_reaches_its_inbox`,
/// `agent_loop::tests::steering::steer_sent_during_a_tool_turn_reaches_the_next_request`,
/// `protocol::tests::send_after_the_loop_exits_is_refused_not_queued`.
#[derive(Clone, Debug, Default)]
pub struct SteerInbox {
    queue: Arc<Mutex<InboxState>>,
}

/// The queue and the closed flag behind one [`SteerInbox`] lock.
#[derive(Debug, Default)]
struct InboxState {
    messages: Vec<String>,
    closed: bool,
}

impl SteerInbox {
    /// Queue one message for the loop's next turn boundary. Returns `false`
    /// and queues nothing once the loop has closed the inbox (#12707).
    pub fn push(&self, text: &str) -> bool {
        let mut state = self.lock();
        if state.closed {
            return false;
        }
        state.messages.push(text.to_string());
        true
    }

    /// Remove and return every queued message, oldest first.
    pub fn take_all(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().messages)
    }

    /// Whether no message is waiting.
    pub fn is_empty(&self) -> bool {
        self.lock().messages.is_empty()
    }

    /// Refuse every later push; return the messages queued but never taken.
    pub fn close(&self) -> Vec<String> {
        let mut state = self.lock();
        state.closed = true;
        std::mem::take(&mut state.messages)
    }

    /// `true` when a message waits; otherwise close the inbox and return
    /// `false`, in one lock hold, so no push lands between the check and the
    /// close (#12707).
    fn close_unless_pending(&self) -> bool {
        let mut state = self.lock();
        if !state.messages.is_empty() {
            return true;
        }
        state.closed = true;
        false
    }

    fn lock(&self) -> MutexGuard<'_, InboxState> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Closes a loop's [`SteerInbox`] when the run that reads it ends (#12707).
///
/// Why: a drop guard closes the inbox on every exit of `run_with_transcript`
/// — return, early error, timeout — so no path leaves it open.
/// What: on drop, closes the inbox and warns when messages were queued but
/// never read (one sent during a run's last turn).
/// Test: `protocol::tests::send_after_the_loop_exits_is_refused_not_queued`.
pub(super) struct SteerCloseGuard<'a> {
    inbox: Option<&'a SteerInbox>,
    agent: &'a str,
}

impl Drop for SteerCloseGuard<'_> {
    fn drop(&mut self) {
        let Some(inbox) = self.inbox else {
            return;
        };
        let unread = inbox.close().len();
        if unread > 0 {
            tracing::warn!(
                agent = self.agent,
                unread,
                "steering messages arrived after the run's last turn boundary and were not read"
            );
        }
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
    /// included) sees the message only after that call returns. The inbox
    /// serves one run: it closes when the run ends, and a later push is
    /// refused.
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
    /// it (#12707). Called only when the run would otherwise return: with a
    /// turn left and nothing waiting it closes the inbox in the same lock
    /// hold, so a send after this check is refused rather than dropped.
    /// Test: `agent_loop::tests::steering::steer_sent_during_the_final_turn_continues_the_run`,
    /// `protocol::tests::send_after_the_loop_exits_is_refused_not_queued`.
    pub(super) fn steering_pending(&self, turns_left: u32) -> bool {
        turns_left > 1
            && self
                .steer
                .as_ref()
                .is_some_and(SteerInbox::close_unless_pending)
    }

    /// The guard that closes this loop's inbox when the run ends (#12707).
    pub(super) fn steer_close_guard(&self) -> SteerCloseGuard<'_> {
        SteerCloseGuard {
            inbox: self.steer.as_ref(),
            agent: self.agent_name(),
        }
    }
}
