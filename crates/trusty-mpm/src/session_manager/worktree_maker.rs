//! Which session a worktree's ownership marker names (#8250).
//!
//! Why: `tm issue owner` must tell a worktree the calling session made from one
//! another session made, and the marker is the only record of that on disk.
//! What: [`worktree_maker`] reads the marker and never writes.
//! Test: `a_marker_names_the_session_that_made_the_tree_8250`.

use std::path::Path;

use super::worktree_ownership::{SentinelOwner, read_sentinel_owner};

/// The session named by a worktree's marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeMaker {
    /// The managed session that provisioned the tree.
    Session(String),
    /// The session that dispatched the agent the tree was made for.
    AgentOf(String),
}

/// The maker of the worktree at `path`, or `None` when no readable marker
/// names one.
///
/// Test: `a_marker_names_the_session_that_made_the_tree_8250`.
pub fn worktree_maker(path: &Path) -> Option<WorktreeMaker> {
    match read_sentinel_owner(path) {
        SentinelOwner::Known(id, _) => Some(WorktreeMaker::Session(id.0.to_string())),
        SentinelOwner::Agent(owner, _) => Some(WorktreeMaker::AgentOf(
            owner.parent_session_id.0.to_string(),
        )),
        SentinelOwner::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent::DelegationId;
    use crate::core::session::SessionId;
    use crate::session_manager::record::ManagedSessionId;
    use crate::session_manager::worktree_ownership::{
        AgentWorktreeOwner, WorktreeSentinel, sentinel_payload_bytes,
    };

    #[test]
    fn a_marker_names_the_session_that_made_the_tree_8250() {
        let dir = crate::test_support::hermetic_temp_dir();
        let marker = dir
            .path()
            .join(crate::session_manager::decommission::WORKTREE_SENTINEL_FILE);
        assert_eq!(worktree_maker(dir.path()), None, "no marker names nobody");

        let session = ManagedSessionId::new();
        std::fs::write(&marker, sentinel_payload_bytes(session)).expect("write marker");
        assert_eq!(
            worktree_maker(dir.path()),
            Some(WorktreeMaker::Session(session.0.to_string()))
        );

        let parent = SessionId::new();
        let agent = WorktreeSentinel::for_agent(AgentWorktreeOwner {
            agent_id: "a0".to_string(),
            delegation_id: DelegationId::new(),
            parent_session_id: parent,
        });
        std::fs::write(&marker, serde_json::to_vec(&agent).expect("serialize"))
            .expect("write marker");
        assert_eq!(
            worktree_maker(dir.path()),
            Some(WorktreeMaker::AgentOf(parent.0.to_string()))
        );
    }
}
