//! Tests for the open-PR removal gate, plus the PR-state fakes every removal
//! test injects through the probe seam (#12339).
//!
//! Why the fakes live here: the agent-worktree reap tests and the orphan-sweep
//! tests both need a lookup that answers without `gh`. A fixture checkout's
//! `origin` is a local bare repository, so the real lookup cannot name a GitHub
//! repository and answers `LookupFailed` — which the gate keeps. A removal test
//! that must still reach `git worktree remove` injects [`no_open_pr`].
//! Test: this file.

use std::path::Path;

use super::{OpenPrSkip, PrStateProbe, open_pr_skip};
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_reclaim::BranchPrState;

/// The pull-request number [`open_pr`] reports.
pub(crate) const OPEN_PR: u64 = 4242;

/// A lookup that finds no pull request for any branch.
pub(crate) fn no_open_pr(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::NoPr
}

/// A lookup that finds pull request [`OPEN_PR`] open for every branch.
pub(crate) fn open_pr(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::Open { pr: OPEN_PR }
}

/// A lookup that fails, as `gh` does offline or on an API error.
pub(crate) fn lookup_fails(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::LookupFailed {
        reason: "gh exited 1: error connecting to api.github.com (fixture)".to_string(),
    }
}

fn merged(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::Merged { pr: 7 }
}

fn closed_unmerged(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::ClosedUnmerged { pr: 8 }
}

fn state_unknown(_: &Path, _: &str) -> BranchPrState {
    BranchPrState::Unknown
}

/// A lookup the gate must never reach.
fn probe_must_not_be_asked(_: &Path, branch: &str) -> BranchPrState {
    panic!("the open-PR gate asked about branch {branch:?} for a tree with no branch")
}

/// 🔴 #12339 fail-open check: only a lookup that positively finds no open pull
/// request clears the gate. Every other answer — an open PR, a failed lookup,
/// an undetermined state — keeps the tree.
#[test]
fn open_pr_gate_clears_only_a_branch_with_no_open_pr_12339() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("gate-table-12339");
    let cases: [(&str, PrStateProbe, bool); 6] = [
        ("no PR", no_open_pr, false),
        ("merged", merged, false),
        ("closed unmerged", closed_unmerged, false),
        ("open", open_pr, true),
        ("lookup failed", lookup_fails, true),
        ("unknown", state_unknown, true),
    ];
    for (label, probe, kept) in cases {
        assert_eq!(
            open_pr_skip(&wt, probe).is_some(),
            kept,
            "{label}: kept must be {kept}"
        );
    }
}

/// An open pull request's skip names the branch and the PR number.
#[test]
fn open_pr_skip_names_the_branch_and_the_pr_number_12339() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("gate-open-12339");

    let skip: OpenPrSkip = open_pr_skip(&wt, open_pr).expect("an open PR keeps the tree");

    assert_eq!(skip.pr, Some(OPEN_PR));
    assert_eq!(skip.branch.as_deref(), Some("session/gate-open-12339"));
    assert!(skip.reason.contains("#4242"), "{}", skip.reason);
}

/// 🔴 #12339 Q1: a detached HEAD names no branch, so the tree is kept without
/// asking the lookup.
#[test]
fn open_pr_gate_keeps_a_detached_head_without_a_lookup_12339() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("gate-detached-12339");
    crate::session_manager::worktree_safety::git_stdout(&wt, &["switch", "--detach", "--quiet"])
        .expect("detach HEAD");

    let skip = open_pr_skip(&wt, probe_must_not_be_asked).expect("a detached HEAD is kept");

    assert_eq!(skip.pr, None);
    assert_eq!(skip.branch, None);
    assert!(skip.reason.contains("detached"), "{}", skip.reason);
}
