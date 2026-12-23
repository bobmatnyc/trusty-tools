//! The S2b slots' wire shapes and the approval log (#12518).
//!
//! Why: goals, todos, approvals and the context budget are the working state
//! a pane shows; each gets its own slot (design
//! `docs/design/tc-durable-session-design.md`, section 2 and the S2b row).
//! What: the JSON each slot holds, the per-session `ApprovalLog` the store
//! keeps for tracked sessions, and `RestoredSlots`, what a restore read back.
//! A child module of `session::durable`, so it reaches `Tracked`.
//! Test: `session::durable_s2b_tests::goals_todos_approvals_and_budget_survive_a_restart`.

use std::collections::VecDeque;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{DurableStore, SlotAspect, slot_key};
use crate::events::{ContextBudgetSnapshot, TodoItem};
use crate::session::transcript::GoalSlotRecord;

/// How many resolved approvals the `/approvals` slot keeps as an audit tail.
pub(crate) const APPROVAL_AUDIT_TAIL: usize = 20;

/// The decision a pending approval reads after a restart: the tool call it
/// guarded died with the process (design section 4).
pub(crate) const EXPIRED_DECISION: &str = "expired";

/// One agent's checklist in the `/todos` slot, in roster order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TodoRow {
    pub agent_id: String,
    pub name: String,
    pub items: Vec<TodoItem>,
}

/// A permission request still waiting for an answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingApproval {
    pub request_id: String,
    pub agent: String,
    pub agent_id: String,
    pub tool: String,
    pub subject: String,
    pub rule: String,
    pub at: DateTime<Utc>,
}

/// A request that reached a decision (audit only; never authority).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ResolvedApproval {
    pub request_id: String,
    pub tool: String,
    pub decision: String,
    pub source: String,
    pub at: DateTime<Utc>,
}

/// The `/approvals` slot: pending requests plus the last
/// `APPROVAL_AUDIT_TAIL` decisions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ApprovalLog {
    pub pending: Vec<PendingApproval>,
    pub resolved: VecDeque<ResolvedApproval>,
}

impl ApprovalLog {
    fn resolve(&mut self, request_id: &str, decision: &str, source: &str) {
        let tool = self
            .pending
            .iter()
            .position(|p| p.request_id == request_id)
            .map(|i| self.pending.remove(i).tool)
            .unwrap_or_default();
        self.resolved.push_back(ResolvedApproval {
            request_id: request_id.to_string(),
            tool,
            decision: decision.to_string(),
            source: source.to_string(),
            at: Utc::now(),
        });
        while self.resolved.len() > APPROVAL_AUDIT_TAIL {
            self.resolved.pop_front();
        }
    }

    /// Expire every pending request; returns them (a restart re-asks none).
    pub(crate) fn expire_pending(&mut self, source: &str) -> Vec<PendingApproval> {
        let pending = self.pending.clone();
        for p in &pending {
            self.resolve(&p.request_id, EXPIRED_DECISION, source);
        }
        pending
    }
}

/// What a restore read from the S2b slots.
#[derive(Debug, Default)]
pub(crate) struct RestoredSlots {
    pub goals: Vec<GoalSlotRecord>,
    pub todos: Vec<TodoRow>,
    pub approvals: ApprovalLog,
    pub budget: Option<ContextBudgetSnapshot>,
    /// A slot was present but did not decode; it was skipped.
    pub undecodable: bool,
}

impl RestoredSlots {
    /// Decode session `id`'s S2b slots out of a listing's live rows. A slot
    /// that fails to decode is skipped and flagged, never fatal: only the
    /// `/record` slot decides whether a session exists.
    pub(crate) fn decode(id: &str, slots: &[(String, String)]) -> Self {
        let mut out = Self::default();
        let find = |aspect| {
            let key = slot_key(id, aspect);
            slots
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, c)| c.as_str())
        };
        fn take<T: for<'de> Deserialize<'de>>(raw: Option<&str>, bad: &mut bool) -> Option<T> {
            let parsed = serde_json::from_str(raw?).ok();
            *bad |= parsed.is_none();
            parsed
        }
        let mut bad = false;
        out.goals = take(find(SlotAspect::Goals), &mut bad).unwrap_or_default();
        out.todos = take(find(SlotAspect::Todos), &mut bad).unwrap_or_default();
        out.approvals = take(find(SlotAspect::Approvals), &mut bad).unwrap_or_default();
        out.budget = take(find(SlotAspect::Budget), &mut bad);
        out.undecodable = bad;
        out
    }
}

impl DurableStore {
    /// Log a new pending approval for a tracked `id`; the `/approvals` JSON.
    pub(crate) fn approval_requested(&self, id: &str, pending: PendingApproval) -> Option<Value> {
        let mut tracked = self.lock();
        let log = &mut tracked.get_mut(id)?.approvals;
        log.pending.push(pending);
        serde_json::to_value(&*log).ok()
    }

    /// Log a decision for a tracked `id`; the `/approvals` JSON.
    pub(crate) fn approval_resolved(
        &self,
        id: &str,
        request_id: &str,
        decision: &str,
        source: &str,
    ) -> Option<Value> {
        let mut tracked = self.lock();
        let log = &mut tracked.get_mut(id)?.approvals;
        log.resolve(request_id, decision, source);
        serde_json::to_value(&*log).ok()
    }

    /// Seed a just-restored `id`'s approval log (its pending entries already
    /// expired) and keep its restored goals until a transcript takes them.
    pub(crate) fn seed_restored(
        &self,
        id: &str,
        approvals: ApprovalLog,
        goals: Vec<GoalSlotRecord>,
    ) {
        if let Some(t) = self.lock().get_mut(id) {
            t.approvals = approvals;
            t.restored_goals = (!goals.is_empty()).then_some(goals);
        }
    }

    /// The restored goals of `id` not yet applied to a transcript.
    pub(crate) fn restored_goals(&self, id: &str) -> Option<Vec<GoalSlotRecord>> {
        self.lock().get(id).and_then(|t| t.restored_goals.clone())
    }

    /// Take the restored goals of `id`, once, to seed its transcript.
    pub(crate) fn take_restored_goals(&self, id: &str) -> Option<Vec<GoalSlotRecord>> {
        self.lock()
            .get_mut(id)
            .and_then(|t| t.restored_goals.take())
    }
}
