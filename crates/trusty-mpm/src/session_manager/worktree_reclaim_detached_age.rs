//! Gate 5's idle-window refusal for a detached HEAD (#13959).
//!
//! Why: a detached HEAD at the tip of `origin/main` satisfies the #8721
//! landed-content admission, and #7771 (f)'s published route, the moment
//! `git worktree add --detach` creates it. On 2026-12-21 the hourly sweep
//! removed two operator trees minutes after creation, between a
//! `terraform plan` and its `apply`. Landed content proves a tree holds no
//! unsaved commits; it does not prove nobody is still working in it.
//! What: [`detached_age_refusal`] keeps a detached tree whose git dir (its
//! `HEAD` and `index`) changed within [`DETACHED_IDLE_WINDOW`]. A HEAD git
//! cannot classify, or an age it cannot read, keeps the tree too. Branch trees
//! and a merged pull request's own head are unchanged.
//! Test: `worktree_reclaim_detached_age_tests`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::worktree_reclaim::BranchPrState;
use super::worktree_safety::git_stdout;

/// How long a detached tree's git dir must sit unchanged before the
/// landed-content or published route may reclaim it (#13959).
pub(crate) const DETACHED_IDLE_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// The git-dir files whose mtimes date a tree's last git activity.
const ACTIVITY_FILES: [&str; 2] = ["HEAD", "index"];

/// Gate 5's refusal for a detached HEAD still inside the idle window, or `None`
/// when the age gate does not apply or is satisfied (#13959).
///
/// Why: see the module doc. Both states a detached HEAD resolves to —
/// `Unknown` (landed content and the published route) and `LookupFailed` (the
/// published route, #8721) — must ask this first. `NoPr` is a by-name answer,
/// so only a branch has it.
/// What: `None` for any other pull-request state, and for a HEAD on a branch.
/// Otherwise `None` only when the newest of the git dir's `HEAD` and `index`
/// mtimes is at least [`DETACHED_IDLE_WINDOW`] old. A failed HEAD read, a
/// failed git-dir lookup, an unreadable mtime and an mtime in the future each
/// refuse, naming the age.
/// Test: `worktree_13959_a_fresh_detached_tree_is_refused_at_gate_5`,
/// `worktree_13959_an_idle_detached_tree_passes_the_age_gate`,
/// `worktree_13959_an_unreadable_age_keeps_the_tree`,
/// `worktree_13959_a_failed_git_command_keeps_the_tree`,
/// `worktree_13959_a_future_mtime_keeps_the_tree`,
/// `worktree_13959_branch_trees_and_merged_heads_skip_the_age_gate`.
pub(crate) fn detached_age_refusal(path: &Path, pr: &BranchPrState) -> Option<String> {
    detached_age_refusal_at(path, pr, SystemTime::now())
}

/// [`detached_age_refusal`], judged at `now`.
pub(super) fn detached_age_refusal_at(
    path: &Path,
    pr: &BranchPrState,
    now: SystemTime,
) -> Option<String> {
    if !matches!(
        pr,
        BranchPrState::Unknown | BranchPrState::LookupFailed { .. }
    ) {
        return None;
    }
    // #13959: fail closed — a HEAD git cannot classify is never assumed a branch.
    match git_stdout(path, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        Ok(name) if name.trim() != "HEAD" => return None,
        Ok(_) => {}
        Err(e) => {
            return Some(unreadable(&format!(
                "pull-request state could not be determined and HEAD could not be classified: \
                 {e}"
            )));
        }
    }
    let window = hours(DETACHED_IDLE_WINDOW);
    match idle_for(path, now) {
        Ok(idle) if idle >= DETACHED_IDLE_WINDOW => None,
        Ok(idle) => Some(format!(
            "a detached HEAD whose git dir was last active {} ago, inside the {window} idle \
             window; its age says someone may still be working in it, so it is kept (#13959)",
            hours(idle)
        )),
        Err(e) => Some(unreadable(&e)),
    }
}

/// The refusal for an age that could not be read.
fn unreadable(why: &str) -> String {
    format!(
        "a detached HEAD whose age could not be read ({why}), so it cannot be shown idle for \
         the {} window and is kept (#13959)",
        hours(DETACHED_IDLE_WINDOW)
    )
}

/// Time since the newest of the git dir's [`ACTIVITY_FILES`] mtimes.
fn idle_for(path: &Path, now: SystemTime) -> Result<Duration, String> {
    let git_dir = PathBuf::from(git_stdout(path, &["rev-parse", "--absolute-git-dir"])?.trim());
    let mut newest: Option<SystemTime> = None;
    for leaf in ACTIVITY_FILES {
        let file = git_dir.join(leaf);
        let modified = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .map_err(|e| format!("the mtime of {} could not be read: {e}", file.display()))?;
        newest = Some(newest.map_or(modified, |n| n.max(modified)));
    }
    let newest = newest.ok_or_else(|| "no activity file was read".to_string())?;
    now.duration_since(newest).map_err(|_| {
        format!(
            "the last activity in {} is in the future, so its age is unknown",
            git_dir.display()
        )
    })
}

/// `d` as hours and minutes, e.g. `0h05m`.
fn hours(d: Duration) -> String {
    let mins = d.as_secs() / 60;
    format!("{}h{:02}m", mins / 60, mins % 60)
}

#[cfg(test)]
#[path = "worktree_reclaim_detached_age_tests.rs"]
mod worktree_reclaim_detached_age_tests;
