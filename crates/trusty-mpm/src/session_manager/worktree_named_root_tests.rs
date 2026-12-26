//! Worktrees whose shared git directory is not called `.git`.
//!
//! Why: git then works in the shared directory only when the call names it, and
//! the refusal it answers otherwise is not "no repository".
//! What: removal of such a worktree together with its branch, the branches the
//! repository's own `HEAD` protects, and a leftover directory below such a
//! repository, which stays.
//! Test: this file IS the test module.

use std::path::Path;

use crate::session_manager::decommission::{WorktreeRemoval, remove_session_worktree};
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;
use crate::session_manager::worktree_protection::protection_without_registry_root;
use crate::session_manager::worktree_reclaim_branch::{BranchCleanup, delete_reclaimed_branch};
use crate::session_manager::worktree_registry::registry_root_for;
use crate::session_manager::worktree_safety::DirtyWorktreePolicy;

/// Plain git in the repository `dir`, which the call names.
fn named_git(dir: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("--git-dir=.")
        .args(args)
        .output()
        .expect("git runs")
}

/// The worktree goes, with its registry entry and its `session/` branch, and
/// the reclaim's own branch deletion works in the same repository.
#[test]
fn a_worktree_of_a_bare_clone_and_its_branch_are_removed() {
    for clone_name in ["other.git", ".bare"] {
        let fx = GitWorktreeFixture::new();
        let clone = fx.repos_root.join("owner").join("other").join(clone_name);
        let wt = fx.add_bare_clone_worktree(&clone, "done");
        let head = named_git(&clone, &["rev-parse", "HEAD"]);
        let head = String::from_utf8(head.stdout).expect("utf8");
        assert!(named_git(&clone, &["branch", "second"]).status.success());

        let root = registry_root_for(&wt).expect("git names the owner");
        assert_eq!(root, clone, "{clone_name}");
        assert_eq!(
            remove_session_worktree(&wt, "test", DirtyWorktreePolicy::Skip),
            WorktreeRemoval::Removed,
            "{clone_name}"
        );
        assert!(!wt.exists(), "{clone_name}");
        let branch = named_git(&clone, &["rev-parse", "--verify", "-q", "session/done"]);
        assert!(!branch.status.success(), "{clone_name}: {branch:?}");
        assert_eq!(
            delete_reclaimed_branch(&root, "second", head.trim()),
            BranchCleanup::Deleted,
            "{clone_name}"
        );
    }
}

/// A directory below a repository without a `.git` entry is not "outside any
/// repository": it stays, also when the caller agreed to lose its content.
#[test]
fn a_leftover_below_a_bare_clone_is_kept() {
    let fx = GitWorktreeFixture::new();
    let clone = fx.repos_root.join("owner").join("other.git");
    fx.add_bare_clone_worktree(&clone, "seed");
    let left = clone.join(".worktrees").join("left");
    std::fs::create_dir_all(&left).expect("mkdir");
    std::fs::write(left.join("notes.txt"), "the only copy\n").expect("write");

    let verdict = protection_without_registry_root(&left);
    assert!(verdict.refusal().is_some(), "{verdict:?}");
    let removal = remove_session_worktree(&left, "test", DirtyWorktreePolicy::ForceDiscard);
    assert!(matches!(removal, WorktreeRemoval::Kept(_)), "{removal:?}");
    assert!(left.join("notes.txt").is_file());
}

/// A bare clone without a worktree, and the commit its branches point at.
fn bare_clone_without_worktree(fx: &GitWorktreeFixture) -> (std::path::PathBuf, String) {
    let clone = fx.repos_root.join("owner").join("other.git");
    let wt = fx.add_bare_clone_worktree(&clone, "done");
    let removal = remove_session_worktree(&wt, "test", DirtyWorktreePolicy::Skip);
    assert_eq!(removal, WorktreeRemoval::Removed);
    let head = named_git(&clone, &["rev-parse", "HEAD"]);
    let head = String::from_utf8(head.stdout).expect("utf8");
    (clone, head.trim().to_string())
}

/// `delete_reclaimed_branch` keeps `branch` for a reason that contains `why`.
fn assert_kept(clone: &Path, branch: &str, head: &str, why: &str) {
    match delete_reclaimed_branch(clone, branch, head) {
        BranchCleanup::Kept(reason) => assert!(reason.contains(why), "{branch}: {reason}"),
        other => panic!("{branch}: {other:?}"),
    }
    let tip = clone.join("refs").join("heads").join(branch);
    let packed = std::fs::read_to_string(clone.join("packed-refs")).unwrap_or_default();
    assert!(
        tip.is_file() || packed.contains(&format!("refs/heads/{branch}\n")),
        "{branch} is gone"
    );
}

