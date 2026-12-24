//! The rules for a project root (#14069).
//!
//! Why: the discovered registry listed the filesystem root, the home
//! directory and the temp directory as projects. A root grants every linked
//! assistant the whole tree under it, so those three are never a root.
//! What: [`checked`] admits an absolute, existing directory and returns its
//! canonical form; [`lookup`] is the form a removal matches.
//! Test: `super::tests::bad_roots_are_invalid`,
//! `super::tests::add_root_stores_the_canonical_path`.

use std::path::{Path, PathBuf};

use crate::settings::SettingsError;

/// The canonical form of `path` as UTF-8 text, when it resolves.
fn canonical_text(path: &Path) -> Option<String> {
    path.canonicalize()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
}

/// Which refused directory `canonical` is, if any.
///
/// What: the filesystem root (a path with no parent), the user's home
/// directory itself, and the temp directory itself: `std::env::temp_dir()`
/// and `/tmp`, each compared in canonical form. A directory inside any of
/// them is not refused.
fn refused_as(canonical: &Path) -> Option<&'static str> {
    if canonical.parent().is_none() {
        return Some("the filesystem root");
    }
    let same = |dir: PathBuf| dir.canonicalize().is_ok_and(|d| d == canonical);
    if dirs::home_dir().is_some_and(same) {
        return Some("the home directory");
    }
    if [std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .any(same)
    {
        return Some("the temp directory");
    }
    None
}

/// The canonical text of the root `raw`, or why it cannot be a root.
///
/// # Errors
///
/// [`SettingsError::Invalid`] for a relative path, a path that does not
/// resolve or is not a directory, a path that is not UTF-8, and the
/// filesystem root, the home directory or the temp directory.
/// Test: `super::tests::bad_roots_are_invalid`,
/// `super::tests::add_root_stores_the_canonical_path`.
pub fn checked(raw: &str) -> Result<String, SettingsError> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(SettingsError::Invalid(format!(
            "the root `{raw}` is not an absolute path"
        )));
    }
    let canonical = path.canonicalize().map_err(|e| {
        SettingsError::Invalid(format!(
            "the root `{raw}` is not an existing directory ({e})"
        ))
    })?;
    if !canonical.is_dir() {
        return Err(SettingsError::Invalid(format!(
            "the root `{raw}` is not a directory"
        )));
    }
    if let Some(what) = refused_as(&canonical) {
        return Err(SettingsError::Invalid(format!(
            "the root `{raw}` is {what}; pick a project folder inside it"
        )));
    }
    canonical
        .into_os_string()
        .into_string()
        .map_err(|_| SettingsError::Invalid(format!("the root `{raw}` is not UTF-8")))
}

/// The form a removal matches: canonical when `raw` still resolves, else
/// `raw` as given, so a root whose directory is gone can still be removed.
pub fn lookup(raw: &str) -> String {
    canonical_text(Path::new(raw)).unwrap_or_else(|| raw.to_owned())
}
