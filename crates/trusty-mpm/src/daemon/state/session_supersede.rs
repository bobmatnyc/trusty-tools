//! Supersede a `claude`'s earlier session records when it announces a new id
//! (#13910).
//!
//! Why: each `/clear`, resume or startup `SessionStart` inside one `claude`
//! registers a fresh record, and the earlier records stayed Active until that
//! `claude` exited, so `tm status` listed replaced conversations as live.
//! What: [`DaemonState::supersede_prior_sessions`] marks every other record
//! bound to the same `claude` (pid AND start time, from the #8531 registry)
//! Stopped and superseded. Each record is kept; none is deleted.
//! Test: `a_newer_session_from_the_same_claude_supersedes_the_older_13910`.

use crate::core::session::{SessionId, SessionStatus};

use super::core::DaemonState;

impl DaemonState {
    /// Mark the records `session`'s `claude` announced before it superseded
    /// (#13910).
    ///
    /// Why: a newer id from the same `claude` means the earlier conversation
    /// in that process has ended, though the process still runs.
    /// What: when `session` is bound to a `claude`, every other record bound
    /// to that same `claude` and not yet superseded reads
    /// [`SessionStatus::Stopped`] with `superseded` set. Returns how many it
    /// marked. An unbound `session` (HTTP, or a bind that failed) marks
    /// nothing, and a sibling `claude`'s records are never touched.
    /// Test: `a_newer_session_from_the_same_claude_supersedes_the_older_13910`.
    pub(crate) fn supersede_prior_sessions(&self, session: SessionId) -> usize {
        let Some(claude) = self.session_claudes.get(session) else {
            return 0;
        };
        // Ids first, so no session shard lock is held across a registry read.
        let candidates: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|e| *e.key() != session && !e.value().superseded)
            .map(|e| *e.key())
            .collect();
        let mut marked = 0;
        for id in candidates {
            if self.session_claudes.get(id) != Some(claude) {
                continue;
            }
            let updated = self.update_session(&id, |s| {
                s.status = SessionStatus::Stopped;
                s.superseded = true;
            });
            if updated {
                marked += 1;
            }
        }
        marked
    }
}
