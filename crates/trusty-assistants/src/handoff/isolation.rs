//! The isolated coding directory a tm or tc handoff binds (#12453).
//!
//! Why: the owner ruled that every assistant may reach Trusty Code, each
//! through one isolated project directory. A directory that is missing, the
//! user's home, a parent of it, or one another assistant also uses would let
//! a coding run reach work that is not this assistant's.
//! What: [`check_isolated`] refuses those cases with a [`ProjectDirRefusal`].
//! It never picks another directory.
//! Test: `super::tests::isolation_tests` — the whole module.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::assistants::{AssistantError, AssistantHome, canonical_project_dir, project_claims};

/// Why a configured `project_dir` is not an isolated coding directory.
/// Test: `super::tests::isolation_tests::isolated_refuses_a_missing_project_dir`.
#[derive(Debug, Error)]
pub enum ProjectDirRefusal {
    /// Not an absolute, existing directory once resolved.
    #[error(transparent)]
    NotUsable(AssistantError),
    /// The user's home directory, or a directory that contains it.
    #[error("project directory `{}` is your home directory or a parent of it", .0.display())]
    HomeOrParent(PathBuf),
    /// Another assistant's `project_dir` resolves to the same directory.
    #[error("project directory `{}` is also assistant `{other}`'s project_dir", dir.display())]
    Shared { dir: PathBuf, other: String },
    /// The user's home or the other assistants' configs could not be read.
    #[error("project directory `{}` could not be checked: {reason}", dir.display())]
    Unchecked { dir: PathBuf, reason: String },
}

/// [`check_isolated_under`] with the process user's home directory.
///
/// Why: #12453 — the production entry point; tests inject the user home.
/// What: reads the home from [`dirs::home_dir`]; none known is
/// [`ProjectDirRefusal::Unchecked`], never a pass.
/// Test: `super::tests::isolation_tests::isolated_accepts_a_distinct_existing_directory`.
pub(crate) fn check_isolated(home: &AssistantHome, dir: &Path) -> Result<(), ProjectDirRefusal> {
    check_isolated_under(home, dir, dirs::home_dir().as_deref())
}

/// Refuse `dir` unless it is an isolated coding directory for `home`.
///
/// Why: #12453 — see the module doc.
/// What: `dir` must be absolute and resolve to an existing directory
/// ([`canonical_project_dir`]). The resolved path must not equal
/// `user_home` or contain it. No other instance under `home`'s assistants
/// root ([`project_claims`]) may declare a `project_dir` that resolves to it;
/// an unreadable claim list refuses. Precondition: none; postcondition:
/// `Ok(())` only when all three checks pass.
/// Test: `super::tests::isolation_tests::isolated_refuses_the_users_home`,
/// `super::tests::isolation_tests::isolated_refuses_a_parent_of_the_users_home`,
/// `super::tests::isolation_tests::isolated_refuses_a_project_dir_another_assistant_uses`.
pub(crate) fn check_isolated_under(
    home: &AssistantHome,
    dir: &Path,
    user_home: Option<&Path>,
) -> Result<(), ProjectDirRefusal> {
    let unchecked = |reason: String| ProjectDirRefusal::Unchecked {
        dir: dir.to_path_buf(),
        reason,
    };
    let canonical = canonical_project_dir(dir).map_err(ProjectDirRefusal::NotUsable)?;
    let user_home = user_home.ok_or_else(|| unchecked("no home directory is known".into()))?;
    let user_home = user_home
        .canonicalize()
        .map_err(|e| unchecked(format!("the home directory cannot be resolved ({e})")))?;
    if user_home.starts_with(&canonical) {
        return Err(ProjectDirRefusal::HomeOrParent(dir.to_path_buf()));
    }
    let root = home
        .path()
        .parent()
        .ok_or_else(|| unchecked("the assistant home has no parent".into()))?;
    let claims = project_claims(root).map_err(|e| unchecked(e.to_string()))?;
    for claim in claims.iter().filter(|c| &c.id != home.id()) {
        if claim.canonical().as_ref() == Some(&canonical) {
            return Err(ProjectDirRefusal::Shared {
                dir: dir.to_path_buf(),
                other: claim.id.to_string(),
            });
        }
    }
    Ok(())
}
