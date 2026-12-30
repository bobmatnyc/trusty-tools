//! Recall order: one palace first, widen after a real miss (mm-T0q, refs
//! #14699).
//!
//! Why: owner direction 2026-12-30 — "fan out is not restricted, it is
//! sequenced. All recall happens on one palace. If a memory is not found,
//! agents can fan out." No owner request is needed to widen; a real miss on
//! the selected palace is. A timeout or an error is not a miss, so it never
//! opens the wider search.
//! What: [`RecallSequence`] remembers, per tm session, the outcome of that
//! session's last single-palace recall. The scope gate tags a Bound caller's
//! `memory_recall` / `memory_recall_deep` with its session
//! ([`SCOPE_SESSION_ARG`], set only by the gate); `tools::dispatch_tool` runs
//! it through [`sequenced`], which records `Failed` before the recall starts and the real
//! outcome when it ends, so a recall that is dropped (timeout, cancelled
//! connection) leaves `Failed`. The gate allows a Bound `memory_recall_all`
//! only when [`RecallSequence::may_widen`] says the last outcome was a miss.
//! Access rights do not change: the widened search still covers only the
//! caller's own and granted palaces. External callers (D73) are not
//! sequenced.
//! Test: `widen_after_a_real_miss_is_allowed_and_narrowed`,
//! `widen_without_a_miss_or_after_a_hit_is_refused_and_audited`,
//! `widen_after_a_timeout_or_an_error_is_refused`,
//! `outcome_of_classifies_hit_miss_and_failure`.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::tools::recall_projection::FIRST_FILTERABLE_LAYER;

/// The argument the gate sets on a Bound caller's single-palace recall: its
/// tm session id. Removed from every caller's arguments first, so only the
/// gate sets it.
pub const SCOPE_SESSION_ARG: &str = "_scope_session";

/// The key a sequenced recall's handler puts on its response: whether a
/// query-scored row cleared the floor, judged past the `top_k` cut, or `null`
/// when that could not be judged (mm-T0r).
/// [`sequenced`] reads it and removes it, so no caller sees it.
pub const SCOPE_QUERY_HIT: &str = "_scope_query_hit";

/// How long a miss keeps the wider search open for the session.
pub const WIDEN_TTL: Duration = Duration::from_secs(10 * 60);

/// The bound on tracked sessions; past it the map is cleared (every session
/// then has to miss again before it widens).
const CAP: usize = 4096;

/// How one single-palace recall ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallOutcome {
    /// At least one result.
    Hit,
    /// Searched with every lane up, and nothing matched.
    Miss,
    /// An error, a timeout, an answer without results, or a search run while
    /// the vector lane was still warming: not evidence of a miss.
    Failed,
}

/// The last recall outcome per tm session.
#[derive(Debug, Default)]
pub struct RecallSequence {
    last: parking_lot::Mutex<HashMap<String, (Instant, RecallOutcome)>>,
}

impl RecallSequence {
    /// Record `outcome` as `session`'s latest recall.
    pub fn record(&self, session: &str, outcome: RecallOutcome) {
        let mut last = self.last.lock();
        if last.len() >= CAP && !last.contains_key(session) {
            last.clear();
        }
        last.insert(session.to_string(), (Instant::now(), outcome));
    }

    /// Whether `session` may widen: its latest recall was a [`RecallOutcome::Miss`]
    /// no older than [`WIDEN_TTL`].
    ///
    /// What: no record, a hit, a failure, or a stale miss is `false`.
    /// Test: `widen_without_a_miss_or_after_a_hit_is_refused_and_audited`.
    pub fn may_widen(&self, session: &str) -> bool {
        matches!(
            self.last.lock().get(session),
            Some((at, RecallOutcome::Miss)) if at.elapsed() < WIDEN_TTL
        )
    }
}

/// The session the gate tagged this recall with, if any.
pub fn tagged_session(args: &Value) -> Option<String> {
    args.get(SCOPE_SESSION_ARG)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Classify one recall's result.
///
/// Why: Architect ruling 2026-12-30 14:26Z (mm-T0r) — a miss is an empty
/// result after the floor recall already applies; no new threshold. The
/// response already leaves out every row below that floor and counts them in
/// `dropped_below_floor` (`tools::recall_projection::apply_score_floor`,
/// `tools::recall_exact::cut`). What it still carries outside the floor are
/// the always-on L0 identity and L1 essential rows, which every recall returns
/// whatever the query (`engine::retrieval::layers::retrieve_l0_l1`), so they
/// are no evidence the memory was found.
/// mm-T0r (delta critic MEDIUM): with a small `top_k` those rows can fill
/// every slot and hide a lane hit, so the handler also reports
/// [`SCOPE_QUERY_HIT`], judged past the cut (`tools::recall_widen_probe`);
/// `null` there means that look failed, which is `Failed`.
/// What: an error is `Failed`. A `results` array is `Hit` when
/// [`SCOPE_QUERY_HIT`] is `true` or a row is query-scored (layer
/// [`FIRST_FILTERABLE_LAYER`] or up, or a row with no layer).
/// One with none — empty, or only L0/L1 rows — is `Miss` when `lanes_ready`
/// (the vector lane was up when the recall started), else `Failed`. A
/// response with no `results` array (the palace index a call without a
/// palace gets) is `Failed`.
/// Test: `outcome_of_classifies_hit_miss_and_failure`,
/// `every_row_below_the_floor_is_a_miss_and_one_above_is_a_hit`,
/// `a_top_k_one_hit_behind_the_identity_row_does_not_widen`.
pub fn outcome_of(result: &anyhow::Result<Value>, lanes_ready: bool) -> RecallOutcome {
    let Ok(value) = result else {
        return RecallOutcome::Failed;
    };
    let query_scored = |row: &Value| {
        row.get("layer")
            .and_then(Value::as_u64)
            .is_none_or(|layer| layer >= u64::from(FIRST_FILTERABLE_LAYER))
    };
    // mm-T0r: `null` means the handler's look past the cut failed.
    if value.get(SCOPE_QUERY_HIT).is_some_and(Value::is_null) {
        return RecallOutcome::Failed;
    }
    let hit_before_cut = value.get(SCOPE_QUERY_HIT).and_then(Value::as_bool) == Some(true);
    match value.get("results").and_then(Value::as_array) {
        Some(results) if hit_before_cut || results.iter().any(query_scored) => RecallOutcome::Hit,
        Some(_) if lanes_ready => RecallOutcome::Miss,
        _ => RecallOutcome::Failed,
    }
}

/// Run one single-palace recall for `session`, recording its outcome.
///
/// Why: a recall that never finishes must not leave an earlier miss standing.
/// What: records `Failed` first, awaits `recall`, then records
/// [`outcome_of`] its result, and removes [`SCOPE_QUERY_HIT`] from it.
/// Dropped before the end, the record stays `Failed`.
/// Test: `widen_after_a_timeout_or_an_error_is_refused`.
pub async fn sequenced<F>(
    sequence: &RecallSequence,
    session: &str,
    lanes_ready: bool,
    recall: F,
) -> anyhow::Result<Value>
where
    F: Future<Output = anyhow::Result<Value>>,
{
    sequence.record(session, RecallOutcome::Failed);
    let mut result = recall.await;
    sequence.record(session, outcome_of(&result, lanes_ready));
    if let Ok(Value::Object(response)) = &mut result {
        response.remove(SCOPE_QUERY_HIT);
    }
    result
}
