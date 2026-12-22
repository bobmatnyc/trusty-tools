//! `ta settings profile get|set`: the user profile (#14063).
//!
//! Why: the native app shows and edits the profile `ta config profile`
//! keeps in `~/.trusty-agents/user.toml`.
//! What: [`view_at`] reads the file strictly: unlike [`UserProfile::load`],
//! a missing file is [`SettingsError::NotFound`] and a malformed one
//! [`SettingsError::Failed`], never `None`. [`patch_at`] checks the revision,
//! changes only the fields given, and writes atomically.
//! Test: `super::tests::profile_tests`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{SettingsError, read_optional, revision_of};
use crate::identity::user_profile::UserProfile;

/// One profile field a patch may change.
/// Test: `super::tests::profile_tests::patch_changes_only_the_given_fields`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileField {
    Name,
    Email,
    Timezone,
    Location,
    PreferredModel,
}

impl ProfileField {
    /// The field a `ta settings profile set` flag names.
    pub fn from_flag(flag: &str) -> Option<Self> {
        Some(match flag {
            "--name" => Self::Name,
            "--email" => Self::Email,
            "--timezone" => Self::Timezone,
            "--location" => Self::Location,
            "--preferred-model" => Self::PreferredModel,
            _ => return None,
        })
    }

    /// The JSON key of the field.
    pub fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Email => "email",
            Self::Timezone => "timezone",
            Self::Location => "location",
            Self::PreferredModel => "preferred_model",
        }
    }
}

/// `~/.trusty-agents/user.toml`, the path [`UserProfile::profile_path`]
/// names, without its panic when there is no home directory.
///
/// # Errors
///
/// [`SettingsError::Failed`] when no home directory resolves.
pub fn profile_path() -> Result<PathBuf, SettingsError> {
    let home = dirs::home_dir()
        .ok_or_else(|| SettingsError::Failed("no home directory resolves".into()))?;
    Ok(crate::assistants::app_dir(&home).join("user.toml"))
}

/// The raw text and the parsed profile at `path`.
fn load(path: &Path) -> Result<(String, UserProfile), SettingsError> {
    let raw = read_optional(path)?.ok_or_else(|| {
        SettingsError::NotFound(
            "no user profile is set; run `ta config profile set --name <name>`".into(),
        )
    })?;
    let profile: UserProfile = toml::from_str(&raw).map_err(|e| {
        // The parser's first line names the position, never the values.
        let first = e
            .to_string()
            .lines()
            .next()
            .unwrap_or("invalid TOML")
            .to_owned();
        SettingsError::Failed(format!("the user profile does not parse: {first}"))
    })?;
    Ok((raw, profile))
}

/// `{revision, name, email, timezone, location, preferred_model, created_at}`;
/// an unset optional field is null.
///
/// # Errors
///
/// [`SettingsError::NotFound`] for no file, [`SettingsError::Failed`] for one
/// that cannot be read or parsed.
/// Test: `super::tests::profile_tests::a_missing_profile_is_not_found`,
/// `super::tests::profile_tests::a_malformed_profile_is_a_failure`.
pub fn view_at(path: &Path) -> Result<Value, SettingsError> {
    let (raw, p) = load(path)?;
    Ok(json!({
        "revision": revision_of(&raw),
        "name": p.name,
        "email": p.email,
        "timezone": p.timezone,
        "location": p.location,
        "preferred_model": p.preferred_model,
        "created_at": p.created_at,
    }))
}

/// Change `changes` in the profile at `path` when `revision` is current.
///
/// What: a revision other than the file's is [`SettingsError::StaleRevision`]
/// and writes nothing. No change, a blank value, or a timezone that is not an
/// IANA name is [`SettingsError::Invalid`]. Every other field keeps its value.
/// Returns [`view_at`] after the write.
/// Test: `super::tests::profile_tests::patch_changes_only_the_given_fields`,
/// `super::tests::profile_tests::a_stale_profile_revision_is_refused_and_writes_nothing`,
/// `super::tests::profile_tests::blank_values_and_bad_zones_are_refused`.
pub fn patch_at(
    path: &Path,
    revision: &str,
    changes: &[(ProfileField, String)],
) -> Result<Value, SettingsError> {
    if changes.is_empty() {
        return Err(SettingsError::Invalid("the patch changes no field".into()));
    }
    let (raw, mut profile) = load(path)?;
    if revision_of(&raw) != revision {
        return Err(SettingsError::StaleRevision("profile"));
    }
    for (field, value) in changes {
        let value = value.trim();
        if value.is_empty() {
            return Err(SettingsError::Invalid(format!(
                "`{}` cannot be cleared",
                field.key()
            )));
        }
        if *field == ProfileField::Timezone {
            crate::plan::parse_zone(value).map_err(|e| SettingsError::Invalid(e.to_string()))?;
        }
        let value = value.to_owned();
        match field {
            ProfileField::Name => profile.name = value,
            ProfileField::Email => profile.email = Some(value),
            ProfileField::Timezone => profile.timezone = Some(value),
            ProfileField::Location => profile.location = Some(value),
            ProfileField::PreferredModel => profile.preferred_model = Some(value),
        }
    }
    let text = toml::to_string_pretty(&profile)
        .map_err(|e| SettingsError::Failed(format!("the user profile cannot be written: {e}")))?;
    crate::state_writer::atomic_write(path, text.as_bytes()).map_err(|e| {
        SettingsError::Failed(format!("`{}` could not be written: {e}", path.display()))
    })?;
    view_at(path)
}
