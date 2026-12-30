//! ta's one writer into a store: the only change recorded as `who = assistant`.
//!
//! Why: a scan cannot know who wrote a difference, so ta's own writes must
//! be recorded when they happen; the next scan then finds no difference.
//! What: [`write_file`] takes the record's write lock first (so no scan
//! runs between the write and its record), writes a temp file beside the
//! target and renames it over the target, then upserts `files` and appends
//! one `add` or `modify` row in the same transaction. A path that is not
//! plain and relative, is excluded, or passes through a link is refused, so
//! a write never leaves the store. Unchanged content writes no row.
//! If the commit fails after the rename, the error is returned and the next
//! scan records the content as `outside`.
//! Test: `super::tests::a_ta_write_gives_one_assistant_row_and_the_next_scan_adds_none`,
//! `super::tests::the_writer_refuses_paths_outside_or_excluded`,
//! `super::tests::a_locked_record_is_an_error_and_state_does_not_advance`.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::exclude::{TEMP_PREFIX, path_excluded};
use super::record::{ChangeKind, EntryKind, FileRow, NewChange, Record, Who};
use super::scan::{hex, mtime_ns};
use super::{FileStore, FileStoreError, Options};

/// What one write recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    /// `None` when the content was unchanged and no row was written.
    pub kind: Option<ChangeKind>,
    pub sha256: String,
}

/// Write `bytes` to the store-relative `rel` and record it as the assistant's.
/// Test: see the module doc.
pub fn write_file(
    store: &FileStore,
    rel: &str,
    bytes: &[u8],
    options: &Options,
) -> Result<WriteOutcome, FileStoreError> {
    let refused = |reason: &str| FileStoreError::Refused {
        path: rel.escape_debug().to_string(),
        reason: reason.to_string(),
    };
    let parts = plain_parts(rel).ok_or_else(|| refused("not a plain relative path"))?;
    if path_excluded(rel) {
        return Err(refused("the name is excluded from the store"));
    }
    let target = store.root().join(rel);
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(refused("the target is a link; links are not followed"));
        }
        Ok(meta) if !meta.is_file() => return Err(refused("the target is not a regular file")),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_error("read the target", &target, e)),
    }

    // The lock first: no scan can see the new content before it is recorded.
    let mut record = Record::open(store.record_dir(), options.busy_timeout)?;
    let tx = record.begin()?;
    let parent = ensure_parents(store.root(), &parts).map_err(|e| match e {
        Parent::Link => refused("a parent directory is a link; links are not followed"),
        Parent::NotDir => refused("a parent is not a directory"),
        Parent::Io(path, e) => io_error("create the parent directory", &path, e),
    })?;
    let sha256 = hex(&Sha256::digest(bytes));
    let prev = tx.files()?.remove(rel);
    replace(&parent, &target, bytes)?;
    let meta =
        fs::symlink_metadata(&target).map_err(|e| io_error("read the target", &target, e))?;
    let row = FileRow {
        kind: EntryKind::File,
        size: meta.len(),
        mtime_ns: mtime_ns(&meta),
        sha256: sha256.clone(),
    };
    tx.upsert(rel, &row)?;
    let kind = match &prev {
        None => Some(ChangeKind::Add),
        Some(old) if old.sha256 == sha256 && old.kind == EntryKind::File => None,
        Some(_) => Some(ChangeKind::Modify),
    };
    if let Some(kind) = kind {
        let change = NewChange {
            kind,
            path: rel,
            old_path: None,
            size: Some(row.size),
            sha256: Some(&sha256),
            prev_sha256: prev.as_ref().map(|p| p.sha256.as_str()),
            mtime_ns: Some(row.mtime_ns),
            who: Who::Assistant,
            scan_id: None,
        };
        tx.append(&change, chrono::Utc::now().timestamp_millis())?;
    }
    tx.commit()?;
    Ok(WriteOutcome { kind, sha256 })
}

/// The `/`-separated components of `rel` when every one is a plain name
/// (not empty, `.` or `..`, and no leading `/`).
fn plain_parts(rel: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = rel.split('/').collect();
    let plain = parts
        .iter()
        .all(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains('\0'));
    plain.then_some(parts)
}

/// Why the parent directories could not be used.
enum Parent {
    Link,
    NotDir,
    Io(PathBuf, io::Error),
}

/// Create the target's parent directories under `root`, refusing a link at any level.
fn ensure_parents(root: &Path, parts: &[&str]) -> Result<PathBuf, Parent> {
    let mut dir = root.to_path_buf();
    for name in parts.iter().take(parts.len().saturating_sub(1)) {
        dir.push(name);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(Parent::Link),
            Ok(meta) if !meta.is_dir() => return Err(Parent::NotDir),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&dir).map_err(|e| Parent::Io(dir.clone(), e))?;
            }
            Err(e) => return Err(Parent::Io(dir.clone(), e)),
        }
    }
    Ok(dir)
}

/// Write a temp file in `parent` and rename it over `target`; the temp file
/// is removed when any step fails.
fn replace(parent: &Path, target: &Path, bytes: &[u8]) -> Result<(), FileStoreError> {
    let temp = parent.join(format!("{TEMP_PREFIX}{}", uuid::Uuid::new_v4()));
    write_temp(&temp, target, bytes).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io_error("write", target, e)
    })
}

/// Create `temp` (never through a link), keep an existing target's mode,
/// write and sync `bytes`, then rename over `target`.
fn write_temp(temp: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(temp)?;
    if let Ok(meta) = fs::metadata(target) {
        file.set_permissions(meta.permissions())?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(temp, target)
}

fn io_error(what: &'static str, path: &Path, source: io::Error) -> FileStoreError {
    FileStoreError::Io {
        what,
        path: path.to_path_buf(),
        source,
    }
}
