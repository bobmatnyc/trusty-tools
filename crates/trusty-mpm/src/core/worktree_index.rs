//! The worktree test shared by the trusty-search paths, and the first index of
//! a session worktree.
//!
//! Why: #5060 registered every new worktree with trusty-search at CREATION
//! time, and #10534 removed that path (owner ruling 2026-11-28). #14528 made a
//! session start load-only and gave back one case: a worktree tm makes FOR A
//! SESSION gets its index built once, when it is made. No other worktree does:
//! not an agent worktree, not a plain `git worktree add`. The trusty-search
//! 30-day rule evicts an idle index.
//!
//! What: [`is_git_worktree`], the worktree vs plain-clone test the residency
//! route uses, and [`build_session_worktree_index`], called only by
//! `inproject::create_session_worktree_recorded`.
//!
//! Test: `worktree_index_tests.rs`.

use std::path::Path;

use trusty_common::search_index::{
    IndexOptions, IndexRegistration, ProjectIndexState, ensure_project_indexed_reporting_as,
    open_project_index,
};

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

/// Create the index of a new session worktree and queue its first build
/// (#14528).
///
/// Why: a session start only opens an index, so without this a session in a
/// fresh worktree has none.
/// What: opens the index at `worktree` first. Only when the daemon has none
/// does it create one, without the vector lane as for every worktree, and
/// queue one build. Answers what is wrong, or `None`; it never fails the
/// worktree. A build that is accepted and then fails leaves an empty index,
/// which the session start reports with the command that builds it. A test
/// process sends nothing.
/// Test: `a_session_worktree_gets_one_first_build_14528`,
/// `a_worktree_whose_index_exists_is_not_built_again_14528`,
/// `a_worktree_session_is_pinned_to_its_own_unloaded_index_14528`.
pub(crate) fn build_session_worktree_index(worktree: &Path) -> Option<String> {
    let missing = |why: String| {
        let at = worktree.display();
        Some(format!(
            "{at} has no search index: {why}; run `trusty-search index {at}` to build it"
        ))
    };
    let found = open_project_index(worktree);
    match &found.state {
        ProjectIndexState::NotIndexed | ProjectIndexState::NotListed => {}
        ProjectIndexState::Unavailable(why) if found.index_id.is_none() => {
            return missing(why.clone());
        }
        _ => return found.problem(),
    }
    let made = ensure_project_indexed_reporting_as(worktree, None, IndexOptions::default());
    match made.registration {
        IndexRegistration::Confirmed | IndexRegistration::SkippedUnderTest => None,
        other => missing(format!("trusty-search did not confirm it ({other:?})")),
    }
}

#[cfg(test)]
#[path = "worktree_index_tests.rs"]
mod tests;
