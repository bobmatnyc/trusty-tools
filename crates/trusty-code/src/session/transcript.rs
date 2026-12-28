//! `session.get_transcript`'s response shape (#2058).
//!
//! Why: `SessionRegistry::set_run_outcome` (#2056) already persists a
//! finished execution's turn-by-turn transcript, aggregate token usage, and
//! priced cost onto the `SessionEntry` — this is the M1 cut-line's "inspect
//! transcript" verb, exposing that stored record over the wire without
//! recomputing anything. Kept as its own small file (rather than growing
//! `registry.rs`) so the wire shape has one obvious home and stays decoupled
//! from the registry's storage/locking internals.
//! What: [`TranscriptRecord`] is a plain, `Serialize`+`Deserialize` DTO
//! (#2060: the `Deserialize` half lets `tcode`'s CLI thin client — see
//! `crate::cli_client` — parse `session.get_transcript`'s JSON-RPC result
//! straight back into this type rather than picking fields off a raw
//! `serde_json::Value`): `session_id`,
//! the ordered `turns` (each already `role`/`model`/`text`/`tool_calls`/
//! `usage` — see `crate::run_task::TurnRecord`), the aggregate `usage`, and
//! `cost_usd` exactly as stored (`None` either because pricing was
//! unavailable for the run, or because no run has ever completed on this
//! session — the two cases are indistinguishable here by design, matching
//! `RunReport::cost_usd`'s existing convention). A session that has never
//! run a task returns `turns: []`, `usage` all-zero, `cost_usd: null` — a
//! valid, empty transcript, not an error. `mode` (#2059) is the resolved
//! `HarnessMode` `task.run` set via `SessionRegistry::set_mode` — `None` for
//! the same "never run" case. `compaction_events` (#2349, epic #2343) is the
//! session's `pm_transcript`'s cumulative count of #2308 threshold-compactor
//! fires — `0` for a never-run session, and the field epic #2343's success
//! metric ("500+ turn session with `compaction_events == 0`") reads. (#2350)
//! `goals` is a serialisable snapshot of the session's 5 fixed goal slots at
//! the moment `get_transcript` was called, so a client round-tripping
//! `session.get_transcript` sees the same goal state `session.get_goals`
//! reports, with no separate call needed.
//! Test: `session::registry_tests::get_transcript_*`,
//! `session::registry_tests::get_transcript_round_trips_goal_state`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::agent_loop::{GoalSlot, GoalSource};
use crate::mode::HarnessMode;
use crate::perf::TokenUsage;
use crate::run_task::TurnRecord;
use crate::session::memory_sink::MemoryFailureCategory;

/// Per-session durable-memory degradation status (#2425).
///
/// Why: the turn recorder is fail-open by design — a failed `chat_turn_append`
/// or `memory_remember` is logged and dropped so the turn still completes. That
/// makes a session whose durable history is silently thinning indistinguishable
/// from a healthy one at the operator surface. This is the retained counterpart
/// to those per-turn warnings: `session.get_transcript` reports how much of the
/// session's history failed to land.
/// What: `total_failed_turns` counts every degraded turn for the session's
/// lifetime; `consecutive_failed_turns` is the current streak and resets to `0`
/// on the next durable turn; `latest_failure_category`/`latest_failure_at`
/// describe the most recent degradation in LOGICAL turn order, not arrival
/// order. `unrecorded_outcomes` counts outcomes that could not be folded in at
/// all (see [`super::registry`]'s `record_memory_durability`) — a non-zero
/// value means the three counters above UNDER-report.
/// Every field is `#[serde(default)]`, so a transcript serialised before #2425
/// still deserialises.
/// Test: `registry_tests::memory_durability_retains_counts_resets_streak_and_warns_at_one_and_three`,
/// `registry_tests::outcome_beyond_the_reorder_bound_is_counted_as_unrecorded`,
/// `transcript::tests::old_transcript_json_defaults_memory_durability_status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDurabilityStatus {
    #[serde(default)]
    pub total_failed_turns: u64,
    #[serde(default)]
    pub consecutive_failed_turns: u32,
    #[serde(default)]
    pub latest_failure_category: Option<MemoryFailureCategory>,
    #[serde(default)]
    pub latest_failure_at: Option<DateTime<Utc>>,
    /// Outcomes discarded before they reached the counters above (#2425).
    #[serde(default)]
    pub unrecorded_outcomes: u64,
}

/// A serialisable snapshot of one occupied goal slot, as
/// `TranscriptRecord.goals` and `session.get_goals` (#2350) expose it.
///
/// Why: `agent_loop::goals::GoalSlot` carries the slot's content but not its
/// own index (it lives at a position in `GoalSlots`'s internal array); the
/// wire shape needs the 1-based `slot` alongside the content so a client can
/// refer back to it in a subsequent `session.set_goal`/`session.clear_goal`
/// call without re-deriving the index.
/// What: `slot` (1-based), `text`, `source`, `updated_at` — field-for-field
/// from `GoalSlot` plus the index `GoalSlots::occupied` pairs it with.
/// Test: `session::registry_tests::get_transcript_round_trips_goal_state`,
/// `session::registry_tests::get_goals_returns_operator_and_model_sources`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalSlotRecord {
    pub slot: usize,
    pub text: String,
    pub source: GoalSource,
    pub updated_at: DateTime<Utc>,
}

