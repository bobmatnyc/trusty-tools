//! ta's writes into a store: the only changes recorded as `who = assistant`.
//!
//! Why: a scan cannot know who wrote a difference, so ta's own writes must
//! be recorded when they happen; the next scan then finds no difference.
//! What: [`write_recorded`] takes the record's write lock first (so no scan
//! commits between a write and its record; #14804: a scan's walk holds no
//! lock, and its commit keeps this row). It then hashes what is on disk at
//! the target: a change since the last scan (modify, delete or add) is
//! recorded as `outside` first, so the previous hash of the assistant's row
//! is the true one. Then it runs the caller's write, hashes
//! the written file from disk and upserts `files` and appends one `add` or
//! `modify` row in the same transaction; unchanged content writes no row.
//! Each ta path that writes into a store goes through it: [`write_file`] (a
//! temp file renamed over the target) and the approved `save_markdown`
//! category save. A path that is not plain and relative, is excluded, or
//! passes through a link is refused, so a write never leaves the store.
//! Test: `super::tests::a_ta_write_gives_one_assistant_row_and_the_next_scan_adds_none`,
//! `super::tests::the_writer_refuses_paths_outside_or_excluded`,
//! `super::tests::a_locked_record_is_an_error_and_state_does_not_advance`,
//! `super::tests::an_outside_edit_before_a_ta_write_is_recorded_first`,
//! `crate::ask::tests::approved_save_tests::an_approved_category_save_is_recorded_as_the_assistants`.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::exclude::{TEMP_PREFIX, path_excluded};
use super::hash::{Stamp, hash_file, hash_link};
use super::record::{ChangeKind, EntryKind, FileRow, NewChange, Record, Tx, Who};
use super::walk::row;
use super::{FileStore, FileStoreError, Options};

/// What one write recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    /// `None` when the content was unchanged and no row was written.
    pub kind: Option<ChangeKind>,
    pub sha256: String,
}

/// Why a [`write_recorded`] call did not both write and record.
#[derive(Debug)]
pub enum RecordedWriteError<E> {
    /// The path was refused or the record could not be locked; nothing was written.
    NotStarted(FileStoreError),
    /// The caller's write failed; nothing was recorded.
    Write(E),
    /// The write landed but its record failed; the next scan records it as `outside`.
    NotRecorded(FileStoreError),
}

/// Run `write`, which creates or replaces the store-relative `rel`, under
/// the record's lock, and record the result as the assistant's.
/// Test: see the module doc.
pub fn write_recorded<T, E>(
    store: &FileStore,
    rel: &str,
    options: &Options,
    write: impl FnOnce() -> Result<T, E>,
) -> Result<(T, WriteOutcome), RecordedWriteError<E>> {
    use RecordedWriteError::{NotRecorded, NotStarted};
    let parts =
        plain_parts(rel).ok_or_else(|| NotStarted(refused(rel, "not a plain relative path")))?;
    if path_excluded(rel) {
        return Err(NotStarted(refused(
            rel,
            "the name is excluded from the store",
        )));
    }
    // The lock first: no scan commits the new content before it is recorded.
    let mut record = Record::open(store.record_dir(), options.busy_timeout).map_err(NotStarted)?;
    let tx = record.begin().map_err(NotStarted)?;
    let recorded = tx.file(rel).map_err(NotStarted)?;
    // What the write replaces is what is on disk now, not the record.
    let prev = reconcile(&tx, store.root(), &parts, rel, recorded).map_err(NotStarted)?;
    let value = write().map_err(RecordedWriteError::Write)?;

    let recorded = record_write(&tx, store.root(), &parts, rel, prev.as_ref());
    let outcome = recorded.map_err(NotRecorded)?;
    tx.commit().map_err(NotRecorded)?;
    Ok((value, outcome))
}

/// Record in `tx`, as `outside`, how the disk at `rel` differs from the
/// `recorded` row (a modify, delete or add); the state on disk now.
fn reconcile(
    tx: &Tx<'_>,
    root: &Path,
    parts: &[&str],
    rel: &str,
    recorded: Option<FileRow>,
) -> Result<Option<FileRow>, FileStoreError> {
    let disk = on_disk(root, parts, rel)?;
    let at = chrono::Utc::now().timestamp_millis();
    match (&recorded, &disk) {
        (None, None) => {}
        (Some(old), None) => {
            tx.remove(rel)?;
            tx.append(&outside(ChangeKind::Delete, rel, None, Some(old)), at)?;
        }
        (None, Some(new)) => {
            tx.upsert(rel, new)?;
            tx.append(&outside(ChangeKind::Add, rel, Some(new), None), at)?;
        }
        (Some(old), Some(new)) if old == new => {}
        (Some(old), Some(new)) => {
            tx.upsert(rel, new)?;
            if old.sha256 != new.sha256 || old.kind != new.kind {
                tx.append(&outside(ChangeKind::Modify, rel, Some(new), Some(old)), at)?;
            }
        }
    }
    Ok(disk)
}

