//! End-to-end coverage for #13959: the merged-PR reclaim keeps a fresh,
//! unowned, detached worktree at `origin/main`'s tip.
//!
//! Why: on 2026-12-21 the hourly sweep removed two operator trees created by
//! `git worktree add --detach <path> <main tip>` minutes earlier. Each test
//! runs the real chain — a real git fixture, the real survey, and in `Remove`
//! mode the real delete loop — so a gate that exists only in a unit test
//! cannot pass here.
//! What: a fresh tree survives `Remove` mode on both routes that admit a
//! detached HEAD (#7771 (f)'s published route and #8721's landed-content
//! route), and the refusal reaches the sweep's decision line; the same tree,
//! backdated past the window, is still reclaimed (#8721 behaviour kept). These
//! tests use only interfaces that predate the fix, so the same file runs
//! against `a80ae987e2`, where the fresh-tree cases reclaim.
//! Test: this file IS the test module.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_ownership::{AgentDelegationState, AgentWorktreeOwner};
use crate::session_manager::worktree_reclaim::{
    BranchPrState, KeepList, LiveClaims, PrIndex, ReclaimMode, ReclaimOutcome, ReclaimVerdict,
};
use crate::session_manager::worktree_reclaim_landed::{
    reclaim_landed_content, reclaim_landed_proof,
};
use crate::session_manager::worktree_reclaim_sweep::{
    FreshProbes, SurveyBudget, reclaim_scoped, survey_with_landed_content,
};
use crate::session_manager::worktree_scope::WorktreeScope;

/// Past the 24 h window, with margin.
const IDLE: Duration = Duration::from_secs(48 * 60 * 60);

/// The strictest agent probe, as the sweep tests use it.
fn no_agents(_: &AgentWorktreeOwner) -> AgentDelegationState {
    AgentDelegationState::Unknown
}

/// A complete index naming no branch, so nothing resolves by name.
fn empty_index(_: &Path) -> PrIndex {
    PrIndex::from_json("[]", 400)
}

/// One `Remove`-mode merged-PR sweep over `fx`, as the hourly schedule runs it.
fn remove_sweep(fx: &GitWorktreeFixture) -> ReclaimOutcome {
    reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &KeepList::default,
            agent_state: &no_agents,
            in_use_now: &|| Some(LiveClaims::default()),
            index_for: &empty_index,
        },
        ReclaimMode::Remove,
        &[],
        &WorktreeScope::all(),
    )
}

/// The survey's state and verdict for `wt`, with the commit search off, so a
/// detached HEAD resolves to `Unknown` and reaches #8721's landed-content route.
fn landed_content_verdict(fx: &GitWorktreeFixture, wt: &Path) -> (BranchPrState, ReclaimVerdict) {
    let s = survey_with_landed_content(
        &fx.repos_root,
        &LiveClaims::default(),
        &empty_index,
        &no_agents,
        SurveyBudget::default(),
        false,
        &KeepList::default(),
        &[],
        Some(&reclaim_landed_content),
    );
    let found = s
        .candidates
        .into_iter()
        .find(|c| c.path == wt)
        .unwrap_or_else(|| panic!("survey missed {}", wt.display()));
    (found.pr, found.verdict)
}

/// The tree, its path, and a fixture holding it.
fn fresh_tree(name: &str) -> (GitWorktreeFixture, PathBuf) {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_detached_at_origin_main(name);
    (fx, wt)
}

/// 🔴 REGRESSION (#13959, criterion 1): an unowned detached worktree created
/// now at `origin/main`'s tip survives one `Remove`-mode merged-PR sweep.
///
/// Fails at `a80ae987e2`: the published route admits the tree at gate 5, the
/// re-check agrees, and the delete loop removes it.
#[test]
fn worktree_13959_a_fresh_detached_tree_at_origin_main_survives_the_remove_sweep() {
    let (fx, wt) = fresh_tree("e9-p3-bootstrap-apply1");
    let out = remove_sweep(&fx);
    assert!(wt.exists(), "the fresh tree was deleted: {out:?}");
    assert!(!out.removed.contains(&wt), "{:?}", out.removed);
    let verdict = out
        .survey
        .candidates
        .iter()
        .find(|c| c.path == wt)
        .map(|c| c.verdict.decision())
        .unwrap_or_else(|| panic!("survey missed {}", wt.display()));
    assert!(verdict.starts_with("refused at gate 5"), "{verdict}");
    assert!(verdict.contains("idle window"), "{verdict}");
}

/// 🔴 REGRESSION (#13959, criterion 1): the same fresh tree is refused on
/// #8721's landed-content route — the route the 2026-12-21 log names.
///
/// Fails at `a80ae987e2`, where it is `ReclaimableLandedContent`.
#[test]
fn worktree_13959_a_fresh_detached_tree_is_refused_on_the_landed_content_route() {
    let (fx, wt) = fresh_tree("e9-p3-attach-transform");
    let (pr, verdict) = landed_content_verdict(&fx, &wt);
    assert_eq!(pr, BranchPrState::Unknown, "fixture: detached, search off");
    assert!(!verdict.is_reclaimable(), "{verdict:?}");
    assert!(
        verdict.decision().contains("idle window"),
        "{}",
        verdict.decision()
    );
}

/// 🔴 #13959 criterion 2: the same tree, idle past the window, is still
/// reclaimed by the `Remove` sweep and admitted on the landed-content route.
#[test]
fn worktree_13959_an_idle_detached_tree_at_origin_main_is_still_reclaimed() {
    let (fx, wt) = fresh_tree("idle-detached-13959");
    GitWorktreeFixture::age_git_dir(&wt, IDLE);
    let (_, verdict) = landed_content_verdict(&fx, &wt);
    assert!(
        matches!(verdict, ReclaimVerdict::ReclaimableLandedContent { .. }),
        "{verdict:?}"
    );
    let out = remove_sweep(&fx);
    assert_eq!(out.removed, vec![wt.clone()], "outcome: {out:?}");
    assert!(!wt.exists(), "the idle tree must be gone");
}

/// 🔴 REGRESSION (#13959, criterion 4): the sweep's decision line for the kept
/// tree carries the age refusal.
///
/// Fails at `a80ae987e2`, whose line reads "reclaimable — landing evidence is
/// its content".
#[test]
fn worktree_13959_the_sweep_log_line_names_the_age_refusal() {
    use tracing_subscriber::layer::SubscriberExt;

    let (fx, wt) = fresh_tree("logged-13959");
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(256);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let out = tracing::subscriber::with_default(subscriber, || remove_sweep(&fx));
    assert!(wt.exists(), "the fresh tree was deleted: {out:?}");
    let field = format!(" path={} branch=(detached)", wt.display());
    let lines = buffer.tail(256);
    let decision: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("(#8109)") && l.contains(&field))
        .collect();
    assert_eq!(
        decision.len(),
        1,
        "one decision line for {field}: {lines:#?}"
    );
    let line = decision[0];
    assert!(line.contains("refused at gate 5"), "{line}");
    assert!(line.contains("idle window"), "{line}");
    assert!(line.contains("(#13959)"), "{line}");
}
