//! The debounced `PendingDecision` push with a masked pane tail (#11065
//! phase 5, AC4).
//!
//! Why: a tmux pane changes many times while a decision prompt sits on it,
//! and the actor used to post one `PendingDecision` per change. The owner's
//! ruling: post when new lines exist and none were added for ~5 s.
//! What: [`PanePush`] holds at most one armed push: the decision, the masked
//! tail of the latest pane, and a deadline. Each new pane while a decision is
//! pending re-arms it; a pane that clears the decision disarms it; the
//! actor's `select!` fires it at the deadline. The push is a plain value in
//! the actor loop, so no task or timer outlives the actor.
//! Test: `a_burst_of_pane_updates_posts_one_masked_decision_11065`,
//! `a_quiet_pane_posts_nothing_more_11065`,
//! `a_decision_cleared_inside_the_window_posts_nothing_11065`.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::RwLock;
use tokio::time::{Duration, Instant};
use trusty_architect::dashboard::views::pane_tail::masked_tail;

use super::event::{DecisionPaneTail, SessionEvent};
use super::id::ControlSessionId;
use super::state::SessionMetadata;

// #11065: the owner's quiet period; a push posts only after this long with
// no new pane lines.
pub const PANE_PUSH_QUIET: Duration = Duration::from_secs(5);

// #11065: the most masked lines a push carries, the pane view's default
// (`trusty_architect::dashboard::views::pane::DEFAULT_LINES`). The armed
// push holds only this tail, never the raw pane.
pub const PANE_PUSH_TAIL_LINES: usize = 40;

/// The one armed push: what posts when the deadline passes.
struct Armed {
    prompt: String,
    proposed_default: Option<String>,
    tail: DecisionPaneTail,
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

    /// Why: a new pane while a decision is pending restarts the quiet period.
    /// What: reads the decision the parse layer left in `metadata`; with one
    /// pending, re-arms with the masked tail of `raw` and a deadline
    /// [`PANE_PUSH_QUIET`] from now; with none, disarms. `raw` is dropped
    /// here; only its masked tail is kept.
    /// Test: `a_burst_of_pane_updates_posts_one_masked_decision_11065`,
    /// `a_decision_cleared_inside_the_window_posts_nothing_11065`.
    pub(crate) async fn on_output(&mut self, metadata: &Arc<RwLock<SessionMetadata>>, raw: &str) {
        let (prompt, proposed_default) = {
            let m = metadata.read().await;
            (m.pending_decision.clone(), m.proposed_default.clone())
        };
        let Some(prompt) = prompt else {
            self.armed = None;
            return;
        };
        let (lines, truncated) = masked_tail(raw, PANE_PUSH_TAIL_LINES);
        self.armed = Some(Armed {
            prompt,
            proposed_default,
            tail: DecisionPaneTail { lines, truncated },
            deadline: Instant::now() + PANE_PUSH_QUIET,
        });
    }

    /// Why: the quiet period passed; the armed push posts once.
    /// What: takes the armed push, leaving none, as a
    /// [`SessionEvent::PendingDecision`] stamped `ts`.
    /// Test: `a_quiet_pane_posts_nothing_more_11065`.
    pub(crate) fn fire(
        &mut self,
        session_id: &ControlSessionId,
        ts: DateTime<Utc>,
    ) -> Option<SessionEvent> {
        self.armed.take().map(|a| SessionEvent::PendingDecision {
            session_id: session_id.clone(),
            prompt: a.prompt,
            proposed_default: a.proposed_default,
            ts,
            pane_tail: Some(a.tail),
        })
    }
}
