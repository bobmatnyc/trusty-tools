//! The open-PR removal gate the agent-worktree reap and the orphan sweep share
//! (#12339).
//!
//! Why: neither path asked whether a worktree's branch had an open pull
//! request. On 2026-11-30 one `SessionEnd` reap removed three clean, pushed
//! worktrees within 6 s while their PRs (12321, 12276, 12307) were open, which
//! breaks a project's "no removal while a PR is open" hold. Only the dirt and
//! unpushed guards kept that from losing data.
//! What: [`open_pr_skip`] reads the worktree's branch and asks the PR lookup
//! about it through `worktree_open_pr_budget` (#12640), which answers from one
//! open-PR listing per repository rather than one `gh` call per branch. It fails closed: only an answer that positively finds
//! no open PR clears the tree. [`log_open_pr_summary`] is the one info line per
//! pass. The lookup is a [`PrStateProbe`] held on the `SessionManager`, so tests
//! answer it without `gh`.
//! Test: `open_pr_gate_clears_only_a_branch_with_no_open_pr_12339`, plus the
//! path tests in `agent_worktree_reap_tests.rs` and `prune_orphan_tests.rs`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::git_ceiling::with_git_ceiling;
use super::manager::SessionManager;
use super::worktree_open_pr_budget::budgeted_pr_state;
use super::worktree_reclaim::BranchPrState;
use super::worktree_safety::git_stdout;

/// The pull-request lookup the gate asks: worktree path and branch in, state
/// out. Production is `worktree_open_pr_budget::budgeted_pr_state` (#12640).
pub(crate) type PrStateProbe = fn(&Path, &str) -> BranchPrState;

/// A worktree the open-PR gate kept, and why (#12339).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenPrSkip {
    /// The worktree that was kept.
    pub path: PathBuf,
    /// Its branch; `None` for a detached HEAD or an unreadable one.
    pub branch: Option<String>,
    /// The open pull request's number; `None` when the state could not be read.
    pub pr: Option<u64>,
    /// One line for the operator.
    pub reason: String,
}

/// Why `path` must be kept because of its pull-request state, or `None` when
/// its branch provably has no open PR (#12339).
///
/// Why: the reap and the orphan sweep remove clean, pushed worktrees, and a
/// clean, pushed branch is exactly what an open PR is built on.
/// What: reads the branch with `git rev-parse --abbrev-ref HEAD`, then asks
/// `probe`. Keeps the tree when the branch cannot be read, when HEAD is
/// detached (no branch to look up; architect ruling Q1), when the PR is open,
/// and when the state is `LookupFailed` or `Unknown`. Clears it only for
/// `NoPr`, `Merged` and `ClosedUnmerged`. The match names every variant, so a
/// new one is a compile error rather than a silent removal. Each kept tree is
/// logged at debug (Q2).
/// Test: `open_pr_gate_clears_only_a_branch_with_no_open_pr_12339`,
/// `open_pr_skip_names_the_branch_and_the_pr_number_12339`,
/// `open_pr_gate_keeps_a_detached_head_without_a_lookup_12339`.
pub(crate) fn open_pr_skip(path: &Path, probe: PrStateProbe) -> Option<OpenPrSkip> {
    let keep = |branch: Option<String>, pr: Option<u64>, reason: String| {
        tracing::debug!(
            path = %path.display(),
            branch = ?branch,
            pr = ?pr,
            "open-PR gate: keeping this worktree — {reason} (#12339)"
        );
        Some(OpenPrSkip {
            path: path.to_path_buf(),
            branch,
            pr,
            reason,
        })
    };
    let branch = match git_stdout(path, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        Ok(out) => out.trim().to_string(),
        Err(e) => {
            return keep(
                None,
                None,
                format!(
                    "its branch could not be read ({e}), so its pull-request state is unknown — kept"
                ),
            );
        }
    };
    if branch.is_empty() || branch == "HEAD" {
        return keep(
            None,
            None,
            "HEAD is detached, so there is no branch to look up a pull request for — kept"
                .to_string(),
        );
    }
    match probe(path, &branch) {
        BranchPrState::NoPr
        | BranchPrState::Merged { .. }
        | BranchPrState::ClosedUnmerged { .. } => None,
        BranchPrState::Open { pr } => {
            let reason = format!("branch {branch} has open pull request #{pr} — kept");
            keep(Some(branch), Some(pr), reason)
        }
        BranchPrState::LookupFailed { reason } => {
            let reason = format!(
                "the pull-request state of branch {branch} could not be read ({reason}) — kept"
            );
            keep(Some(branch), None, reason)
        }
        BranchPrState::Unknown => {
            let reason =
                format!("the pull-request state of branch {branch} could not be determined — kept");
            keep(Some(branch), None, reason)
        }
    }
}

