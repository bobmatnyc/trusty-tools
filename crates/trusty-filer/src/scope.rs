//! The folders a caller grants.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::error::FilerError;
use crate::host::{Host, Os};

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
            .map(|r| resolve_dir(&Os, r.as_ref()))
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
    pub(crate) fn resolve(&self, host: &dyn Host, dir: &Path) -> Result<PathBuf, FilerError> {
        let resolved = resolve_dir(host, dir)?;
        self.root_of(&resolved)?;
        Ok(resolved)
    }
}

fn resolve_dir(host: &dyn Host, dir: &Path) -> Result<PathBuf, FilerError> {
    if !dir.is_absolute() {
        return Err(FilerError::refused(dir, "not an absolute path"));
    }
    let resolved = resolve_local(host, dir)?;
    if !resolved.is_dir() {
        return Err(FilerError::refused(dir, "not a folder"));
    }
    if resolved.to_str().is_none() {
        return Err(FilerError::refused(dir, "the path is not UTF-8"));
    }
    Ok(resolved)
}

/// Resolves a path like `canonicalize`, but enters no folder that is only in
/// the cloud.
///
/// Why: looking inside such a folder downloads its listing, and
/// `canonicalize` looks inside every folder on the way.
/// What: tests each part before the next one is looked up, symlinks included.
/// Refuses when a part, the last one too, is only in the cloud.
/// Test: `an_evicted_folder_is_refused_before_it_is_entered`,
/// `a_link_into_an_evicted_folder_is_not_followed`.
pub(crate) fn resolve_local(host: &dyn Host, path: &Path) -> Result<PathBuf, FilerError> {
    /// The limit of macOS and Linux is 32 and 40.
    const MAX_LINKS: usize = 40;
    let io = |e| FilerError::io(path, e);
    let parts = |p: &Path| -> Vec<OsString> {
        p.components()
            .rev()
            .map(|c| c.as_os_str().to_os_string())
            .collect()
    };
    let mut pending = parts(&std::path::absolute(path).map_err(io)?);
    let mut done = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = pending.pop() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => done = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                done.pop();
            }
            Some(Component::Normal(_)) => {
                let next = done.join(&part);
                let meta = std::fs::symlink_metadata(&next).map_err(io)?;
                if meta.is_symlink() {
                    links += 1;
                    if links > MAX_LINKS {
                        return Err(FilerError::refused(path, "too many symlinks"));
                    }
                    pending.extend(parts(&std::fs::read_link(&next).map_err(io)?));
                } else if host.is_dataless(&next, &meta) {
                    return Err(FilerError::refused(&next, "only in the cloud"));
                } else {
                    done = next;
                }
            }
            _ => {}
        }
    }
    // Every part is on this disk now; this gives the names their stored case.
    done.canonicalize().map_err(io)
}
