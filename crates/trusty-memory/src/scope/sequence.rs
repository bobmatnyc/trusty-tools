//! Recall order: one palace first, widen after a real miss (refs
//! #14699).
//!
//! Why: recall is sequenced, not restricted (#14699). All recall starts on one
//! palace. If a memory is not found, agents can fan out. No request is needed
//! to widen; a real miss on the selected palace is. A timeout or an error is
//! not a miss, so it never opens the wider search.
//! What: [`RecallSequence`] remembers, per tm session, the outcome of that
//! session's newest-STARTED single-palace recall (#14954). The scope gate tags a Bound caller's
//! `memory_recall` / `memory_recall_deep` with its session
//! ([`SCOPE_SESSION_ARG`], set only by the gate); `tools::dispatch_tool` runs
//! it through [`sequenced`], which records `Failed` before the recall starts
//! and the real outcome when it ends, so a recall that is dropped (timeout,
//! cancelled connection) leaves `Failed`. The gate allows a Bound
//! `memory_recall_all` only when [`RecallSequence::may_widen`] says the last
//! outcome was a miss. Access rights do not change: the widened search still
//! covers only the caller's own and granted palaces. External callers are not
//! sequenced.
//! Test: `widen_after_a_real_miss_is_allowed_and_narrowed`,
//! `widen_without_a_miss_or_after_a_hit_is_refused_and_audited`,
//! `widen_after_a_timeout_or_an_error_is_refused`,
//! `outcome_of_classifies_hit_miss_and_failure`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::tools::recall_projection::FIRST_FILTERABLE_LAYER;

/// The argument the gate sets on a Bound caller's single-palace recall: its
/// tm session id. Removed from every caller's arguments first, so only the
/// gate sets it.
pub const SCOPE_SESSION_ARG: &str = "_scope_session";

/// The key a sequenced recall's handler puts on its response: whether a
/// query match cleared the floor before the `top_k` cut (#14699).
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

/// The newest-started recall per tm session and that recall's outcome.
///
/// Why (#14954): outcomes used to be keyed by completion, so a slow recall
/// that started first and finished last overwrote a newer hit, and an older
/// miss landing after a newer recall was abandoned reopened the widen.
/// What: each recall takes a [`RecallTicket`] from [`Self::begin`], which
/// stamps it as the session's newest start and records `Failed`.
/// [`Self::finish`] applies an outcome only while its ticket is still the
/// newest start, so only the caller's newest recall decides the widen.
/// Test: `a_late_miss_after_a_newer_hit_does_not_open_the_widen`,
/// `an_abandoned_recall_does_not_let_an_older_miss_open_the_widen`,
/// `a_miss_by_the_newest_recall_opens_the_widen`.
#[derive(Debug, Default)]
pub struct RecallSequence {
    last: parking_lot::Mutex<HashMap<String, Latest>>,
    starts: AtomicU64,
}

/// The newest-started recall of one session and its outcome so far.
#[derive(Debug, Clone, Copy)]
struct Latest {
    /// The start stamp of the newest-started recall.
    started: u64,
    /// When `outcome` was recorded.
    at: Instant,
    /// `Failed` until that recall finishes.
    outcome: RecallOutcome,
}

/// One started recall's claim on its session's outcome (#14954).
#[derive(Debug)]
#[must_use = "a recall that never finishes leaves its session at Failed"]
pub struct RecallTicket {
    session: String,
    started: u64,
}

impl RecallSequence {
    /// Start a recall for `session`: it becomes the newest, at `Failed`.
    pub fn begin(&self, session: &str) -> RecallTicket {
        // #14954: a strictly increasing start stamp orders recalls by start.
        let started = self.starts.fetch_add(1, Ordering::Relaxed) + 1;
        let mut last = self.last.lock();
        if last.len() >= CAP && !last.contains_key(session) {
            last.clear();
        }
        last.insert(
            session.to_string(),
            Latest {
                started,
                at: Instant::now(),
                outcome: RecallOutcome::Failed,
            },
        );
        RecallTicket {
            session: session.to_string(),
            started,
        }
    }

