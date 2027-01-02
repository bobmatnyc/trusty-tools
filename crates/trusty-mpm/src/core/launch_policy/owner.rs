//! Which owner a session's cwd belongs to (#8988 PR 1a).
//!
//! Why: the owner file lives at `<repos_root>/<owner>/`, so a session must map
//! its cwd — a main checkout, a linked worktree, a managed `.worktrees/<id>`,
//! or a checkout outside the managed tree — to one owner.
//! What: [`owner_for`] resolves the checkout root with
//! `harness_root::try_harness_root_for` (the cwd itself when it is not in a git
//! repo). Under `repos_root` at depth ≥ 2 the first segment is the
//! owner; at depth 1 there is none. Outside `repos_root` the owner is the one
//! the `origin` remote names, matched case-insensitively against the owner
//! directories present.
//! Test: `owner_tests.rs`.

use std::path::{Component, Path, PathBuf};

use super::schema::is_owner_name;

/// The owner `cwd` belongs to, or `None` when it belongs to none.
///
/// Why: see the module doc. #14431: no owner means no owner layer, so a failed
/// git read must not read as "no owner".
/// What: see the module doc. No repository, no origin and an unparsable URL are
/// `Ok(None)`. When git cannot read the repository, a `cwd` at depth >= 2 under
/// `repos_root` still has the owner its path names; any other `cwd` is `Err`.
/// Test: `a_checkout_under_the_repos_root_belongs_to_its_first_segment`,
/// `a_linked_worktree_belongs_to_its_main_checkouts_owner`,
/// `a_depth_one_directory_has_no_owner`,
/// `a_checkout_outside_the_tree_belongs_to_its_origin_owner`,
/// `a_directory_outside_the_tree_with_no_origin_has_no_owner`,
/// `every_bare_layout_belongs_to_its_origin_owner_14431`,
/// `a_damaged_repository_never_takes_the_owner_around_it_14431`,
/// `a_repository_git_cannot_read_is_an_error_not_ownerless_14431`,
/// `one_git_timeout_is_retried_and_two_stay_an_error_14436`.
pub fn owner_for(cwd: &Path, repos_root: &Path) -> Result<Option<String>, String> {
    // #14436: one git timeout on a busy host must not refuse the launch; ask
    // once more. A second failure is returned as before, so the caller still
    // refuses or names the reason, never skips the policy silently.
    match owner_once(cwd, repos_root) {
        Err(first) if names_a_timeout(&first) => owner_once(cwd, repos_root)
            .map_err(|second| format!("{second} (after one retry; first try: {first})")),
        other => other,
    }
}

/// Does `reason` report a git call killed at its budget?
///
/// What: matches the text both timeout forms share, `BoundedError::TimedOut`'s
/// `Display` and `git_origin::probe_error`'s timeout arm.
/// Test: `one_git_timeout_is_retried_and_two_stay_an_error_14436`.
fn names_a_timeout(reason: &str) -> bool {
    reason.contains("did not answer within")
}

/// One attempt at [`owner_for`].
fn owner_once(cwd: &Path, repos_root: &Path) -> Result<Option<String>, String> {
    let found = crate::core::harness_root::try_harness_root_for(cwd);
    let root = match &found {
        Ok(Some(root)) => canonical(root),
        Ok(None) | Err(_) => canonical(cwd),
    };
    let repos_root = canonical(repos_root);

    if let Some(rest) = strip_prefix_ignore_case(&root, &repos_root) {
        let segments: Vec<_> = rest
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect();
        return match segments.as_slice() {
            [owner, _, ..] if is_owner_name(owner) => Ok(Some((*owner).to_string())),
            // #14431: no owner in the path, and git did not say whose it is.
            _ => found.map(|_| None),
        };
    }

    // #14431: a failed read is an error; only "no repository" has no owner.
    if found?.is_none() {
        return Ok(None);
    }
    let Some(gh) = origin_url(cwd)?
        .and_then(|url| trusty_common::github_path::parse_github_path(&url))
        .filter(|gh| is_owner_name(&gh.owner))
    else {
        return Ok(None);
    };
    // A local owner directory spelled in another case is the same owner.
    let on_disk = std::fs::read_dir(&repos_root).ok().and_then(|entries| {
        entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .find(|name| name.eq_ignore_ascii_case(&gh.owner))
    });
    Ok(Some(on_disk.unwrap_or(gh.owner)))
}

/// The `origin` URL of the repository `cwd` is in.
///
/// Why: git reports "no origin" for a bare repository the call does not name
/// (#14431).
/// What: a bare repository by name; any other through `cwd`, which also works
/// in a worktree of a bare clone and in a folder whose `.git` is bare.
/// Test: `every_bare_layout_belongs_to_its_origin_owner_14431`.
fn origin_url(cwd: &Path) -> Result<Option<String>, String> {
    use crate::core::git_origin::{origin_url_from, origin_url_of_bare};
    match crate::core::harness_root::bare_git_dir_outside_a_checkout(cwd) {
        Some(git_dir) => origin_url_of_bare(&git_dir),
        None => origin_url_from(cwd),
    }
}

/// Why an owner policy could be missed on this host, or `None` when none can.
///
/// Why: an unknown owner matters only when some owner has a policy (#14431).
/// What: `Some` names the first owner file directly below a folder of
/// `repos_root`, or the read that failed. `None` only when every folder was
/// read and holds none, or `repos_root` does not exist.
/// Test: `a_launch_whose_owner_git_cannot_tell_is_refused_14431`,
/// `an_unknown_owner_launches_with_a_notice_when_no_owner_file_exists_14431`,
/// `an_unknown_owner_is_refused_when_the_repos_root_cannot_be_listed_14431`.
pub(super) fn policy_at_risk(repos_root: &Path) -> Option<String> {
    use std::io::ErrorKind::{NotADirectory, NotFound};

    let failed =
        |path: &Path, e: std::io::Error| Some(format!("cannot read {}: {e}", path.display()));
    let entries = match std::fs::read_dir(repos_root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == NotFound => return None,
        Err(e) => return failed(repos_root, e),
    };
    for entry in entries {
        let file = match entry {
            Ok(entry) => entry.path().join(super::schema::OWNER_FILE),
            Err(e) => return failed(repos_root, e),
        };
        match file.symlink_metadata() {
            Ok(_) => return Some(format!("{} exists", file.display())),
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {}
            Err(e) => return failed(&file, e),
        }
    }
    None
}

/// `path` canonicalized, or as given when it cannot be.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `path` with `prefix` stripped, comparing components case-insensitively.
fn strip_prefix_ignore_case(path: &Path, prefix: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for want in prefix.components() {
        let got = rest.next()?;
        if !got
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&want.as_os_str().to_string_lossy())
        {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
