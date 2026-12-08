//! The debounced `PendingDecision` push with a masked pane tail (#11065
//! phase 5, AC4).
//!
//! Why: a tmux pane changes many times while a decision prompt sits on it,
//! and the actor used to post one `PendingDecision` per change. The owner's
//! ruling: post when new lines exist and none were added for ~5 s.
//! What: [`PanePush`] holds at most one armed push: the decision, the masked
//! tail of the latest pane, when the decision first armed, and a deadline.
//! A pane whose own parse is a decision re-arms it; any other pane disarms
//! it. The deadline is the quiet period from the latest pane, capped at the
//! maximum wait from the first arm. The actor's `select!` fires it at the
//! deadline. The push is a plain value in the actor loop, so no task or
//! timer outlives the actor.
//! Test: `a_burst_of_pane_updates_posts_one_masked_decision_11065`,
//! `a_quiet_pane_posts_nothing_more_11065`,
//! `a_decision_cleared_inside_the_window_posts_nothing_11065`,
//! `an_unparsed_pane_after_a_decision_posts_nothing_11065`,
//! `an_auth_prompt_after_a_decision_posts_nothing_11065`,
//! `a_pane_that_never_goes_quiet_posts_by_the_max_wait_11065`.

use chrono::{DateTime, Utc};
use tokio::time::{Duration, Instant};
use trusty_architect::dashboard::views::pane_tail::masked_tail;

use super::event::{DecisionPaneTail, SessionEvent};
use super::id::ControlSessionId;

// #11065: the owner's quiet period; a push posts only after this long with
// no new pane lines.
pub const PANE_PUSH_QUIET: Duration = Duration::from_secs(5);

// #11065: the longest a decision waits for a quiet pane. The tmux backend
// emits on every changed capture (~200 ms), so a busy pane would otherwise
// hold the decision back forever.
pub const PANE_PUSH_MAX_WAIT: Duration = Duration::from_secs(30);

// #11065: the most masked lines a push carries, the pane view's default
// (`trusty_architect::dashboard::views::pane::DEFAULT_LINES`). The armed
// push holds only this tail, never the raw pane.
pub const PANE_PUSH_TAIL_LINES: usize = 40;

/// The one armed push: what posts when the deadline passes.
struct Armed {
    prompt: String,
    proposed_default: Option<String>,
    tail: DecisionPaneTail,
    /// When this prompt first armed; kept across re-arms with the same prompt.
    first_armed: Instant,
    /// The wall-clock time of `first_armed`, posted as the event's `ts`.
    first_armed_at: DateTime<Utc>,
    deadline: Instant,
}

/// The actor's debounced `PendingDecision` push; see the module docs.
#[derive(Default)]
pub(crate) struct PanePush {
    armed: Option<Armed>,
}

impl PanePush {
    /// The armed deadline, `None` when nothing waits to post.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.armed.as_ref().map(|a| a.deadline)
    }

    /// Drops any armed push; the auth branch calls this (#11065).
    pub(crate) fn disarm(&mut self) {
        self.armed = None;
    }

    /// Why: a new pane restarts the quiet period while it still shows a
    /// decision, and cancels the push when it does not.
    /// What: `decision` is the CURRENT pane's parse (`Some((prompt,
    /// default))` for a decision prompt). `None` disarms. `Some` re-arms with
    /// the masked tail of `raw`; the first-armed instant is kept when the
    /// prompt is unchanged, and the deadline is `min(now + PANE_PUSH_QUIET,
    /// first_armed + PANE_PUSH_MAX_WAIT)`. `raw` is dropped here; only its
    /// masked tail is kept.
    /// Test: `a_burst_of_pane_updates_posts_one_masked_decision_11065`,
    /// `an_unparsed_pane_after_a_decision_posts_nothing_11065`,
    /// `a_pane_that_never_goes_quiet_posts_by_the_max_wait_11065`.
    pub(crate) fn on_output(&mut self, decision: Option<(String, Option<String>)>, raw: &str) {
        let Some((prompt, proposed_default)) = decision else {
            self.armed = None;
            return;
        };
        let now = Instant::now();
        let (first_armed, first_armed_at) = match self.armed.take() {
            Some(a) if a.prompt == prompt => (a.first_armed, a.first_armed_at),
            _ => (now, Utc::now()),
        };
        let (lines, truncated) = masked_tail(raw, PANE_PUSH_TAIL_LINES);
        self.armed = Some(Armed {
            prompt,
            proposed_default,
            tail: DecisionPaneTail { lines, truncated },
            first_armed,
            first_armed_at,
            deadline: (now + PANE_PUSH_QUIET).min(first_armed + PANE_PUSH_MAX_WAIT),
        });
    }

    /// Why: the quiet period (or the maximum wait) passed; the armed push
    /// posts once.
    /// What: takes the armed push, leaving none, as a
    /// [`SessionEvent::PendingDecision`] stamped with the time the prompt
    /// first armed.
    /// Test: `a_quiet_pane_posts_nothing_more_11065`,
    /// `a_pane_that_never_goes_quiet_posts_by_the_max_wait_11065`.
    pub(crate) fn fire(&mut self, session_id: &ControlSessionId) -> Option<SessionEvent> {
        self.armed.take().map(|a| SessionEvent::PendingDecision {
            session_id: session_id.clone(),
            prompt: a.prompt,
            proposed_default: a.proposed_default,
            ts: a.first_armed_at,
            pane_tail: Some(a.tail),
        })
    }
}
