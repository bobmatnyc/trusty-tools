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
/// `a_bare_repository_and_its_worktree_belong_to_their_origin_owner_14431`,
/// `a_repository_git_cannot_read_is_an_error_not_ownerless_14431`.
pub fn owner_for(cwd: &Path, repos_root: &Path) -> Result<Option<String>, String> {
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
    let Some(gh) = origin_url(cwd, &root)?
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

/// The `origin` URL of the repository `cwd` is in, whose checkout is `root`.
///
/// Why: git reports "no origin" for a bare repository the call does not name,
/// so `root` cannot be asked when it is one (#14431).
/// What: a bare repository by name; a `root` with a `.git` entry directly;
/// otherwise through `cwd`, a worktree that shares the configuration.
/// Test: `a_bare_repository_and_its_worktree_belong_to_their_origin_owner_14431`.
fn origin_url(cwd: &Path, root: &Path) -> Result<Option<String>, String> {
    use crate::core::git_origin::{get_origin_url, origin_url_of_bare};
    match crate::core::harness_root::bare_git_dir_outside_a_checkout(cwd) {
        Some(git_dir) => origin_url_of_bare(&git_dir),
        None if root.join(".git").symlink_metadata().is_ok() => get_origin_url(root),
        None => get_origin_url(cwd),
    }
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