    /// Record `outcome` for `ticket`'s recall, if it is still the newest start.
    ///
    /// What: a recall that started before the session's newest one changes
    /// nothing (#14954); nor does one whose record the cap cleared.
    pub fn finish(&self, ticket: RecallTicket, outcome: RecallOutcome) {
        let mut last = self.last.lock();
        if let Some(latest) = last.get_mut(&ticket.session)
            && latest.started == ticket.started
        {
            latest.at = Instant::now();
            latest.outcome = outcome;
        }
    }

    /// Record `outcome` as `session`'s newest recall, started and finished now.
    pub fn record(&self, session: &str, outcome: RecallOutcome) {
        let ticket = self.begin(session);
        self.finish(ticket, outcome);
    }

    /// Whether `session` may widen: its newest-started recall finished as a
    /// [`RecallOutcome::Miss`] no older than [`WIDEN_TTL`].
    ///
    /// What: no record, a hit, a failure, a recall still running, or a stale
    /// miss is `false`.
    /// Test: `widen_without_a_miss_or_after_a_hit_is_refused_and_audited`.
    pub fn may_widen(&self, session: &str) -> bool {
        matches!(
            self.last.lock().get(session),
            Some(Latest { at, outcome: RecallOutcome::Miss, .. }) if at.elapsed() < WIDEN_TTL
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
/// Why: see #14699 — a miss is an empty result after the floor recall already
/// applies; no new threshold. The response already leaves out every row below
/// that floor and counts them in `dropped_below_floor`
/// (`tools::recall_projection::apply_score_floor`, `tools::recall_exact::cut`).
/// See #14699: `results` holds the query matches, at most `top_k`, and the
/// always-on L0 identity and L1 essential rows ride apart in `context`, so they
/// take no slot and are no evidence the memory was found. The user-scope
/// rulings join `results` at layer 1 and are not counted as a hit either. A
/// lifted ruling can take the one slot of a `top_k = 1` recall, so the handler
/// also reports [`SCOPE_QUERY_HIT`], judged in the same pass on the match set
/// it cuts `results` from.
/// What: an error is `Failed`. A `results` array is `Hit` when
/// [`SCOPE_QUERY_HIT`] is `true` or a row is query-scored (layer
/// [`FIRST_FILTERABLE_LAYER`] or up, or a row with no layer).
/// One with none — empty, or only layer-1 rulings — is `Miss` when `lanes_ready`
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
    let hit_before_cut = value.get(SCOPE_QUERY_HIT).and_then(Value::as_bool) == Some(true);
    match value.get("results").and_then(Value::as_array) {
        Some(results) if hit_before_cut || results.iter().any(query_scored) => RecallOutcome::Hit,
        Some(_) if lanes_ready => RecallOutcome::Miss,
        _ => RecallOutcome::Failed,
    }
}

/// Run one single-palace recall for `session`, recording its outcome.
///
/// Why: a recall that never finishes must not leave an earlier miss standing,
/// and a recall that a newer one overtook must not decide the widen (#14954).
/// What: takes a [`RecallTicket`] ([`RecallSequence::begin`], `Failed`), awaits
/// `recall`, then finishes the ticket with [`outcome_of`] its result, and
/// removes [`SCOPE_QUERY_HIT`] from it. Dropped before the end, the record
/// stays `Failed`; a completion after a newer start changes nothing.
/// Test: `widen_after_a_timeout_or_an_error_is_refused`,
/// `a_late_miss_after_a_newer_hit_does_not_open_the_widen`.
pub async fn sequenced<F>(
    sequence: &RecallSequence,
    session: &str,
    lanes_ready: bool,
    recall: F,
) -> anyhow::Result<Value>
where
    F: Future<Output = anyhow::Result<Value>>,
{
    // #14954: the ticket, not completion order, decides whose outcome counts.
    let ticket = sequence.begin(session);
    let mut result = recall.await;
    sequence.finish(ticket, outcome_of(&result, lanes_ready));
    if let Ok(Value::Object(response)) = &mut result {
        response.remove(SCOPE_QUERY_HIT);
    }
    result
}
