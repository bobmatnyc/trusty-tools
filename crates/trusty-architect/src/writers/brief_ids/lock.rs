//! The brief registry's writer lock (#12294 C2 review).
//!
//! Why: [`super::link`] replaces `registry.jsonl` with a rename. An append
//! that lands between its read and its rename writes to the replaced inode,
//! so the row is lost and `allocate` can issue that id again.
//! What: [`RegistryLock`] holds an exclusive `flock` on `.lock` beside the
//! registry. `append` holds it from open to write, `link` from read to
//! rename. The lock file is not a registry row, and replay leaves `.lock` out
//! of its written-file comparison (#12087).
//! Test: `an_append_racing_link_keeps_its_row`,
//! `a_failed_rename_leaves_the_registry_whole_and_unlocked`.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// `.lock` in the registry's directory.
pub(crate) fn path(registry: &Path) -> PathBuf {
    registry.with_file_name(".lock")
}

/// A held exclusive `flock` on [`path`], released when the guard drops.
#[derive(Debug)]
pub(crate) struct RegistryLock {
    file: File,
}

impl RegistryLock {
    /// Opens (creating) the lock file and blocks until the lock is free.
    ///
    /// Errors: the open or `flock` failure; `NotFound` when the registry's directory is absent.
    pub(crate) fn acquire(registry: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path(registry))?;
        file.lock()?;
        Ok(Self { file })
    }
}

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // #12183: unlock explicitly; a close alone waits on fd copies a concurrent spawn inherited.
        let _ = self.file.unlock();
    }
}
