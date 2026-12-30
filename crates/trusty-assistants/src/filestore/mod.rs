//! The assistant file store, first slice: a record of what changed in an
//! assistant's project directory, and who changed it.
//!
//! Why: an assistant's store (its `project_dir`) is also written from
//! outside ta: Finder, SMB clients, scp, scheduled jobs. The owner needs to
//! see what changed, when, and whether ta or something else wrote it, and to
//! check a restore from backup by sha256. Slice 1 keeps hashes only, no
//! content copies.
//! What: [`FileStore::for_home`] binds the store to the existing
//! `project_dir` key (no new path setting) and the record to
//! `<home>/filestore/filestore.sqlite3`, outside the store. [`scan`] records
//! add, modify, delete and rename as `who = outside`; [`write_file`] is ta's
//! one writer and records `who = assistant`. `ta files scan|log` is
//! [`cli::run`]; the Runner scans at start and every [`SCAN_INTERVAL`]
//! ([`periodic`]). A `.git` directory is left where it is and skipped.
//! Test: `tests` (this module).

pub mod cli;
mod exclude;
pub(crate) mod periodic;
mod record;
mod scan;
mod writer;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::assistants::{AssistantError, AssistantHome};

pub use exclude::{is_excluded, path_excluded};
pub use record::{Change, ChangeKind, EntryKind, FileRow, Record, Who};
pub use scan::{ScanIssue, ScanReport, scan};
pub use writer::{WriteOutcome, write_file};

/// The record directory under an assistant's ta home.
pub const FILESTORE_DIR: &str = "filestore";

/// The record file inside [`FILESTORE_DIR`].
pub const RECORD_FILE: &str = "filestore.sqlite3";

/// How often the Runner scans each store.
pub const SCAN_INTERVAL: Duration = Duration::from_secs(600);

/// Why a file store operation did not complete. No variant leaves a partly
/// written record: each scan and each write is one transaction.
#[derive(Debug, Error)]
pub enum FileStoreError {
    /// The assistant declares no `project_dir`, so it has no store.
    #[error("assistant `{id}` declares no `project_dir`; it has no file store")]
    NoProjectDir { id: String },
    /// The declared store does not exist; nothing was recorded.
    #[error("the file store of `{id}` at {} is missing; nothing was recorded", path.display())]
    StoreMissing { id: String, path: PathBuf },
    /// The declared store or record location cannot be used.
    #[error("the file store of `{id}` at {}: {reason}", path.display())]
    InvalidStore {
        id: String,
        path: PathBuf,
        reason: String,
    },
    /// Another scan or write holds the record; nothing was recorded.
    #[error("the record {} is busy (another scan or write holds it); nothing was recorded", path.display())]
    Locked { path: PathBuf },
    /// A database error other than a lock.
    #[error("the record {}: {source}", path.display())]
    Sql {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    /// The record holds a value this build does not know.
    #[error("the record {}: {reason}", path.display())]
    Corrupt { path: PathBuf, reason: String },
    /// A filesystem call failed.
    #[error("{what} {}: {source}", path.display())]
    Io {
        what: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The assistant's `config.toml` could not be read.
    #[error(transparent)]
    Config(#[from] AssistantError),
    /// The writer refused a path.
    #[error("not written `{path}`: {reason}")]
    Refused { path: String, reason: String },
    /// A test-injected stop inside a scan's transaction.
    #[cfg(test)]
    #[error("scan stopped by a test fault")]
    Fault,
}

/// How long a scan or write waits for a lock, and how the log is pruned.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub busy_timeout: Duration,
    pub prune: PruneBounds,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            busy_timeout: Duration::from_secs(10),
            prune: PruneBounds::DEFAULT,
        }
    }
}

/// The bound on the `changes` log: rows older than `max_age`, or beyond the
/// newest `max_rows`, whichever comes first, are dropped after each scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneBounds {
    pub max_age: Duration,
    pub max_rows: u64,
}

impl PruneBounds {
    /// 180 days or 200 000 rows.
    pub const DEFAULT: Self = Self {
        max_age: Duration::from_secs(180 * 24 * 60 * 60),
        max_rows: 200_000,
    };
}

/// One assistant's store and the place of its record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStore {
    id: String,
    root: PathBuf,
    record_dir: PathBuf,
}

impl FileStore {
    /// The store of the assistant at `home`: its declared `project_dir`.
    ///
    /// Why: the store is the existing `project_dir`; a second path setting
    /// could disagree with it.
    /// What: reads `config.toml` ([`crate::assistants::project::read_home_config`]);
    /// no key is [`FileStoreError::NoProjectDir`], then [`Self::at`] with
    /// `<home>/filestore`.
    /// Test: `tests::a_missing_store_is_an_error_and_records_nothing`.
    pub fn for_home(home: &AssistantHome) -> Result<Self, FileStoreError> {
        let id = home.id().to_string();
        let config = crate::assistants::project::read_home_config(home)?;
        let Some(dir) = config.and_then(|c| c.project_dir) else {
            return Err(FileStoreError::NoProjectDir { id });
        };
        Self::at(&id, &dir, &home.path().join(FILESTORE_DIR))
    }

    /// The store at `root` with its record in `record_dir`.
    ///
    /// What: `root` must be absolute and an existing directory (a missing
    /// one is [`FileStoreError::StoreMissing`]) and is canonicalised; the
    /// record directory must not lie inside it, so a scan never sees its
    /// own writes.
    /// Test: `tests::the_record_is_private_and_outside_the_store`,
    /// `tests::a_missing_store_is_an_error_and_records_nothing`.
    pub fn at(id: &str, root: &Path, record_dir: &Path) -> Result<Self, FileStoreError> {
        let invalid = |path: &Path, reason: String| FileStoreError::InvalidStore {
            id: id.to_string(),
            path: path.to_path_buf(),
            reason,
        };
        if !root.is_absolute() {
            return Err(invalid(root, "it is not an absolute path".into()));
        }
        let meta = match std::fs::metadata(root) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(FileStoreError::StoreMissing {
                    id: id.to_string(),
                    path: root.to_path_buf(),
                });
            }
            Err(e) => return Err(invalid(root, format!("it cannot be read ({e})"))),
        };
        if !meta.is_dir() {
            return Err(invalid(root, "it is not a directory".into()));
        }
        let root = root
            .canonicalize()
            .map_err(|e| invalid(root, format!("it cannot be resolved ({e})")))?;
        let record_dir = canonical_beside(record_dir).map_err(|e| {
            invalid(
                record_dir,
                format!("the record directory cannot be resolved ({e})"),
            )
        })?;
        if record_dir.starts_with(&root) {
            return Err(invalid(
                &record_dir,
                format!(
                    "the record directory is inside the store {}",
                    root.display()
                ),
            ));
        }
        Ok(Self {
            id: id.to_string(),
            root,
            record_dir,
        })
    }

    /// The assistant's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The canonical store root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The record directory (outside the store).
    pub fn record_dir(&self) -> &Path {
        &self.record_dir
    }
}

/// Scan the store of the assistant at `home`.
/// Test: `tests::the_runner_scans_at_start_and_again_each_interval`.
pub fn scan_home(home: &AssistantHome, options: &Options) -> Result<ScanReport, FileStoreError> {
    scan(&FileStore::for_home(home)?, options)
}

/// `dir` canonical when it exists, else its canonical parent joined with its
/// name, so a record directory not created yet is still compared by its real path.
fn canonical_beside(dir: &Path) -> std::io::Result<PathBuf> {
    match dir.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
                return Err(e);
            };
            Ok(parent.canonicalize()?.join(name))
        }
        Err(e) => Err(e),
    }
}
