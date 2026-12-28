//! Keeps `blocked_prompt` in step with what the rules read on screen (#14600).
//!
//! Why: the sweep used to clear the flag on every verdict but a blocked one,
//! `Unknown` included, so one unreadable screen hid a waiting prompt.
//! What: [`apply`] writes one verdict to the record; [`UnknownStreaks`] counts
//! the unknown screens in a row that end in an expiry.
//! Test: the `row_*` tests in `rule_sweep_tests.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::{error, info};

use crate::activity::{ActivityState, ScreenVerdict};
use crate::session_manager::{ManagedSessionId, SessionManager};

/// Unknown screens in a row after which a flag expires: about 5 minutes at the
/// default 30 s interval.
const UNKNOWN_LIMIT: u32 = 10;

/// Stored when a blocked screen holds no readable question.
const BLOCKED_FALLBACK_QUESTION: &str = "session is blocked on a permission prompt (classifier)";

/// Unknown screens in a row, per session, since this supervisor started.
///
/// Why: in memory only, so a restart starts each count at 0 (plan row 7).
/// Test: `row_a_restart_starts_the_count_at_zero_and_keeps_the_flag`.
#[derive(Debug, Default)]
pub struct UnknownStreaks(Mutex<HashMap<ManagedSessionId, u32>>);

impl UnknownStreaks {
    /// The counts are plain numbers, so a poisoned lock is still usable.
    fn lock(&self) -> MutexGuard<'_, HashMap<ManagedSessionId, u32>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count one more unknown screen; returns the streak.
    fn extend(&self, id: &ManagedSessionId) -> u32 {
        let mut counts = self.lock();
        let count = counts.entry(*id).or_default();
        *count = count.saturating_add(1);
        *count
    }

    fn reset(&self, id: &ManagedSessionId) {
        self.lock().remove(id);
    }

    /// Drop the counts of sessions that are no longer `live`.
    pub(super) fn keep_only(&self, live: &HashSet<ManagedSessionId>) {
        self.lock().retain(|id, _| live.contains(id));
    }
}

/// What one verdict did to a session's flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlagChange {
    /// Nothing was written.
    Unchanged,
    /// Set, or replaced by a different question.
    Set,
    /// Cleared, because the prompt is no longer on the screen.
    Cleared,
    /// Cleared after [`UNKNOWN_LIMIT`] unknown screens in a row.
    Expired,
}

/// Apply one verdict to the session's `blocked_prompt`.
///
/// Why: this is the only live writer of the flag, so each verdict has one
/// defined effect (the table in #14600).
/// What: blocked sets or replaces it; working, idle, done and errored clear
/// it; unknown keeps it until the [`UNKNOWN_LIMIT`]th in a row. A failed write
/// is logged and returns `None`: the flag stands, and the count stays at the
/// limit so the next sweep tries again.
/// Test: the `row_*` tests, `a_failed_expiry_write_is_retried_on_the_next_sweep`,
/// `a_failed_decision_write_is_not_counted_and_is_retried`.
pub(super) async fn apply(
    mgr: &Arc<SessionManager>,
    streaks: &UnknownStreaks,
    id: &ManagedSessionId,
    tmux_name: &str,
    verdict: &ScreenVerdict,
) -> Option<FlagChange> {
    let (question, change) = match verdict.state {
        ActivityState::BlockedOnPermission => {
            streaks.reset(id);
            let text = verdict.question.as_deref();
            (
                Some(text.unwrap_or(BLOCKED_FALLBACK_QUESTION)),
                FlagChange::Set,
            )
        }
        ActivityState::Working
        | ActivityState::Idle
        | ActivityState::Done
        | ActivityState::Errored => {
            streaks.reset(id);
            (None, FlagChange::Cleared)
        }
        ActivityState::Unknown => {
            if streaks.extend(id) < UNKNOWN_LIMIT {
                return Some(FlagChange::Unchanged);
            }
            (None, FlagChange::Expired)
        }
    };
    let changed = match mgr.sync_blocked_prompt(id, question).await {
        Ok(changed) => changed,
        Err(e) => {
            error!(id = %id, name = %tmux_name, "supervisor: blocked prompt not recorded: {e}");
            return None;
        }
    };
    if change == FlagChange::Expired {
        streaks.reset(id);
    }
    if !changed {
        return Some(FlagChange::Unchanged);
    }
    match change {
        FlagChange::Set => {
            info!(id = %id, name = %tmux_name, "supervisor: surfaced blocked session prompt");
        }
        FlagChange::Expired => info!(
            id = %id,
            name = %tmux_name,
            "supervisor: blocked prompt expired after {UNKNOWN_LIMIT} unclear screens in a row"
        ),
        FlagChange::Cleared | FlagChange::Unchanged => {}
    }
    Some(change)
}
