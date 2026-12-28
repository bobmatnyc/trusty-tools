//! Hook-correlation helpers that write Claude session ids to managed records.
//!
//! Why: `manager.rs` was at 500 SLOC (the production cap) after the
//! `claude_session_id` field was added; adding `set_claude_session_id` there
//! would breach the cap. Following the same pattern as `adopt.rs` (a sibling
//! `impl SessionManager` block), this file isolates the one write-path needed
//! by the hook relay — keeping all other files under their SLOC budgets.
//! What: two inherent methods — `SessionManager::set_claude_session_id` looks
//! up the record, writes `claude_session_id`, and persists atomically;
//! `SessionManager::clear_claude_session_id_if` (#4337) clears it again, but
//! only when the stored value still matches an expected id and is still marked
//! ended, so it never races a concurrent, fresher correlation.
//! Test: `claude_session_id_persists_on_session`,
//! `clear_claude_session_id_if_clears_on_exact_match`,
//! `clear_claude_session_id_if_leaves_a_different_id_untouched` in
//! `super::tests`.

use super::manager::{ManagedError, SessionManager};
use super::record::ManagedSessionId;

impl SessionManager {
    /// Store the Claude Code internal session UUID on a managed session record.
    ///
    /// Why (#1744): the `SessionStart` hook delivers Claude Code's own session
    /// UUID via `CLAUDE_SESSION_ID`. Persisting it lets `resume` pass
    /// `--resume <id>` to the new `claude` process, restoring the prior
    /// conversation even after an ungraceful exit (terminal kill, tmux pane
    /// closed without `/quit`). Without this id, resume launches FRESH — #6765
    /// removed the `--continue` fallback.
    /// What: looks up the record, sets `claude_session_id`, clears its `ended`
    /// mark but not its `lost` one (#14511), and persists.
    /// No tmux I/O — the hook handler calls this after correlating the
    /// `SessionStart` event to the right managed session.
    /// Test: `claude_session_id_persists_on_session` in `super::tests`.
    pub async fn set_claude_session_id(
        &self,
        id: &ManagedSessionId,
        claude_session_id: &str,
    ) -> Result<(), ManagedError> {
        let mut r = self.get(id).await?;
        r.claude_session_id = Some(claude_session_id.to_owned());
        r.conversation.ended = false; // #14511: this conversation runs now
        self.store.write().await.upsert(r).await.map_err(Into::into)
    }

    /// Clear a managed record's `claude_session_id`, but ONLY if it still
    /// equals `expected` (#4337) and is still marked ended (#14511).
    ///
    /// Why (#14511): `SessionEnd` marks the id ended, so a relaunch after a
    /// lost server can resume it. An ended conversation is forgotten instead
    /// when its pane is still there, or when its successor cannot be attributed
    /// to this record; otherwise the old one would be resumed in its place
    /// (`daemon::api::session_start_correlation`).
    /// The caller decides from a snapshot. A concurrent `SessionStart` may
    /// store a FRESHER id, and a relaunch may take the same one up again, so
    /// both conditions are checked under the guard that writes.
    /// What: no-op (`Ok(())`) when the record stores no id, a DIFFERENT id than
    /// `expected`, or one not marked ended. Test:
    /// `clear_claude_session_id_if_clears_on_exact_match`,
    /// `clear_claude_session_id_if_leaves_a_running_conversation_14511`,
    /// `clear_claude_session_id_if_leaves_a_different_id_untouched` in
    /// `super::tests`.
    pub async fn clear_claude_session_id_if(
        &self,
        id: &ManagedSessionId,
        expected: &str,
    ) -> Result<(), ManagedError> {
        // #14511: read, check and write under one guard.
        let mut store = self.store.write().await;
        let mut r = store.get(id).await?;
        if r.claude_session_id.as_deref() != Some(expected) || !r.conversation.ended {
            return Ok(());
        }
        r.claude_session_id = None;
        r.conversation.ended = false;
        store.upsert(r).await.map_err(Into::into)
    }
}
