//! Linked-worktree detection for the `CLAUDE.md` ancestor walk (#12707).
//!
//! Why: A linked worktree nested in its main checkout (`<repo>/.worktrees/x`,
//! `<repo>/.claude/worktrees/x`) must resolve like the checkout: the worktree's
//! own `CLAUDE.md` is the project file, and the checkout's copy must not load a
//! second time as a parent. trusty-mpm measured Claude Code doing the same.
//! What: [`resolve`] reads git's on-disk pointers only — no `git` subprocess.
//! The owner rules port trusty-mpm's `nested_worktree_owner`,
//! `owner_of_common_dir` and `map_base_clone_to_project`.
//! See `crates/trusty-mpm/src/core/ancestor_claude_md.rs` and
//! `crates/trusty-mpm/src/core/harness_root.rs`.
//! Test: `worktree_resolves_like_main_checkout`.

use std::path::{Path, PathBuf};

/// trusty-mpm's bare provisioning clone directory name (`<project>/.base`).
const BASE_CLONE_DIRNAME: &str = ".base";

/// How a project directory sits relative to a main checkout.
#[derive(Debug, Default)]
pub(super) struct Resolution {
    /// Ancestors the walk skips: the owner and every directory between it and
    /// the worktree root.
    pub(super) skipped: Vec<PathBuf>,
    /// The main checkout, when the project is a nested linked worktree.
    pub(super) owner: Option<PathBuf>,
}

/// Resolve `root` (canonical) against its nearest `.git` boundary.
///
/// What: finds the nearest ancestor-or-self of `root` holding a `.git` entry.
/// When that entry is a file naming a linked-worktree git dir (one with a
/// `commondir`), its owner is `<common>/..` for a `.git` common dir, the
/// project above a bare `.base` clone, or the common dir itself. The owner
/// counts only when it strictly encloses the worktree and is not `home`. Any
/// failed probe, a plain checkout, a submodule, or a worktree outside its
/// checkout resolves to nothing skipped.
/// Test: `worktree_resolves_like_main_checkout`,
/// `worktree_of_a_base_clone_maps_to_the_project`,
/// `home_is_never_a_worktree_owner`, `malformed_dot_git_file_skips_nothing`,
/// `relative_gitdir_is_resolved_against_the_worktree`,
/// `worktree_outside_its_checkout_keeps_its_own_ancestors`.
pub(super) fn resolve(root: &Path, home: Option<&Path>) -> Resolution {
    let Some(wt_root) = root.ancestors().find(|d| d.join(".git").exists()) else {
        return Resolution::default();
    };
    let Some(owner) = linked_worktree_owner(wt_root) else {
        return Resolution::default();
    };
    let encloses = wt_root != owner && wt_root.starts_with(&owner);
    if !encloses || home == Some(owner.as_path()) {
        return Resolution::default();
    }
    let skipped = wt_root
        .ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(&owner))
        .map(Path::to_path_buf)
        .collect();
    Resolution {
        skipped,
        owner: Some(owner),
    }
}

/// The checkout owning linked worktree `wt_root`, canonical, if it is one.
fn linked_worktree_owner(wt_root: &Path) -> Option<PathBuf> {
    let dot_git = wt_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    if gitdir.is_empty() {
        return None;
    }
    let gitdir = wt_root.join(gitdir);
    // A submodule's git dir has no `commondir`; only a linked worktree does.
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(gitdir.join(common.trim())).ok()?;
    owner_of_common_dir(common)
}

/// `<main>/.git` → `<main>`; a bare `<project>/.base` → `<project>`; any other
/// common dir is its own owner. Ports trusty-mpm's `owner_of_common_dir`.
fn owner_of_common_dir(common: PathBuf) -> Option<PathBuf> {
    if common.file_name().is_some_and(|n| n == ".git") {
        return Some(common.parent()?.to_path_buf());
    }
    if common.file_name().is_some_and(|n| n == BASE_CLONE_DIRNAME) && is_bare(&common) {
        return Some(common.parent()?.to_path_buf());
    }
    Some(common)
}

/// Does git dir `dir` declare `bare = true` in its `config`?
///
/// What: a line scan of `<dir>/config` for `bare = true`, the file-level form
/// of trusty-mpm's `git rev-parse --is-bare-repository`. Unreadable is `false`,
/// so an unobservable bareness never remaps, as in trusty-mpm.
fn is_bare(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("config")).is_ok_and(|text| {
        text.lines().any(|l| {
            let compact: String = l.chars().filter(|c| !c.is_whitespace()).collect();
            compact.eq_ignore_ascii_case("bare=true")
        })
    })
}
