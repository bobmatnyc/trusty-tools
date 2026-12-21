//! The ephemeral reap's own decommission entry (#13775).
//!
//! Why: the age-based reap asks two workspace guards before it tears a
//! session down: the #3764 foreign-active-claim guard and the #4118 dirt
//! guard. Both protect a directory decommission would remove. A record with
//! `workspace_owned == false` and no `.worktrees/<leaf>` workspace (an
//! on-main `tcode-micro` run) has nothing decommission removes, yet an
//! `Active` PM on the same checkout, or a dirty checkout, kept it forever.
//! What: [`removes_nothing`], the condition, and
//! [`SessionManager::decommission_aged_ephemeral`], which only the reap calls.
//! The skip is for `tcode-micro` records only; any other ephemeral record,
//! and every other caller, keeps both guards as before.
//! Test: `an_on_main_micro_record_is_reaped_beside_an_active_pm_on_a_dirty_checkout`,
//! `an_aged_non_micro_ephemeral_record_on_main_keeps_both_guards`,
//! `an_aged_micro_worktree_with_unsaved_work_is_kept`,
//! `an_aged_clean_micro_worktree_is_torn_down`.

use crate::core::trusty_tools_config::{TrustyToolsConfig, try_workspace_root};
use crate::runtime::RuntimeKind;

use super::decommission::is_session_worktree;
use super::decommission_force::ProvisioningDirt;
use super::manager::{ManagedError, SessionManager};
use super::record::{ManagedSessionId, SessionRecord};

/// Whether `record` is a `tcode-micro` run decommission removes nothing for:
/// the SM does not own its workspace and the workspace is not a session
/// worktree.
///
/// Test: `an_on_main_micro_record_is_reaped_beside_an_active_pm_on_a_dirty_checkout`,
/// `an_aged_non_micro_ephemeral_record_on_main_keeps_both_guards`,
/// `an_aged_clean_micro_worktree_is_torn_down`.
pub(super) fn removes_nothing(record: &SessionRecord) -> bool {
    // #13775: micro only; other ephemeral records keep both reap guards.
    record.runtime == RuntimeKind::TcodeMicro
        && !record.workspace_owned
        && !record
            .workspace_path
            .as_deref()
            .is_some_and(is_session_worktree)
}

impl SessionManager {
    /// Decommission an aged ephemeral record for the reap (#13775).
    ///
    /// Why: see the module doc. Only `reap_aged_ephemeral` calls this.
    /// What: `decommission(id, None)`, except that the #3764
    /// foreign-active-claim guard is skipped when [`removes_nothing`] holds
    /// for the record as stored now (a `tcode-micro` record only). Any other
    /// record keeps the guard. The owner gate, the protected-kind refusal and the
    /// proven-pane runtime kill run as on every decommission.
    /// Test: `an_on_main_micro_record_is_reaped_beside_an_active_pm_on_a_dirty_checkout`,
    /// `an_aged_clean_micro_worktree_is_torn_down`.
    pub(super) async fn decommission_aged_ephemeral(
        &self,
        id: &ManagedSessionId,
    ) -> Result<(SessionRecord, bool), ManagedError> {
        let check_foreign_claim = !removes_nothing(&self.get(id).await?);
        // #11821: fail closed on a broken install.toml (df-D1t).
        let managed_root = try_workspace_root(&TrustyToolsConfig::load())?;
        self.decommission_with_root_checked(
            id,
            &managed_root,
            None,
            check_foreign_claim,
            ProvisioningDirt::Refuse,
        )
        .await
        .map(|r| (r.record, r.workspace_removed))
    }
}
