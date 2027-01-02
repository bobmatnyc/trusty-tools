//! The record's directory and file: owner-only, never reached through a link.
//!
//! Why: the record names every file in the store with its digest; no other
//! user may read it, and a planted link must not redirect it.
//! What: [`private_dir`] creates or checks a 0700 directory, [`private_file`]
//! a 0600 regular file opened with `O_NOFOLLOW`.
//! Test: `super::tests::the_record_is_private_and_outside_the_store`.

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use super::FileStoreError;

/// Create `dir` 0700, or check an existing one is a real directory and set it 0700.
pub(super) fn private_dir(dir: &Path) -> Result<(), FileStoreError> {
    let fail = |what: &'static str, source: io::Error| FileStoreError::Io {
        what,
        path: dir.to_path_buf(),
        source,
    };
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(fail("create the record directory", e)),
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| fail("read the record directory", e))?;
    if !meta.is_dir() {
        return Err(fail(
            "use the record directory",
            io::Error::other("it is not a directory (a link is not followed)"),
        ));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| fail("set the record directory to 0700", e))
}

/// Create `path` 0600 without following a link, or check and set an existing one.
pub(super) fn private_file(path: &Path) -> Result<(), FileStoreError> {
    let fail = |what: &'static str, source: io::Error| FileStoreError::Io {
        what,
        path: path.to_path_buf(),
        source,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| fail("open the record", e))?;
    let meta = file.metadata().map_err(|e| fail("read the record", e))?;
    if !meta.is_file() {
        return Err(fail(
            "use the record",
            io::Error::other("it is not a regular file"),
        ));
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| fail("set the record to 0600", e))
}
