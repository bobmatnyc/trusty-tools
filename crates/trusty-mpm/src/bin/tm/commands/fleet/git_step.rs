//! The git repository step of `tm fleet init` (#8436).
//!
//! Why: `git init` in a bare repository hides it behind a new repository
//! without an origin, and with it the owner, from the launch that follows
//! (#14431).
//! What: [`bare_repository`] answers for a directory in a bare repository
//! before `init` writes anything; [`git_init`] serves every other one.
//! Test: `tests/fleet_init_damaged_bare_14431.rs`, `fleet/tests.rs`.

use std::path::Path;

use anyhow::{Context, bail};
use trusty_mpm::core::{harness_root, launch_policy};

use super::{Step, preflight};

/// The git step for a `dir` that lies in a bare repository; `None` elsewhere.
///
/// What: the repository is left as it is. One git cannot read refuses when an
/// owner policy could be missed ([`launch_policy::refuse_unknown_owner`]), and
/// is otherwise a skipped step that names the damage. Writes nothing. A `dir`
/// that does not exist yet is judged by the nearest folder above it.
/// Test: `fleet_init_refuses_a_damaged_bare_repository_when_an_owner_config_exists_14431`,
/// `fleet_init_goes_on_in_a_damaged_bare_repository_without_an_owner_config_14431`,
/// `fleet_init_leaves_a_bare_repository_as_it_is_14431`.
pub(super) fn bare_repository(dir: &Path) -> anyhow::Result<Option<Step>> {
    let at = dir.ancestors().find(|a| a.is_dir()).unwrap_or(dir);
    match harness_root::read_bare_repository(at) {
        None => Ok(None),
        Some(Ok(())) => Ok(Some(Step::Unchanged(
            "bare git repository (no `git init`)".to_owned(),
        ))),
        Some(Err(why)) => {
            launch_policy::refuse_unknown_owner(at)?;
            Ok(Some(Step::Skipped(format!(
                "`git init`: a bare repository is there that git cannot read ({why}); repair it"
            ))))
        }
    }
}

/// `git init` in `dir` unless it already holds a repository. Adds no remote.
pub(super) fn git_init(dir: &Path) -> anyhow::Result<Step> {
    if dir.join(".git").exists() {
        return Ok(Step::Unchanged(
            "git repository (no remote added)".to_owned(),
        ));
    }
    let out = preflight::git()
        .args(["init", "--quiet"])
        .arg(dir)
        .output()
        .context("failed to run `git init`")?;
    if !out.status.success() {
        bail!(
            "`git init` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(Step::Changed(
        "initialised a local git repository with no remote".to_owned(),
    ))
}