impl GoalSlotRecord {
    /// Build a `GoalSlotRecord` from an `agent_loop::goals::GoalSlots::occupied`
    /// pair.
    ///
    /// Why: the one place that maps the in-process `GoalSlot` shape onto the
    /// wire DTO, so `session::registry`'s `get_transcript`/`get_goals` can
    /// never independently drift on field mapping.
    /// What: copies `slot`/`text`/`source`/`updated_at` verbatim.
    pub fn from_slot(slot: usize, goal: GoalSlot) -> Self {
        Self {
            slot,
            text: goal.text,
            source: goal.source,
            updated_at: goal.updated_at,
        }
    }
}

/// The full stored run record for one session, as `session.get_transcript`
/// returns it.
///
/// Why: see module docs — this is the read-only DTO wrapping whatever
/// `SessionRegistry::set_run_outcome` last stored (or the all-empty default
/// for a session that has never run a task).
/// What: field-for-field passthrough of `SessionEntry`'s transcript/usage/
/// cost, plus the `session_id` for a self-describing response (the wire
/// method already takes `session_id` as a param, but echoing it back keeps
/// the result self-contained for a caller inspecting the JSON alone).
/// `mode` (#2059) mirrors `Session.mode` — the same field, read at
/// `get_transcript` time. `compaction_events` (#2349) mirrors
/// `agent_loop::Transcript::compaction_events()` on the session's
/// `pm_transcript` — `0` when that transcript has never fired the #2308
/// threshold compactor, or the session has never run. (#2350) `goals` mirrors
/// `session.get_goals` — empty when the session has no `pm_transcript` yet
/// (never run a task) or simply has no goal set.
/// Test: `session::registry_tests::get_transcript_returns_stored_record`,
/// `session::registry_tests::get_transcript_on_never_run_session_is_empty`,
/// `session::registry_tests::get_transcript_reports_compaction_events`,
/// `session::registry_tests::get_transcript_round_trips_goal_state`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptRecord {
    pub session_id: String,
    pub turns: Vec<TurnRecord>,
    pub usage: TokenUsage,
    pub cost_usd: Option<f64>,
    /// (#13775) Some call reported no token counts (#14139: in any mode), so
    /// the counts in `usage` are only a part. Left out of the JSON when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tokens_unknown: bool,
    /// (#13793) Failed calls of the session's runs (#14139: in every mode) that
    /// may have been charged. They are not in `turns`, and one leaves every total unknown.
    /// Left out of the JSON when 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uncertain_calls: u32,
    pub mode: Option<HarnessMode>,
    pub compaction_events: u32,
    #[serde(default)]
    pub goals: Vec<GoalSlotRecord>,
    /// (#2425) Durable-memory degradation status for this session.
    #[serde(default)]
    pub memory_durability: MemoryDurabilityStatus,
}

/// For `skip_serializing_if`, which passes a reference.
fn is_zero(count: &u32) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (#2349) `compaction_events` must round-trip through JSON exactly like
    /// every other field — this is the wire contract every
    /// `session.get_transcript` caller (the CLI thin client, external RPC
    /// clients) relies on.
    #[test]
    fn compaction_events_round_trips_through_json() {
        let record = TranscriptRecord {
            session_id: "s-1".to_string(),
            turns: vec![],
            usage: TokenUsage::default(),
            cost_usd: None,
            tokens_unknown: false,
            uncertain_calls: 0,
            mode: None,
            compaction_events: 7,
            goals: vec![],
            memory_durability: MemoryDurabilityStatus::default(),
        };

        let json = serde_json::to_value(&record).expect("serialize");
        assert_eq!(json["compaction_events"], 7);

        let round_tripped: TranscriptRecord = serde_json::from_value(json).expect("deserialize");
        assert_eq!(round_tripped.compaction_events, 7);
    }

    /// (#2425) A transcript serialised before `memory_durability` existed must
    /// still deserialise — the field is additive, so every `#[serde(default)]`
    /// on it has to hold for the nested struct as well as the outer one.
    #[test]
    fn old_transcript_json_defaults_memory_durability_status() {
        let old = serde_json::json!({
            "session_id": "s-1",
            "turns": [],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0,
                      "cache_read_tokens": 0, "cache_creation_tokens": 0},
            "cost_usd": null,
            "mode": null,
            "compaction_events": 0,
            "goals": []
        });
        let record: TranscriptRecord = serde_json::from_value(old).expect("old transcript");
        assert_eq!(record.memory_durability, MemoryDurabilityStatus::default());
    }
}
