//! `SessionRegistry`'s goals/todos/approvals/budget slot hooks (#12518, S2b).
//! A child module of `registry`, so it reaches `SessionEntry` and `lock`.
//!
//! Why: the working state a pane shows must survive a restart (design
//! `docs/design/tc-durable-session-design.md`, section 6, S2b row).
//! What: `stage_durable_*` stage a tracked session's slot from its current
//! state; `durable_approval_*` keep its approval log; `apply_restored_rows`
//! and `finish_restored_state` put a restored session's state back: todo
//! rows idle, budget and floor, goals held until a transcript takes them,
//! and each pending approval expired (an `expired` decision on the event
//! stream). Remembered grants are not state here and are never restored.
//! Test: `session::durable_s2b_tests::goals_todos_approvals_and_budget_survive_a_restart`,
//! `session::durable_s2b_tests::restored_goals_seed_the_next_runs_transcript`.

use crate::agent_loop::GoalSlot;
use crate::session::durable::{
    DurableStore, EXPIRED_DECISION, PendingApproval, RestoredSlots, SlotAspect, TodoRow,
};
use crate::session::transcript::GoalSlotRecord;

use super::goal_ops::goal_records;
use super::*;

/// The `source` of a decision a restart made: the request's process died.
const RESTART_SOURCE: &str = "restart";

impl SessionRegistry {
    /// The durable store, when `id` is a tracked (managed) session.
    fn tracked_store(&self, id: &str) -> Option<&Arc<DurableStore>> {
        self.durable.as_ref().filter(|store| store.is_tracked(id))
    }

    /// Stage `id`'s `/goals` slot. A session with no transcript has no goal
    /// state to write, so nothing is staged (its restored goals stay put).
    pub(super) fn stage_durable_goals(&self, id: &str) {
        let Some(store) = self.tracked_store(id) else {
            return;
        };
        let goals = match self.lock().get(id) {
            Some(entry) if entry.pm_transcript.is_some() => goal_records(entry),
            _ => return,
        };
        store.stage(id, SlotAspect::Goals, &json!(goals));
    }

    /// Stage `id`'s `/todos` slot: every roster row holding a checklist.
    pub(super) fn stage_durable_todos(&self, id: &str) {
        let Some(store) = self.tracked_store(id) else {
            return;
        };
        let Some(rows) = self.lock().get(id).map(|entry| {
            entry
                .agents
                .iter()
                .filter(|a| !a.todos.is_empty())
                .map(|a| TodoRow {
                    agent_id: a.agent_id.clone(),
                    name: a.name.clone(),
                    items: a.todos.clone(),
                })
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        store.stage(id, SlotAspect::Todos, &json!(rows));
    }

    /// Stage `id`'s `/budget` slot: the last snapshot with its floor.
    pub(super) fn stage_durable_budget(&self, id: &str) {
        let Some(store) = self.tracked_store(id) else {
            return;
        };
        let snapshot = self.lock().get(id).and_then(|entry| entry.context_budget);
        if let Some(snapshot) = snapshot {
            store.stage(id, SlotAspect::Budget, &json!(snapshot));
        }
    }

    /// Log a pending approval of `id` and stage its `/approvals` slot.
    pub(super) fn durable_approval_requested(&self, id: &str, pending: PendingApproval) {
        if let Some(store) = self.tracked_store(id)
            && let Some(log) = store.approval_requested(id, pending)
        {
            store.stage(id, SlotAspect::Approvals, &log);
        }
    }

    /// Log a decision on `id` and stage its `/approvals` slot.
    pub(super) fn durable_approval_resolved(
        &self,
        id: &str,
        request_id: &str,
        decision: &str,
        source: &str,
    ) {
        if let Some(store) = self.tracked_store(id)
            && let Some(log) = store.approval_resolved(id, request_id, decision, source)
        {
            store.stage(id, SlotAspect::Approvals, &log);
        }
    }

    /// Put restored todo rows (idle: nothing runs after a restart) and the
    /// budget with its floor onto a fresh entry.
    pub(super) fn apply_restored_rows(entry: &mut SessionEntry, state: &RestoredSlots) {
        entry.agents = state
            .todos
            .iter()
            .map(|row| AgentRosterState {
                agent_id: row.agent_id.clone(),
                name: row.name.clone(),
                running: false,
                todos: row.items.clone(),
            })
            .collect();
        if let Some(budget) = state.budget {
            entry.context_floor.low_water_mark = budget.working_context_pct_low_water_mark;
            entry.context_floor.sample_count = budget.working_context_pct_sample_count;
            entry.context_budget = Some(budget);
        }
    }

    /// After a tracked restore: expire `id`'s pending approvals (each gets an
    /// `expired` decision on the event stream), keep its goals for the next
    /// transcript, and stage the updated approval log. Returns how many
    /// approvals expired.
    pub(super) fn finish_restored_state(
        &self,
        store: &Arc<DurableStore>,
        id: &str,
        state: RestoredSlots,
    ) -> usize {
        let mut approvals = state.approvals;
        let expired = approvals.expire_pending(RESTART_SOURCE);
        let log = json!(approvals);
        store.seed_restored(id, approvals, state.goals);
        for p in &expired {
            self.record(
                id,
                Event::PermissionResolved {
                    session_id: id.to_string(),
                    request_id: p.request_id.clone(),
                    agent: p.agent.clone(),
                    agent_id: p.agent_id.clone(),
                    decision: EXPIRED_DECISION.to_string(),
                    source: RESTART_SOURCE.to_string(),
                },
            );
        }
        if !expired.is_empty() {
            store.stage(id, SlotAspect::Approvals, &log);
        }
        expired.len()
    }

    /// `id`'s restored goals not yet applied to a transcript.
    pub(super) fn restored_goals(&self, id: &str) -> Option<Vec<GoalSlotRecord>> {
        self.durable
            .as_ref()
            .and_then(|store| store.restored_goals(id))
    }

    /// Seed a just-built transcript of `id` with its restored goals, once.
    pub(super) fn apply_restored_goals(&self, id: &str, transcript: &Transcript) {
        let Some(goals) = self
            .durable
            .as_ref()
            .and_then(|s| s.take_restored_goals(id))
        else {
            return;
        };
        let handle = transcript.goals_handle();
        let mut slots = handle.lock().unwrap_or_else(|p| p.into_inner());
        for g in goals {
            let goal = GoalSlot {
                text: g.text,
                source: g.source,
                updated_at: g.updated_at,
            };
            // A slot index out of range was written by no tcode; skip it.
            let _ = slots.restore_slot(g.slot, goal);
        }
    }
}
