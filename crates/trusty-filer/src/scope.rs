//! The folders a caller grants.

use std::path::{Path, PathBuf};

use crate::error::FilerError;

/// The folders Filer may read and change.
///
/// Why: the caller owns the grant; Filer never widens it.
/// What: absolute folders with symlinks resolved. Not deserializable, so a
/// plan or receipt cannot carry its own grant.
/// Test: `scope_refuses_a_relative_root`, `plan_refuses_a_source_that_escapes_by_symlink`.
#[derive(Debug, Clone)]
pub struct Scope {
    roots: Vec<PathBuf>,
}

impl Scope {
    /// Resolves the granted folders. Each must be an existing absolute folder.
    pub fn new<P: AsRef<Path>>(roots: impl IntoIterator<Item = P>) -> Result<Self, FilerError> {
        let roots = roots
            .into_iter()
            .map(|r| resolve_dir(r.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { roots })
    }

    /// The granted folders, resolved.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The widest granted folder that holds `resolved`.
    pub(crate) fn root_of(&self, resolved: &Path) -> Result<&Path, FilerError> {
        self.roots
            .iter()
            .filter(|r| resolved.starts_with(r))
            .min_by_key(|r| r.components().count())
            .map(PathBuf::as_path)
            .ok_or_else(|| FilerError::OutsideScope {
                path: resolved.to_path_buf(),
            })
    }

    /// Resolves a folder a caller named and checks that it is granted.
    pub(crate) fn resolve(&self, dir: &Path) -> Result<PathBuf, FilerError> {
        let resolved = resolve_dir(dir)?;
        self.root_of(&resolved)?;
        Ok(resolved)
    }
}

fn resolve_dir(dir: &Path) -> Result<PathBuf, FilerError> {
    if !dir.is_absolute() {
        return Err(FilerError::refused(dir, "not an absolute path"));
    }
    let resolved = dir.canonicalize().map_err(|e| FilerError::io(dir, e))?;
    if !resolved.is_dir() {
        return Err(FilerError::refused(dir, "not a folder"));
    }
    if resolved.to_str().is_none() {
        return Err(FilerError::refused(dir, "the path is not UTF-8"));
    }
    Ok(resolved)
}
