//! `SessionRegistry::get_transcript` (#2058), split out of `registry.rs` for
//! the 500-SLOC cap — a child module of `registry` (declared via
//! `#[path = ...] mod transcript_ops;`), so it keeps full access to
//! `SessionRegistry`'s private `lock` helper and `SessionEntry`'s private
//! fields exactly as if the method were still defined there.
//!
//! Why: #2425 added `SessionEntry::memory_durability`/`memory_outcomes` and the
//! reconciler module declaration, which pushed `registry.rs` over its cap. This
//! projection is the natural thing to move: it reads `SessionEntry` and builds
//! a DTO, touching none of the registry's own state machine.
//! What: [`SessionRegistry::get_transcript`], and (#13775)
//! `SessionRegistry::note_unknown_totals`, which decides what it leaves out.
//! Test: `registry_tests::get_transcript_*`.

use super::*;
use crate::session::transcript::TranscriptRecord;

impl SessionRegistry {
    /// Note which totals the calls of one run on `model` leave open (#13775).
    ///
    /// Why: [`Self::set_run_outcome`] adds up numbers. A call without usage
    /// counts as zero there, and a model without a price costs what a relative
    /// does.
    /// What: a run with a call `cut_off` (#14139: the PM's or a coder's) leaves
    /// both totals open, and so
    /// does one with `uncertain` failed calls that may have been charged, which
    /// are added to the record (#13793). A run without any call used nothing, so
    /// it leaves them known. An open total
    /// stays open for the rest of the session, since the totals cover all its
    /// runs. An unknown `id` is a no-op. A normal run (#14139) passes no
    /// `turns`, since [`Self::set_run_outcome`] already checks them.
    /// Test: `task::micro_tests::context::an_unknown_total_is_not_recorded_as_a_figure`,
    /// `task::micro_tests::context::a_later_run_does_not_make_an_unknown_total_known`,
    /// `task::micro_tests::context::a_run_without_a_reply_has_unknown_totals`,
    /// `task::micro_tests::context::a_call_cut_off_by_the_deadline_leaves_the_totals_unknown`,
    /// `task::micro_tests::context::failed_calls::a_run_that_sent_nothing_has_known_zero_totals`,
    /// `task::executor::tests::spawn_task_run_deadline_exceeded_is_distinct_and_preserves_usage`,
    /// `task::executor::tests::a_deadline_during_a_delegated_coders_call_leaves_the_totals_unknown`,
    /// `task::executor::tests::a_failed_then_retried_call_in_normal_mode_leaves_the_totals_unknown`.
    pub(crate) fn note_unknown_totals(
        &self,
        id: &str,
        turns: &[TurnRecord],
        model: &str,
        cut_off: bool,
        uncertain: u32,
    ) {
        let open = cut_off || uncertain > 0;
        if let Some(entry) = self.lock().get_mut(id) {
            entry.uncertain_calls = entry.uncertain_calls.saturating_add(uncertain);
            entry.tokens_unknown |= open || turns.iter().any(|turn| !turn.usage.is_counted());
            entry.cost_unknown |= open || turns.iter().any(|turn| !turn.usage.is_priced(model));
        }
    }

    /// `session.get_transcript`: fetch the stored run record for a session
    /// (#2058).
    ///
    /// Why: [`Self::set_run_outcome`] populates the storage; this is its read
    /// counterpart — the M1 cut-line's "inspect transcript" verb. A never-run
    /// session is a valid, empty transcript, not an error: `SessionEntry`'s
    /// `transcript`/`usage`/`cost_usd` fields already default to
    /// empty/zero/`None` at `create` time, so returning them unconditionally
    /// (once the session itself is confirmed to exist) is correct with no
    /// extra branching.
    /// What: `Err(session_not_found)` if `id` is unknown; otherwise a clone of
    /// whatever is currently stored, wrapped in a self-describing
    /// [`TranscriptRecord`]. Never recomputes cost, usage, or durability —
    /// exposes exactly what [`Self::set_run_outcome`] and (#2425)
    /// [`Self::record_memory_durability`] last stored. `compaction_events`
    /// (#2349) reads `entry.pm_transcript`'s own cumulative counter — `0` when
    /// the session has never run (`pm_transcript` still `None`). (#13775) A cost
    /// that `note_unknown_totals` found open is `None`.
    /// Test: `registry_tests::get_transcript_returns_stored_record`,
    /// `registry_tests::get_transcript_on_never_run_session_is_empty`,
    /// `registry_tests::get_transcript_unknown_session_errors`,
    /// `registry_tests::get_transcript_reports_compaction_events`,
    /// `registry_tests::get_transcript_round_trips_goal_state`,
    /// `registry_tests::memory_durability_retains_counts_resets_streak_and_warns_at_one_and_three`.
    pub fn get_transcript(&self, id: &str) -> Result<TranscriptRecord, RpcError> {
        let sessions = self.lock();
        let entry = sessions
            .get(id)
            .ok_or_else(|| RpcError::session_not_found(id))?;
        let mut usage = entry.usage;
        if entry.cost_unknown {
            usage.cost_usd = None;
        }
        Ok(TranscriptRecord {
            session_id: id.to_string(),
            turns: entry.transcript.clone(),
            usage,
            cost_usd: entry.cost_usd.filter(|_| !entry.cost_unknown),
            tokens_unknown: entry.tokens_unknown,
            uncertain_calls: entry.uncertain_calls,
            mode: entry.session.mode,
            compaction_events: entry
                .pm_transcript
                .as_ref()
                .map(Transcript::compaction_events)
                .unwrap_or(0),
            goals: goal_ops::goal_records(entry),
            memory_durability: entry.memory_durability.clone(),
        })
    }
}
