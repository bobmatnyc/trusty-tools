//! `ta settings project get|set`: an instance's project directory (#14063).
//!
//! Why: the native app shows and changes the folder an instance serves.
//! What: [`view`] reads `project_dir` from the instance's `config.toml` with
//! [`read_home_config`], with the file's revision, its state and any other
//! instance claiming the same directory. [`set`] writes through
//! [`set_project_dir_if`], which compares the revision and writes under one
//! file lock and refuses a directory another instance claims.
//! Test: `super::tests::project_tests`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{SettingsError, read_optional, revision_of};
use crate::assistants::project::{read_home_config, set_project_dir_if};
use crate::assistants::{
    AssistantError, AssistantHome, AssistantInstanceId, ProjectClaim, project_claims,
};

/// The revision of `home`'s `config.toml`.
fn current_revision(home: &AssistantHome) -> Result<String, SettingsError> {
    Ok(revision_of(
        read_optional(&home.config_path())?
            .as_deref()
            .unwrap_or_default(),
    ))
}

/// A failed config read, as a failure that names the file.
fn failed(e: AssistantError) -> SettingsError {
    SettingsError::Failed(e.to_string())
}

/// The declared `project_dir` of `home`, verbatim; `None` when unset.
///
/// # Errors
///
/// [`SettingsError::Failed`] when `config.toml` cannot be read or parsed.
pub(crate) fn declared_dir(home: &AssistantHome) -> Result<Option<PathBuf>, SettingsError> {
    Ok(read_home_config(home)
        .map_err(failed)?
        .and_then(|c| c.project_dir))
}

/// The canonical project directory of `home`, for a read that needs one.
///
/// What: `Ok(None)` when unset. A declared directory that is gone or not
/// usable is [`SettingsError::Invalid`] naming it, never `None`.
/// Test: `super::tests::project_tests::a_missing_project_dir_reads_missing`.
pub(crate) fn usable_dir(home: &AssistantHome) -> Result<Option<PathBuf>, SettingsError> {
    let Some(declared) = declared_dir(home)? else {
        return Ok(None);
    };
    match claim(home, &declared).resolve() {
        Ok(Some(dir)) => Ok(Some(dir)),
        Ok(None) => Err(SettingsError::Invalid(format!(
            "the project directory `{}` does not exist; set it again",
            declared.display()
        ))),
        Err(e) => Err(SettingsError::Invalid(e.to_string())),
    }
}

fn claim(home: &AssistantHome, declared: &Path) -> ProjectClaim {
    ProjectClaim {
        id: home.id().clone(),
        declared: declared.to_path_buf(),
        config: home.config_path(),
    }
}

/// The first instance other than `id` under `root` whose claim is `dir`.
fn other_claimant(
    root: &Path,
    id: &AssistantInstanceId,
    dir: &Path,
) -> Result<Option<String>, SettingsError> {
    Ok(project_claims(root)
        .map_err(failed)?
        .into_iter()
        .find(|c| &c.id != id && c.canonical().as_deref() == Some(dir))
        .map(|c| c.id.to_string()))
}

/// `{revision, instance, project_dir, state, claimed_by}` for `home`.
///
/// What: `state` is `unset` with no `project_dir`, `ok` for an existing
/// absolute directory, `missing` for one that is gone and `invalid` for one
/// that is relative or not a directory. `claimed_by` names another instance
/// claiming the same canonical directory, else null.
///
/// # Errors
///
/// [`SettingsError::Failed`] when this or another home's `config.toml`
/// cannot be read or parsed.
/// Test: `super::tests::project_tests::an_unset_project_reads_unset_with_a_revision`,
/// `super::tests::project_tests::a_missing_project_dir_reads_missing`.
pub fn view(root: &Path, home: &AssistantHome) -> Result<Value, SettingsError> {
    let revision = current_revision(home)?;
    let declared = declared_dir(home)?;
    let (state, claimed_by) = match &declared {
        None => ("unset", None),
        Some(declared) => match claim(home, declared).resolve() {
            Ok(Some(dir)) => ("ok", other_claimant(root, home.id(), &dir)?),
            Ok(None) => ("missing", None),
            Err(_) => ("invalid", None),
        },
    };
    Ok(json!({
        "revision": revision,
        "instance": home.id().as_str(),
        "project_dir": declared.map(|d| d.to_string_lossy().into_owned()),
        "state": state,
        "claimed_by": claimed_by,
    }))
}

/// Write `raw` as `home`'s project directory when `revision` is current.
///
/// What: a revision other than the file's is [`SettingsError::StaleRevision`]
/// and writes nothing. A directory another instance claims is
/// [`SettingsError::Claimed`]; a relative or absent directory is
/// [`SettingsError::Invalid`]. Returns [`view`] after the write.
/// Test: `super::tests::project_tests::set_writes_the_dir_and_returns_a_new_revision`,
/// `super::tests::project_tests::a_stale_revision_is_refused_and_writes_nothing`,
/// `super::tests::project_tests::a_dir_another_instance_claims_is_refused`,
/// `super::tests::project_tests::a_lost_race_is_stale_and_keeps_the_winner`.
pub fn set(
    root: &Path,
    home: &AssistantHome,
    raw: &Path,
    revision: &str,
) -> Result<Value, SettingsError> {
    // #14063: the revision is compared and written under one file lock.
    let written = set_project_dir_if(root, home, raw, |text| revision_of(text) == revision)
        .map_err(|e| match e {
            AssistantError::ProjectDirConflict { .. } => SettingsError::Claimed(e.to_string()),
            AssistantError::InvalidProjectDir { .. } => SettingsError::Invalid(e.to_string()),
            other => failed(other),
        })?;
    if written.is_none() {
        return Err(SettingsError::StaleRevision("project"));
    }
    view(root, home)
}
