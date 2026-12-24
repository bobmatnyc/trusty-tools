//! The project-folder test that runs before the project-bound ensure stages.
//!
//! Why (#13727): `tctl install` run outside a project installed the member and
//! then exited 2, because the palace stage cannot name a palace there. A
//! missing project folder is a reason to skip; a test that could not look is a
//! failure, and must never read as "missing".
//! What: [`find`] answers present, missing or error; [`REASON`] and [`HINT`]
//! are the two texts every report prints for a skipped stage.
//! Test: `project_folder_tests.rs`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use trusty_common::palace_resolve::{find_project_root, main_worktree_root, PROJECT_MARKERS};
use trusty_common::refuse_unindexable_root_against;

/// Why a project-bound stage was skipped.
pub const REASON: &str = "no project folder";

/// The one command that runs the skipped stages.
pub const HINT: &str = "run `tctl ensure` inside a project folder";

/// Find the project folder `start` is in; the `home` folder is never one.
///
/// Why: the answer decides between running and skipping the stages, so it uses
/// the two lookups `resolve_palace_for_project` uses, in the same order. The
/// home folder holds `.trusty-tools` after `tm install`, which is also a project
/// marker, so the root that was found is checked too, not only `start`.
/// What: `Ok(Some(_))` when either lookup finds a root that is neither `home`
/// nor the filesystem root. Those lookups read an I/O error as "not here", so a
/// miss is confirmed: `Ok(None)` only when `start` resolves and every marker
/// from it up to the first marked folder, or to `/`, could be checked. Anything
/// that could not be checked is `Err`.
/// With no `home`, or one that cannot be read, only the filesystem root is
/// refused: a marked folder counts as a project and the stages run, so a
/// failure there stays a failure and never becomes a skip.
/// Test: `find_agrees_with_the_palace_resolver`,
/// `an_unanswerable_folder_test_fails_the_stages`,
/// `the_home_folder_is_never_a_project`, `a_project_below_home_is_found`,
/// `without_a_home_only_the_filesystem_root_is_refused`.
pub fn find(start: &Path, home: Option<&Path>) -> Result<Option<PathBuf>> {
    // #13727: compares by file identity, so a symlinked home still matches.
    let is_project = |root: &PathBuf| refuse_unindexable_root_against(root, home).is_none();
    // Both are asked: a home under git must not hide a marked project below it.
    let found = main_worktree_root(start)
        .filter(is_project)
        .or_else(|| find_project_root(start).filter(is_project));
    if found.is_some() {
        return Ok(found);
    }
    let real = std::fs::canonicalize(start)
        .with_context(|| format!("cannot resolve {}", start.display()))?;
    for dir in real.ancestors() {
        for marker in PROJECT_MARKERS {
            let path = dir.join(marker);
            let present = path
                .try_exists()
                .with_context(|| format!("cannot check {}", path.display()))?;
            // The nearest marked folder decides: the refused home or `/`, or a
            // project created since the lookups above.
            if present {
                return Ok(find_project_root(dir).filter(is_project));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "project_folder_tests.rs"]
mod tests;
