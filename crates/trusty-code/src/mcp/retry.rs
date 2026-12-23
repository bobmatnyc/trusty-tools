//! Retrying the servers of an [`McpToolSet`] that did not connect (#14134).
//!
//! Why: a long-lived caller (a `ta ask` daemon) loads its set once. A server
//! that missed its handshake at that load — trusty-memory starting at the
//! same login as the daemon — stayed out until a restart.
//! What: [`McpToolSet::unconnected`] names the servers whose spawn or
//! handshake failed; [`McpToolSet::load_at_only_within`] loads only those
//! under a chosen bound; [`McpToolSet::merged_with`] folds that load into
//! the old set without touching the servers already connected. The retry
//! schedule belongs to the caller.
//! Test: `super::tests::retry_tests`.

use std::path::Path;
use std::time::Duration;

use super::{McpIssue, McpTier, McpToolSet};
use crate::tools::traits::ToolExecutor;

impl McpToolSet {
    /// The servers whose spawn or handshake failed at this set's load.
    ///
    /// Why: #14134 — those may pass later; a server refused by its
    /// configuration (disabled, remote, ambiguous name) never will.
    /// Test: `super::tests::retry_tests::a_failed_spawn_is_unconnected_and_a_disabled_server_is_not`.
    pub fn unconnected(&self) -> &[String] {
        &self.unconnected
    }

    /// [`McpToolSet::load_at_only`] with the per-server handshake bound supplied.
    ///
    /// Why: #14134 — a retry, and its tests, choose the bound rather than the
    /// fixed [`super::spawn::HANDSHAKE_TIMEOUT`].
    /// Test: `super::tests::retry_tests::a_retried_server_joins_the_set_and_the_connected_one_stays`.
    pub async fn load_at_only_within(
        global_path: &Path,
        project_root: &Path,
        wanted: &(dyn Fn(&str) -> bool + Sync),
        budget: Duration,
    ) -> Self {
        Self::load_selected(global_path, project_root, budget, wanted).await
    }

    /// A new set: this one's tools and live clients, plus `retried`'s.
    ///
    /// Why: #14134 — a retry adds the servers that now connect; the servers
    /// already connected keep their client sessions, never re-spawned.
    /// What: clones this set's tool `Arc`s (the same clients); each status of
    /// `retried` replaces this set's status of that server; `retried`'s new
    /// tools and issues are appended, a duplicate tool name skipped with an
    /// issue. A server `retried` reports is unconnected only if it failed
    /// again; the others stay as they were.
    /// Test: `super::tests::retry_tests::a_retried_server_joins_the_set_and_the_connected_one_stays`,
    /// `super::tests::retry_tests::a_server_that_fails_again_stays_unconnected`.
    pub fn merged_with(&self, retried: McpToolSet) -> McpToolSet {
        let McpToolSet {
            tools,
            diagnostics,
            unconnected: still,
        } = retried;
        let retried_names: Vec<String> =
            diagnostics.statuses.iter().map(|s| s.name.clone()).collect();
        let mut merged = McpToolSet {
            tools: self.tools.clone(),
            diagnostics: self.diagnostics.clone(),
            unconnected: self
                .unconnected
                .iter()
                .filter(|name| !retried_names.contains(name))
                .cloned()
                .chain(still)
                .collect(),
        };
        for status in diagnostics.statuses {
            match merged
                .diagnostics
                .statuses
                .iter_mut()
                .find(|s| s.name == status.name)
            {
                Some(old) => *old = status,
                None => merged.diagnostics.statuses.push(status),
            }
        }
        for issue in diagnostics.issues {
            if !merged.diagnostics.issues.contains(&issue) {
                merged.diagnostics.issues.push(issue);
            }
        }
        for tool in tools {
            let name = tool.name().to_string();
            if merged.diagnostics.tools.contains(&name) {
                merged.diagnostics.issues.push(McpIssue {
                    tier: McpTier::Global,
                    path: std::path::PathBuf::from(&name),
                    detail: format!("the retried tool {name:?} is already in the set"),
                    remedy: "Only the first was registered. Check the server for a duplicate \
                             tool name."
                        .to_string(),
                });
                continue;
            }
            merged.diagnostics.tools.push(name);
            merged.tools.push(tool);
        }
        merged
    }
}
