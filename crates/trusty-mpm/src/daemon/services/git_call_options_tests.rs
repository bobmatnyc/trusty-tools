//! tm's own git calls use a repository only through its `.git` entry or by name.
//!
//! What: a project whose content holds a `.base` directory that git accepts as
//! a repository, and every pass that calls git below a project: the worktree
//! listing, one reclaim pass with its fetch, and the calls a session in that
//! directory causes. None of them may work in that directory.
//! Test: this file IS the test module.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_marker_migration::registered_checkouts;
use crate::session_manager::worktree_ownership::AgentDelegationState;
use crate::session_manager::worktree_reclaim::{KeepList, LiveClaims, PrIndex, ReclaimMode};
use crate::session_manager::worktree_reclaim_sweep::{FreshProbes, reclaim_scoped};
use crate::session_manager::worktree_registry::scan_registered_worktrees;
use crate::session_manager::worktree_scope::WorktreeScope;

/// Plain git in `dir`, without tm's options.
fn plain_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        // Git's own default, whatever the machine's settings say.
        .args(["-c", "safe.bareRepository=all"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A project whose content holds `.base`, committed and pushed.
fn project_with_base_content() -> (GitWorktreeFixture, PathBuf) {
    let fx = GitWorktreeFixture::new();
    let base = fx.repo.join(".base");
    plain_git(&fx.repo, &["clone", "--bare", "-q", ".", ".base"]);
    plain_git(&fx.repo, &["add", ".base"]);
    plain_git(&fx.repo, &["commit", "-q", "-m", "content"]);
    plain_git(&fx.repo, &["push", "-q", "origin", "main"]);
    (fx, base)
}

/// Neither the walk below the workspace root nor a checkout registered from
/// another place lists the directory, so no pass over the list reaches it.
#[test]
fn base_content_is_in_no_worktree_list() {
    let (fx, base) = project_with_base_content();
    let base = std::fs::canonicalize(&base).expect("canonical");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let adopted = [fx.repo.clone()];
    for (root, adopted) in [
        (fx.repos_root.as_path(), &[][..]),
        (elsewhere.path(), &adopted[..]),
    ] {
        let checkouts = registered_checkouts(root, adopted);
        assert!(!checkouts.contains(&base), "{checkouts:?}");
        let rows = scan_registered_worktrees(root, adopted);
        assert!(rows.iter().all(|r| r.registry_root != base), "{rows:?}");
        assert!(!rows.is_empty(), "the project itself is still listed");
    }
}

/// One destructive reclaim pass fetches in every listed repository, and not in
/// the directory.
#[test]
fn a_reclaim_pass_does_not_fetch_in_base_content() {
    let (fx, base) = project_with_base_content();
    let mark = base.join("FETCH_HEAD");
    // The mark works: a fetch there does write the file.
    plain_git(&base, &["fetch", "-q", "origin"]);
    assert!(mark.exists(), "a fetch must leave its mark");
    std::fs::remove_file(&mark).expect("remove the mark");

    let out = reclaim_scoped(
        &fx.repos_root,
        &FreshProbes {
            prove: &crate::session_manager::worktree_reclaim_landed::reclaim_landed_proof,
            launched_from: &[],
            cwd_holder: &|_| None,
            keep_list: &KeepList::default,
            agent_state: &|_| AgentDelegationState::Unknown,
            in_use_now: &|| Some(LiveClaims::default()),
            index_for: &|_: &Path| PrIndex::from_json("[]", 400),
        },
        ReclaimMode::Remove,
        &[],
        &WorktreeScope::all(),
    );
    assert!(!mark.exists(), "{out:?}");
    assert!(out.removed.is_empty(), "{out:?}");
}

/// The calls that got an answer from git in `dir`.
fn answered(dir: &Path) -> Vec<&'static str> {
    let budget = Duration::from_secs(60);
    let calls = [
        (
            "commit guard",
            crate::core::staged_paths::staged_paths(dir).is_some(),
        ),
        (
            "catch-up status",
            crate::daemon::catchup_lean::live_git_status(dir, budget).available,
        ),
        (
            "catch-up commits",
            !trusty_common::catchup::git::git_commits_since(dir, None).is_empty(),
        ),
        (
            "pause status",
            trusty_common::catchup::git::capture_git_status(dir)
                .branch
                .is_some(),
        ),
        (
            "uncommitted changes",
            crate::core::uncommitted_changes::has_uncommitted_changes(dir).is_some(),
        ),
        (
            "dirty check reads clean",
            crate::session_manager::worktree_safety::inspect_dirt(dir).is_none(),
        ),
    ];
    calls
        .into_iter()
        .filter_map(|(name, yes)| yes.then_some(name))
        .collect()
}

/// A session whose directory is that content gets no answer from it, and an
/// unread directory is never reported clean.
#[test]
fn a_session_in_base_content_gets_no_answer_from_it() {
    let (_fx, base) = project_with_base_content();
    for dir in [base.clone(), base.join("objects")] {
        plain_git(&dir, &["log", "-1", "--format=%H"]);
        assert_eq!(answered(&dir), Vec::<&str>::new(), "{}", dir.display());
    }
}
