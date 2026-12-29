//! Find the BASE CHECKOUT behind a git worktree (#5069).
//!
//! Why: a worktree's index carries no vectors, because meaning is not
//! branch-specific; the base checkout's index holds them. The residency route
//! keeps that index loaded beside a worktree session's own.
//! What: [`base_checkout_of`]. #14528 removed the registration that session
//! launch ran from here: a session start creates and rebuilds no index. The
//! base checkout gets its index when tm registers the project
//! ([`crate::daemon::project_adoption`]).
//! Test: `base_facet_index_tests.rs`.

use std::path::{Path, PathBuf};

/// The primary checkout a git worktree was cut from, if there is one.
///
/// Why: the base facet has to be found without shelling out and without walking the filesystem upward, which would
/// find the wrong repository whenever worktrees are kept outside the checkout.
/// git already records the answer: a worktree's `.git` is a FILE holding
/// `gitdir: <common>/worktrees/<name>`, where `<common>` is the primary
/// checkout's own `.git` directory.
/// What: reads that pointer (resolving a relative one against the worktree, as
/// git writes when `core.relativeWorktrees` is set), strips the
/// `worktrees/<name>` tail, and returns the parent of `<common>` only when that
/// directory is itself a PRIMARY checkout — its `.git` is a directory. That last
/// check is what rejects a bare main repo, a submodule (whose `.git` file points
/// into `modules/`, not `worktrees/`, and is already rejected by the tail
/// check), and a pointer whose repository has been moved or deleted.
/// Test: `resolves_the_base_checkout_of_a_real_worktree`,
/// `an_unresolvable_gitdir_pointer_resolves_to_nothing`,
/// `gitdir_outside_a_worktrees_directory_resolves_to_nothing`.
pub fn base_checkout_of(worktree_path: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(worktree_path.join(".git")).ok()?;
    let raw = pointer
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw.is_empty() {
        return None;
    }

    let gitdir = Path::new(raw);
    let gitdir = if gitdir.is_absolute() {
        gitdir.to_path_buf()
    } else {
        worktree_path.join(gitdir)
    };

    // `<common>/worktrees/<name>` — anything else is not a linked worktree.
    let worktrees_dir = gitdir.parent()?;
    if worktrees_dir.file_name()? != "worktrees" {
        return None;
    }
    let base = worktrees_dir.parent()?.parent()?;

    // A primary checkout's `.git` is a DIRECTORY. A bare repo has no checkout
    // to index, and a stale pointer has none that exists.
    if !base.join(".git").is_dir() {
        return None;
    }
    Some(base.to_path_buf())
}

#[cfg(test)]
#[path = "base_facet_index_tests.rs"]
mod tests;
