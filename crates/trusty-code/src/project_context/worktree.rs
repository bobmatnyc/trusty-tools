//! Linked-worktree detection for the `CLAUDE.md` ancestor walk (#12707).
//!
//! Why: A linked worktree nested in its main checkout (`<repo>/.worktrees/x`,
//! `<repo>/.claude/worktrees/x`) must resolve like the checkout: the worktree's
//! own `CLAUDE.md` is the project file, and the checkout's copy must not load a
//! second time as a parent. trusty-mpm measured Claude Code doing the same
//! (`crates/trusty-mpm/src/core/ancestor_claude_md.rs::nested_worktree_owner`).
//! What: [`skipped_ancestors`] reads git's on-disk pointers only — no `git`
//! subprocess.
//! Test: `worktree_resolves_like_main_checkout`.

use std::path::{Path, PathBuf};

/// Ancestors of `root` the walk must skip because `root` sits in a linked
/// worktree nested inside its main checkout.
///
/// What: finds the nearest ancestor-or-self of `root` holding a `.git` entry.
/// When that entry is a file naming a worktree git dir whose `commondir`
/// resolves to `<owner>/.git`, and `<owner>` strictly encloses the worktree,
/// returns `<owner>` and every directory between it and the worktree root. A
/// plain checkout, a submodule, a worktree outside its checkout, or any failed
/// probe returns an empty list.
/// Test: `worktree_resolves_like_main_checkout`.
pub(super) fn skipped_ancestors(root: &Path) -> Vec<PathBuf> {
    let Some(wt_root) = root.ancestors().find(|d| d.join(".git").exists()) else {
        return Vec::new();
    };
    let Some(owner) = linked_worktree_owner(wt_root) else {
        return Vec::new();
    };
    wt_root
        .ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(&owner))
        .map(Path::to_path_buf)
        .collect()
}

/// The main checkout that strictly encloses linked worktree `wt_root`, if any.
fn linked_worktree_owner(wt_root: &Path) -> Option<PathBuf> {
    let dot_git = wt_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let gitdir = wt_root.join(gitdir);
    // A submodule's git dir has no `commondir`; only a linked worktree does.
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(gitdir.join(common.trim())).ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    let owner = common.parent()?.to_path_buf();
    (wt_root != owner && wt_root.starts_with(&owner)).then_some(owner)
}