/// [`open_pr_skip`] off the async runtime, under the sweep's git ceiling.
///
/// Why: the lookup runs `gh`, bounded at seconds, and the orphan sweep calls
/// the gate from async code.
/// What: runs the gate on a blocking thread. A panicked task keeps the tree.
/// Test: `orphan_sweep_keeps_a_worktree_whose_branch_has_an_open_pr_12339`,
/// `orphan_removal_keeps_a_worktree_when_the_pr_lookup_fails_12339`.
pub(crate) async fn open_pr_skip_blocking(
    path: &Path,
    probe: PrStateProbe,
    ceiling: std::time::Duration,
) -> Option<OpenPrSkip> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || with_git_ceiling(ceiling, || open_pr_skip(&owned, probe)))
        .await
        .unwrap_or_else(|e| {
            Some(OpenPrSkip {
                path: path.to_path_buf(),
                branch: None,
                pr: None,
                reason: format!("the open-PR check panicked ({e}) — kept"),
            })
        })
}

/// The one info line a reap or sweep pass writes about its open-PR skips
/// (#12339, ruling Q2). Silent when the pass skipped none.
pub(crate) fn log_open_pr_summary(pass: &str, skips: &[OpenPrSkip]) {
    if skips.is_empty() {
        return;
    }
    let prs: Vec<String> = skips
        .iter()
        .filter_map(|s| s.pr)
        .map(|n| format!("#{n}"))
        .collect();
    let unreadable = skips.len() - prs.len();
    tracing::info!(
        kept = skips.len(),
        prs = %prs.join(", "),
        unreadable,
        "{pass}: kept {} worktree(s) for their pull-request state — open PRs: [{}]; \
         no branch or unreadable state: {unreadable} (#12339)",
        skips.len(),
        prs.join(", ")
    );
}

impl SessionManager {
    /// The pull-request lookup the open-PR gate asks (#12339): an installed
    /// probe, else the budgeted lookup.
    pub(crate) fn pr_state_probe(&self) -> PrStateProbe {
        // #12640: one listing per repository and a stop on a refusal, never
        // one `gh pr list --head` per branch.
        self.pr_state_probe
            .get()
            .copied()
            .unwrap_or(budgeted_pr_state)
    }

    /// The lookup the agent-worktree reap asks: an installed probe, else one
    /// that reads only a listing taken after the ask began.
    pub(crate) fn reap_pr_state_probe(&self) -> PrStateProbe {
        // #12640 r2: the sweep's 60 s listing reuse must not clear a tree for
        // the reap; an agent can open a PR just before its session ends.
        self.pr_state_probe
            .get()
            .copied()
            .unwrap_or(super::worktree_open_pr_budget::fresh_pr_state)
    }

    /// Install a fake lookup; `false` when one is already installed.
    #[cfg(test)]
    pub(crate) fn install_pr_state_probe(&self, probe: PrStateProbe) -> bool {
        self.pr_state_probe.set(probe).is_ok()
    }
}

#[cfg(test)]
#[path = "worktree_open_pr_gate_tests.rs"]
pub(crate) mod tests;