/// An `outside` change row for `rel`.
fn outside<'a>(
    kind: ChangeKind,
    rel: &'a str,
    row: Option<&'a FileRow>,
    prev: Option<&'a FileRow>,
) -> NewChange<'a> {
    NewChange {
        kind,
        path: rel,
        old_path: None,
        size: row.map(|r| r.size),
        sha256: row.map(|r| r.sha256.as_str()),
        prev_sha256: prev.map(|p| p.sha256.as_str()),
        mtime_ns: row.map(|r| r.mtime_ns),
        who: Who::Outside,
        scan_id: None,
    }
}

/// The state on disk at `rel`: `None` when it or a parent is absent; a
/// parent that is a link, or a target that is neither a file nor a link, is
/// refused.
fn on_disk(root: &Path, parts: &[&str], rel: &str) -> Result<Option<FileRow>, FileStoreError> {
    let mut dir = root.to_path_buf();
    for name in parts.iter().take(parts.len().saturating_sub(1)) {
        dir.push(name);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(parent_error(rel, Parent::Link)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error("read", &dir, e)),
        }
    }
    let target = root.join(rel);
    let read = |e| io_error("read the target", &target, e);
    match fs::symlink_metadata(&target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(read(e)),
        Ok(meta) if meta.file_type().is_symlink() => {
            let sha256 = hash_link(&target).map_err(read)?;
            Ok(Some(row(EntryKind::Link, Stamp::of(&meta), sha256)))
        }
        Ok(meta) if meta.is_file() => {
            let (stamp, sha256) = hash_file(&target).map_err(read)?;
            Ok(Some(row(EntryKind::File, stamp, sha256)))
        }
        Ok(_) => Err(refused(rel, "the target is not a regular file")),
    }
}

/// Hash the written `rel` from disk and record it in `tx` as the assistant's.
fn record_write(
    tx: &Tx<'_>,
    root: &Path,
    parts: &[&str],
    rel: &str,
    prev: Option<&FileRow>,
) -> Result<WriteOutcome, FileStoreError> {
    check_parents(root, parts, rel)?;
    let target = root.join(rel);
    let (stamp, sha256) =
        hash_file(&target).map_err(|e| io_error("read the written file", &target, e))?;
    let now = row(EntryKind::File, stamp, sha256.clone());
    tx.upsert(rel, &now)?;
    let kind = match prev {
        None => Some(ChangeKind::Add),
        Some(old) if old.sha256 == sha256 && old.kind == EntryKind::File => None,
        Some(_) => Some(ChangeKind::Modify),
    };
    if let Some(kind) = kind {
        let change = NewChange {
            kind,
            path: rel,
            old_path: None,
            size: Some(now.size),
            sha256: Some(&sha256),
            prev_sha256: prev.map(|p| p.sha256.as_str()),
            mtime_ns: Some(now.mtime_ns),
            who: Who::Assistant,
            scan_id: None,
        };
        tx.append(&change, chrono::Utc::now().timestamp_millis())?;
    }
    Ok(WriteOutcome { kind, sha256 })
}

/// Write `bytes` to the store-relative `rel` (a temp file renamed over it)
/// and record it as the assistant's. Any failure is returned; one after the
/// rename leaves the content for the next scan to record as `outside`.
/// Test: see the module doc.
pub fn write_file(
    store: &FileStore,
    rel: &str,
    bytes: &[u8],
    options: &Options,
) -> Result<WriteOutcome, FileStoreError> {
    let target = store.root().join(rel);
    let write = || -> Result<(), FileStoreError> {
        let parts = plain_parts(rel).ok_or_else(|| refused(rel, "not a plain relative path"))?;
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refused(rel, "the target is a link; links are not followed"));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(refused(rel, "the target is not a regular file"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error("read the target", &target, e)),
        }
        let parent = ensure_parents(store.root(), &parts).map_err(|e| parent_error(rel, e))?;
        replace(&parent, &target, bytes)
    };
    match write_recorded(store, rel, options, write) {
        Ok(((), outcome)) => Ok(outcome),
        Err(
            RecordedWriteError::NotStarted(e)
            | RecordedWriteError::Write(e)
            | RecordedWriteError::NotRecorded(e),
        ) => Err(e),
    }
}

fn refused(rel: &str, reason: &str) -> FileStoreError {
    FileStoreError::Refused {
        path: rel.escape_debug().to_string(),
        reason: reason.to_string(),
    }
}

fn parent_error(rel: &str, e: Parent) -> FileStoreError {
    match e {
        Parent::Link => refused(rel, "a parent directory is a link; links are not followed"),
        Parent::NotDir => refused(rel, "a parent is not a directory"),
        Parent::Io(path, e) => io_error("create the parent directory", &path, e),
    }
}

/// Refuse when any parent of `rel` under `root` is a link or not a directory.
fn check_parents(root: &Path, parts: &[&str], rel: &str) -> Result<(), FileStoreError> {
    let mut dir = root.to_path_buf();
    for name in parts.iter().take(parts.len().saturating_sub(1)) {
        dir.push(name);
        let meta = fs::symlink_metadata(&dir).map_err(|e| io_error("read", &dir, e))?;
        if !meta.is_dir() {
            return Err(parent_error(rel, Parent::Link));
        }
    }
    Ok(())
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