/// The repository's own `HEAD` names `main`; no worktree is left to hold it.
#[test]
fn the_default_branch_of_a_bare_clone_is_kept_after_its_last_worktree() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    assert_kept(&clone, "main", &head, "HEAD");
}

/// As above, with a worktree that holds a different branch.
#[test]
fn the_default_branch_of_a_bare_clone_is_kept_beside_another_worktree() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    let other = fx.repos_root.join("owner").join("beside");
    let other = other.to_str().expect("utf8");
    let added = named_git(&clone, &["worktree", "add", "-b", "beside", other]);
    assert!(added.status.success(), "{added:?}");
    assert_kept(&clone, "main", &head, "HEAD");
}

/// `HEAD` names a symbolic branch: neither it nor the branch behind it goes.
#[test]
fn a_symbolic_default_branch_of_a_bare_clone_is_kept_with_its_target() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    for (name, target) in [
        ("refs/heads/alias", "refs/heads/main"),
        ("HEAD", "refs/heads/alias"),
    ] {
        assert!(
            named_git(&clone, &["symbolic-ref", name, target])
                .status
                .success()
        );
    }
    assert_kept(&clone, "alias", &head, "HEAD");
    assert_kept(&clone, "main", &head, "HEAD");
}

/// Git lists the repository but cannot say which branch its `HEAD` names.
#[test]
fn a_bare_clone_with_an_unreadable_head_keeps_every_branch() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    assert!(named_git(&clone, &["branch", "second"]).status.success());
    std::fs::write(clone.join("HEAD"), "ref: refs/heads/bad..name\n").expect("write HEAD");
    let listed = named_git(&clone, &["worktree", "list", "--porcelain"]);
    assert!(listed.status.success(), "premise: {listed:?}");
    assert_kept(&clone, "second", &head, "HEAD");
}

/// A `HEAD` that names a commit names no branch to protect.
#[test]
fn a_detached_head_of_a_bare_clone_protects_no_branch() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    let detached = named_git(&clone, &["update-ref", "--no-deref", "HEAD", &head]);
    assert!(detached.status.success(), "{detached:?}");
    assert_eq!(
        delete_reclaimed_branch(&clone, "main", &head),
        BranchCleanup::Deleted
    );
}

/// On a case-insensitive file system a `HEAD` that names `Main` is `main`.
#[test]
fn a_default_branch_that_differs_from_head_only_in_case_is_kept() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    let named = named_git(&clone, &["symbolic-ref", "HEAD", "refs/heads/Main"]);
    assert!(named.status.success(), "{named:?}");
    assert_kept(&clone, "main", &head, "HEAD");
}

/// Git prints a worktree path as it is, so a line break in it can look like
/// the end of the record. The branch in that worktree stays.
#[test]
fn a_branch_checked_out_at_a_path_with_a_line_break_is_kept() {
    let fx = GitWorktreeFixture::new();
    let (clone, head) = bare_clone_without_worktree(&fx);
    let odd = fx.repos_root.join("owner").join("odd\nbare");
    let odd = odd.to_str().expect("utf8");
    let added = named_git(&clone, &["worktree", "add", "-b", "held", odd]);
    assert!(added.status.success(), "{added:?}");
    assert_kept(&clone, "held", &head, "checked out");
}

/// A checkout at such a path is not a bare repository: its listing names no
/// tree that can be read, so every branch stays.
#[test]
fn a_checkout_at_a_path_with_a_line_break_is_not_read_as_bare() {
    let fx = GitWorktreeFixture::new();
    let odd = fx.repos_root.join("owner").join("odd\nbare");
    let arg = odd.to_str().expect("utf8");
    let cloned = named_git(&fx.repo.join(".git"), &["clone", "-q", ".", arg]);
    assert!(cloned.status.success(), "{cloned:?}");
    let git_dir = odd.join(".git");
    assert!(named_git(&git_dir, &["branch", "second"]).status.success());
    let head = named_git(&git_dir, &["rev-parse", "HEAD"]);
    let head = String::from_utf8(head.stdout).expect("utf8");
    let outcome = delete_reclaimed_branch(&odd, "second", head.trim());
    assert!(matches!(outcome, BranchCleanup::Kept(_)), "{outcome:?}");
}
