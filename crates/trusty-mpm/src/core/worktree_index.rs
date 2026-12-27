//! The worktree test shared by the trusty-search paths.
//!
//! Why: #5060 registered every new worktree with trusty-search at CREATION
//! time. #10534 removed that path (owner ruling 2026-11-28), and #14528 made a
//! session start open an index without creating one, so tm creates no index for
//! a worktree. The trusty-search 30-day rule evicts an idle one.
//!
//! What: [`is_git_worktree`], the worktree vs plain-clone test the residency
//! route uses.
//!
//! Test: `worktree_index_tests.rs`.

use std::path::Path;

/// Is `path` the root of a git WORKTREE (as opposed to a plain clone)?
///
/// Why: the base-facet and residency paths act on worktrees only. A permissive
/// "is there a `.git` anywhere above me" test would treat any checkout as one.
/// What: a worktree's `.git` is a FILE containing a `gitdir:` pointer, while a
/// primary clone's `.git` is a DIRECTORY. One stat, no subprocess. A submodule
/// also uses a `.git` file; nothing in trusty-mpm hands a submodule root here.
/// Test: `is_git_worktree_matches_git_on_disk_shapes`.
pub fn is_git_worktree(path: &Path) -> bool {
    path.join(".git").is_file()
}

#[cfg(test)]
#[path = "worktree_index_tests.rs"]
mod tests;
