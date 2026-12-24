//! Unit and error-arm coverage for the #13959 idle-window gate.
//!
//! What: the gate refuses a fresh detached tree and passes an idle one; every
//! unreadable signal — a failed git command, a missing activity file, an mtime
//! in the future — keeps the tree with a reason naming the age; branch trees
//! and a merged pull request's own head skip the gate; the pre-delete
//! re-check refuses what the survey refused. Every fixture is a real git
//! repository in a `tempfile::TempDir`.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{DETACHED_IDLE_WINDOW, detached_age_refusal, detached_age_refusal_at};
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_ownership::{AgentDelegationState, AgentWorktreeOwner};
use crate::session_manager::worktree_reclaim::{
    BranchPrState, KeepList, LiveClaims, PrIndex, ReclaimGate, ReclaimVerdict,
};
use crate::session_manager::worktree_reclaim_landed::{landing_recheck, reclaim_landed_content};
use crate::session_manager::worktree_reclaim_sweep::{SurveyBudget, survey_with_landed_content};

/// Past the window, with margin.
const IDLE: Duration = Duration::from_secs(48 * 60 * 60);

fn lookup_failed() -> BranchPrState {
    BranchPrState::LookupFailed {
        reason: "injected".to_string(),
    }
}

/// 🔴 #13959: a detached tree created now is refused, and the reason names
/// the age and the window.
#[test]
fn worktree_13959_a_fresh_detached_tree_is_refused_at_gate_5() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main("fresh-unit-13959");
    let reason = detached_age_refusal(&wt).expect("a fresh detached tree passed");
    assert!(reason.contains("last active 0h0"), "{reason}");
    assert!(reason.contains("inside the 24h00m idle window"), "{reason}");
}

/// 🔴 #13959 criterion 2: a tree idle past the window passes the gate.
#[test]
fn worktree_13959_an_idle_detached_tree_passes_the_age_gate() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main("idle-unit-13959");
    let later = SystemTime::now() + DETACHED_IDLE_WINDOW + Duration::from_secs(60);
    assert_eq!(detached_age_refusal_at(&wt, later), None);
    GitWorktreeFixture::age_git_dir(&wt, IDLE);
    assert_eq!(detached_age_refusal(&wt), None);
}

/// 🔴 FAIL-OPEN CHECK (#13959, criterion 3): a detached tree whose activity
/// file cannot be read keeps the tree, and the survey refuses it at gate 5
/// with a reason naming the age — even though its content is on `origin/main`.
#[test]
fn worktree_13959_an_unreadable_age_keeps_the_tree() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main("unreadable-13959");
    GitWorktreeFixture::age_git_dir(&wt, IDLE);
    let git_dir = std::process::Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .expect("fixture: git");
    let index = Path::new(String::from_utf8_lossy(&git_dir.stdout).trim()).join("index");
    std::fs::remove_file(&index).expect("fixture: remove index");

    let reason = detached_age_refusal(&wt).expect("kept");
    assert!(reason.contains("age could not be read"), "{reason}");
    assert!(reason.contains("index"), "{reason}");

    let agents = |_: &AgentWorktreeOwner| AgentDelegationState::Unknown;
    let survey = survey_with_landed_content(
        &fx.repos_root,
        &LiveClaims::default(),
        &|_: &Path| PrIndex::from_json("[]", 400),
        &agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
        Some(&reclaim_landed_content),
    );
    let verdict = survey
        .candidates
        .into_iter()
        .find(|c| c.path == wt)
        .map(|c| c.verdict)
        .unwrap_or_else(|| panic!("survey missed {}", wt.display()));
    match &verdict {
        ReclaimVerdict::Blocked { gate, reason } => {
            assert_eq!(*gate, ReclaimGate::PrState, "{verdict:?}");
            assert!(reason.contains("age could not be read"), "{reason}");
        }
        other => panic!("an unreadable age must refuse at gate 5: {other:?}"),
    }
}

/// 🔴 FAIL-OPEN CHECK (#13959): a git command that fails — here, a directory
/// that is no repository — keeps the tree, naming the age.
#[test]
fn worktree_13959_a_failed_git_command_keeps_the_tree() {
    let dir = tempfile::tempdir().expect("tempdir");
    let reason = detached_age_refusal(dir.path()).expect("kept");
    assert!(reason.contains("age could not be read"), "{reason}");
    assert!(reason.contains("HEAD could not be classified"), "{reason}");
}

/// 🔴 FAIL-OPEN CHECK (#13959): an mtime in the future (clock skew) is an
/// unknown age, never an old one.
#[test]
fn worktree_13959_a_future_mtime_keeps_the_tree() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main("future-13959");
    let earlier = SystemTime::now() - Duration::from_secs(3600);
    let reason = detached_age_refusal_at(&wt, earlier).expect("kept");
    assert!(reason.contains("is in the future"), "{reason}");
}

/// 🔴 #13959: a branch tree skips the gate, whatever its state.
#[test]
fn worktree_13959_branch_trees_skip_the_age_gate() {
    let fx = GitWorktreeFixture::new();
    let branch = fx.add_worktree("branch-13959");
    assert_eq!(detached_age_refusal(&branch), None);
}

/// 🔴 #13959 critic HIGH: a fresh detached tree is refused at gate 5 under
/// EVERY pull-request state — `Merged` included, which rung 3 gives a HEAD at
/// a merged head or at a merge-commit main tip.
#[test]
fn worktree_13959_every_pr_state_of_a_fresh_detached_tree_is_refused_at_gate_5() {
    use crate::session_manager::worktree_reclaim::{ClaimState, SessionOwners, classify};
    use crate::session_manager::worktree_registry::Admission;
    let fx = GitWorktreeFixture::new();
    let detached = fx.add_detached_at_origin_main("every-state-13959");
    let agents = |_: &AgentWorktreeOwner| AgentDelegationState::Unknown;
    for pr in [
        BranchPrState::NoPr,
        BranchPrState::Unknown,
        lookup_failed(),
        BranchPrState::Merged { pr: 7 },
        BranchPrState::Open { pr: 8 },
        BranchPrState::ClosedUnmerged { pr: 9 },
    ] {
        let v = classify(
            &detached,
            Admission::Admitted,
            &ClaimState::Unclaimed,
            &pr,
            &crate::session_manager::worktree_safety::inspect_dirt,
            &agents,
            &SessionOwners::default(),
            &KeepList::default(),
        );
        match &v {
            ReclaimVerdict::Blocked { gate, reason } => {
                assert_eq!(*gate, ReclaimGate::PrState, "{pr:?}: {v:?}");
                assert!(reason.contains("idle window"), "{pr:?}: {reason}");
            }
            other => panic!("{pr:?}: a fresh detached tree must refuse at gate 5: {other:?}"),
        }
    }
}

/// 🔴 #13959: the pre-delete re-check refuses a fresh detached tree that the
/// published route would otherwise permit with no probe offered, and permits
/// it once idle.
#[test]
fn worktree_13959_the_recheck_refuses_a_fresh_detached_tree() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main("recheck-13959");
    let reason = landing_recheck(&wt, &lookup_failed(), None).expect("kept");
    assert!(reason.contains("idle window"), "{reason}");
    GitWorktreeFixture::age_git_dir(&wt, IDLE);
    assert_eq!(landing_recheck(&wt, &lookup_failed(), None), None);
}
