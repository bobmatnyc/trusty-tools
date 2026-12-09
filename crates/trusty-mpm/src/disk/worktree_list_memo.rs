//! One `git worktree list` per repository per survey pass (#13115).
//!
//! Why: the survey asks "who holds this tree's git lock?" once per classified
//! harness tree, and each ask forked `git worktree list --porcelain` over every
//! registered worktree. The forks hold the process-wide malloc lock, so every
//! allocation in the daemon's socket handlers stalled behind them (`tm health`
//! took 3 s with hundreds of worktrees).
//! What: [`WorktreeListMemo`] keeps each repository's list for the length of
//! one pass and answers the lock question from it. It is built by the pass and
//! dropped with it: no TTL, no static, no cross-pass reuse. The destructive
//! reclaim and `tm pr cleanup` never see it; they call the live probe.
//! Test: `a_survey_lists_each_repos_worktrees_once`,
//! `a_failed_worktree_list_keeps_every_tree_it_would_have_judged`,
//! `a_memo_lists_each_repo_once_and_each_repo_separately`,
//! `a_vanished_first_tree_does_not_fail_the_repos_list`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::session_manager::worktree_owner_gate::{LockLiveness, lock_liveness_in};
use crate::session_manager::worktree_registry::RegisteredWorktree;

/// What the survey asks git for: the worktrees registered for the repository
/// that owns the anchor path.
pub(crate) type WorktreeLister<'a> = &'a dyn Fn(&Path) -> Option<Vec<RegisteredWorktree>>;

/// A repository's worktree list, or `None` when git could not give one.
type RepoList = Option<Rc<Vec<RegisteredWorktree>>>;

/// The per-pass memo of registered-worktree lists, keyed by repository.
///
/// Why: see the module doc.
/// What: `lister` is asked at most once per repository key. A failed ask
/// (spawn error, non-zero exit, timeout) is kept as `None` and answered the
/// way the live probe answers it: [`LockLiveness::Refused`], never "unlocked".
/// Test: `a_memo_lists_each_repo_once_and_each_repo_separately`.
pub(crate) struct WorktreeListMemo<'a> {
    lister: WorktreeLister<'a>,
    by_repo: RefCell<HashMap<PathBuf, RepoList>>,
}

impl<'a> WorktreeListMemo<'a> {
    /// An empty memo over `lister`.
    pub(crate) fn new(lister: WorktreeLister<'a>) -> Self {
        Self {
            lister,
            by_repo: RefCell::new(HashMap::new()),
        }
    }

    /// Who holds `path`'s git lock, from the list of the repository `repo`.
    ///
    /// Why: `repo` is the scan's registry root — the checkout whose registry
    /// listed `path`, derived from git's common dir — so every tree of one
    /// repository shares one list.
    /// What: on a miss, lists from `repo` itself and keeps the answer under it;
    /// the judgement is [`lock_liveness_in`], the live probe's own.
    /// Test: `a_survey_lists_each_repos_worktrees_once`,
    /// `a_vanished_first_tree_does_not_fail_the_repos_list`.
    pub(crate) fn lock_liveness(&self, repo: &Path, path: &Path) -> LockLiveness {
        let list = self.list_for(repo);
        lock_liveness_in(path, list.as_deref().map(Vec::as_slice))
    }

    /// The list for `repo`, fetched on the first ask.
    ///
    /// Why: the fetch is anchored at the repository root, which the scan already
    /// listed from successfully. A tree's own directory may be gone (a
    /// registered-but-deleted agent worktree); anchoring there made git exit
    /// non-zero and the failure was memoized for every tree of the repository.
    /// What: one `lister(repo)` call per repository key; a failure is kept as
    /// `None`.
    /// Test: `a_vanished_first_tree_does_not_fail_the_repos_list`.
    fn list_for(&self, repo: &Path) -> RepoList {
        if let Some(hit) = self.by_repo.borrow().get(repo) {
            return hit.clone();
        }
        // #13115: the borrow above is released before the (slow) list runs.
        let fetched = (self.lister)(repo).map(Rc::new);
        self.by_repo
            .borrow_mut()
            .insert(repo.to_path_buf(), fetched.clone());
        fetched
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_memo_lists_each_repo_once_and_each_repo_separately() {
        let calls = Cell::new(0usize);
        let lister = |_: &Path| {
            calls.set(calls.get() + 1);
            Some(Vec::new())
        };
        let memo = WorktreeListMemo::new(&lister);

        memo.lock_liveness(Path::new("/r/a"), Path::new("/r/a/wt1"));
        memo.lock_liveness(Path::new("/r/a"), Path::new("/r/a/wt2"));
        assert_eq!(calls.get(), 1, "same repository: one list");
        memo.lock_liveness(Path::new("/r/b"), Path::new("/r/b/wt1"));
        assert_eq!(calls.get(), 2, "another repository: its own list");
    }

    #[test]
    fn a_failed_list_refuses_every_tree_of_the_repo_and_is_asked_once() {
        let calls = Cell::new(0usize);
        let lister = |_: &Path| {
            calls.set(calls.get() + 1);
            None
        };
        let memo = WorktreeListMemo::new(&lister);

        for tree in ["/r/a/wt1", "/r/a/wt2"] {
            let answer = memo.lock_liveness(Path::new("/r/a"), Path::new(tree));
            assert!(
                matches!(&answer, LockLiveness::Refused(why) if why.contains("could not be asked")),
                "a failed list must refuse, never read as unlocked: {answer:?}"
            );
        }
        assert_eq!(calls.get(), 1);
    }

    /// A registered, unlocked worktree record at `path`.
    fn unlocked(path: &Path) -> RegisteredWorktree {
        RegisteredWorktree {
            path: path.to_path_buf(),
            branch: None,
            bare: false,
            prunable: false,
            locked: false,
            lock_reason: None,
            is_main: false,
        }
    }

    /// Why: the list was anchored at the first classified tree; when that
    /// tree's directory was gone git exited non-zero and every harness tree of
    /// the repository was refused for the pass (#13115 critic round).
    #[test]
    fn a_vanished_first_tree_does_not_fail_the_repos_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_path_buf();
        let gone = repo.join("gone");
        let live_a = repo.join("live-a");
        let live_b = repo.join("live-b");
        std::fs::create_dir_all(&live_a).expect("mkdir live-a");
        std::fs::create_dir_all(&live_b).expect("mkdir live-b");

        let asked: RefCell<Vec<PathBuf>> = RefCell::new(Vec::new());
        // Like `git -C <path> worktree list`: it fails when `path` is missing.
        let lister = |from: &Path| {
            asked.borrow_mut().push(from.to_path_buf());
            from.is_dir()
                .then(|| vec![unlocked(&live_a), unlocked(&live_b)])
        };
        let memo = WorktreeListMemo::new(&lister);

        // The vanished tree is classified first, as in a real scan.
        let _ = memo.lock_liveness(&repo, &gone);
        let a = memo.lock_liveness(&repo, &live_a);
        let b = memo.lock_liveness(&repo, &live_b);

        assert!(
            matches!(a, LockLiveness::Unlocked) && matches!(b, LockLiveness::Unlocked),
            "the live trees must be judged normally: {a:?} {b:?}"
        );
        assert_eq!(
            asked.borrow().as_slice(),
            [repo],
            "one list, anchored at the repository root"
        );
    }
}
