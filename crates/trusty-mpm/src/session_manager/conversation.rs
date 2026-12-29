//! What a session record knows about its Claude conversation beyond the id
//! (#14511).
//!
//! Why: a killed tmux server and a `/clear` both end in the same `SessionEnd`,
//! so the stored id must survive it for a relaunch and still give way to the
//! next `SessionStart`. A relaunch that cannot resume must also say so.
//! What: [`ConversationMarks`], stored on the record, and the
//! [`SessionManager`] methods that write it.
//! Test: `daemon/managed_routes/resume_conversation_tests.rs`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, SessionRecord};
use crate::core::paths::FrameworkPaths;
use crate::runtime::RuntimeKind;

/// The marks on a record's stored conversation (#14511).
///
/// Why/What: see the module doc. Every field defaults, so an older record
/// loads unmarked; an unmarked record stores no key.
/// Test: `a_record_without_conversation_marks_still_loads_14511`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConversationMarks {
    /// `SessionEnd` arrived for the stored id: a relaunch may resume it, and
    /// the next `SessionStart` may replace it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
    /// Why the last relaunch started a new conversation; `None` when it
    /// resumed one, or when the session was never relaunched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lost: Option<String>,
}

impl ConversationMarks {
    /// Whether nothing is marked.
    pub fn is_unmarked(&self) -> bool {
        *self == Self::default()
    }
}

/// Why a relaunch of `kind` in `workspace` cannot resume `claude_id`, or `None`
/// when it can.
///
/// What: only Claude Code resumes conversations, so any other runtime is
/// `None`. The transcript check is the one the launch itself makes
/// (`runtime::session_id_exists` under this framework's config dir, #2013).
/// Test: `a_relaunch_without_a_stored_id_says_so_14511`,
/// `a_relaunch_with_a_missing_transcript_says_so_14511`.
fn lost_reason(
    kind: RuntimeKind,
    framework_root: &Path,
    workspace: &Path,
    claude_id: Option<&str>,
) -> Option<String> {
    if kind != RuntimeKind::ClaudeCode {
        return None;
    }
    let Some(id) = claude_id else {
        return Some("no conversation id was stored".to_owned());
    };
    let config_dir = FrameworkPaths::from_root(framework_root).managed_claude_config_dir();
    (!crate::runtime::session_id_exists(workspace, Some(&config_dir), id))
        .then(|| format!("the transcript of the stored conversation {id} is gone"))
}

impl SessionManager {
    /// Mark the stored conversation `expected` ended, keeping its id (#14511).
    ///
    /// What: no-op when the record holds a different id, so a `SessionEnd`
    /// never marks a fresher conversation (#4337).
    /// Test: `session_end_hook_keeps_the_id_until_the_next_start_replaces_it`,
    /// `a_session_lost_with_its_tmux_server_resumes_its_conversation_14511`.
    pub async fn mark_conversation_ended_if(
        &self,
        id: &ManagedSessionId,
        expected: &str,
    ) -> Result<(), ManagedError> {
        let mut store = self.store.write().await;
        let mut record = store.get(id).await?;
        if record.claude_session_id.as_deref() != Some(expected) {
            return Ok(());
        }
        record.conversation.ended = true;
        store.upsert(record).await.map_err(Into::into)
    }

    /// Record whether the relaunch about to run resumes `claude_id` (#14511).
    ///
    /// Why: the launch falls back to a new conversation without an error, so
    /// this is where a person learns of it. It runs before the launch line is
    /// sent, so it cannot race the new `claude`'s own `SessionStart`.
    /// What: clears `ended` and sets `lost` to `lost_reason`'s answer, which
    /// is also logged at WARN. A store failure is logged and never blocks the
    /// launch.
    /// Test: `a_relaunch_without_a_stored_id_says_so_14511`,
    /// `an_inplace_relaunch_without_a_stored_id_says_so_14511`.
    pub async fn note_relaunch(
        &self,
        record: &SessionRecord,
        framework_root: &Path,
        workspace: &Path,
        claude_id: Option<&str>,
    ) {
        let lost = lost_reason(record.runtime, framework_root, workspace, claude_id);
        if let Some(why) = &lost {
            tracing::warn!(
                id = %record.id,
                name = %record.tmux_name,
                "relaunch starts a new conversation; the earlier one is not resumed: {why} (#14511)"
            );
        }
        let marks = ConversationMarks { ended: false, lost };
        if let Err(e) = self.set_conversation_marks(&record.id, marks).await {
            tracing::warn!(id = %record.id, "could not store the conversation marks (#14511): {e}");
        }
    }

    /// Replace `id`'s marks under one store guard.
    async fn set_conversation_marks(
        &self,
        id: &ManagedSessionId,
        marks: ConversationMarks,
    ) -> Result<(), ManagedError> {
        let mut store = self.store.write().await;
        let mut record = store.get(id).await?;
        record.conversation = marks;
        store.upsert(record).await.map_err(Into::into)
    }
}
