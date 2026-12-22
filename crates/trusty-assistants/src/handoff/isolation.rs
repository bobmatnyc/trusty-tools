//! The isolated coding directory a tm or tc handoff binds (#12453).
//!
//! Why: the owner ruled that every assistant may reach Trusty Code, each
//! through one isolated project directory. A directory that is missing, the
//! user's home, a parent of it, or one another assistant also uses would let
//! a coding run reach work that is not this assistant's.
//! What: [`check_isolated_under`] refuses those cases with a
//! [`ProjectDirRefusal`]. It never picks another directory. See #12453: the
//! user home is always the caller's argument, read once by [`user_home`].
//! Test: `super::tests::isolation_tests` — the whole module.

use std::path::{Path, PathBuf};

use thiserror::Error;

use super::approvals::ApprovalError;
use super::project_dir;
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

/// The process user's home directory, read once by an entry point.
///
/// Why: #12453 — `ta approve` and the ask path's `propose_handoff` read it
/// here and pass it down; nothing under [`required_project_dir`] reads `$HOME`,
/// so the check cannot race a test that changes it.
/// What: [`dirs::home_dir`]. `None` is refused later as
/// [`ProjectDirRefusal::Unchecked`], never a pass.
/// Test: `super::tests::isolation_tests::an_unresolvable_user_home_is_refused`.
// See #12453: the one production reader of the user home for this check.
pub(crate) fn user_home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// The instance's project dir as configured, or [`ApprovalError::ProjectDirUnset`];
/// [`ApprovalError::ProjectDirNotIsolated`] unless [`check_isolated_under`]
/// passes against the caller's `user_home`.
/// Test: `super::tests::isolation_tests::isolated_refuses_a_missing_project_dir`,
/// `super::tests::isolation_tests::an_unresolvable_user_home_is_refused`.
// See #12453: moved from approvals.rs; the user home is a parameter.
pub(super) fn required_project_dir(
    home: &AssistantHome,
    user_home: Option<&Path>,
) -> Result<PathBuf, ApprovalError> {
    let instance = || home.id().to_string();
    let dir = project_dir(home)?.ok_or_else(|| ApprovalError::ProjectDirUnset {
        instance: instance(),
    })?;
    // See #12453: checked on the resolved path; the configured one is recorded.
    check_isolated_under(home, &dir, user_home).map_err(|reason| {
        ApprovalError::ProjectDirNotIsolated {
            instance: instance(),
            reason,
        }
    })?;
    Ok(dir)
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
