//! The walk of one store: what is there now, read with `lstat` only.
//!
//! Why: the scan compares the tree with the record; the walk must never
//! follow a link, open an excluded name, block on a FIFO, or read an unread
//! directory as empty.
//! What: [`walk`] lists the tree depth-first. A file or link whose stamp
//! ([`Stamp`]: kind, size, mtime, ctime, inode) equals the recorded one is
//! taken from the record unhashed, unless `full` asks for a full rehash. A
//! directory that cannot be read, or an entry whose type cannot be read, is
//! `blind` (nothing recorded under it is a delete); a path that cannot be
//! read is `kept` (its recorded state stays). Either makes the walk
//! incomplete.
//! Test: `super::tests::an_unreadable_file_is_reported_and_its_state_does_not_advance`,
//! `super::tests::an_unread_entry_type_blocks_deletes_under_it`,
//! `super::tests::excluded_names_are_never_recorded_or_opened`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use super::FileStoreError;
use super::exclude::is_excluded;
use super::hash::{Stamp, hash_file, hash_link};
use super::record::{EntryKind, FileRow};
use super::scan::ScanIssue;

/// What the walk found.
#[derive(Debug, Default)]
pub(super) struct Walk {
    /// Every path present now, with its state.
    pub(super) seen: BTreeMap<String, FileRow>,
    /// Paths seen but not read: their recorded state is kept.
    pub(super) kept: BTreeSet<String>,
    /// Directories (or entries) not read: nothing recorded under them is a delete.
    pub(super) blind: Vec<String>,
    pub(super) issues: Vec<ScanIssue>,
    pub(super) hashed: usize,
}

impl Walk {
    fn issue(&mut self, path: &str, reason: impl std::fmt::Display) {
        self.issues.push(ScanIssue {
            path: path.to_string(),
            reason: reason.to_string(),
        });
    }

    /// Every directory and path was read. A name that is not UTF-8 is an
    /// issue but is not tracked either way, so it leaves the walk complete.
    pub(super) fn complete(&self) -> bool {
        self.kept.is_empty() && self.blind.is_empty()
    }

    /// Whether `path`'s absence may be read as a delete: only in a complete
    /// walk, so an incomplete scan never records a delete.
    pub(super) fn may_delete(&self, path: &str) -> bool {
        let under = |dir: &str| {
            dir.is_empty()
                || path == dir
                || path
                    .strip_prefix(dir)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        // Both checks stand on their own, beside the completeness rule.
        self.complete()
            && !self.kept.iter().any(|k| under(k))
            && !self.blind.iter().any(|b| under(b))
    }
}

/// Walk `root` without following a link; hash what differs from `prev`, or
/// everything when `full`.
pub(super) fn walk(
    root: &Path,
    prev: &BTreeMap<String, FileRow>,
    full: bool,
) -> Result<Walk, FileStoreError> {
    let mut w = Walk::default();
    let mut dirs = vec![String::new()];
    while let Some(rel) = dirs.pop() {
        let dir = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel)
        };
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            // The root itself: no scan, so nothing reads as deleted.
            Err(e) if rel.is_empty() => {
                return Err(FileStoreError::Io {
                    what: "read the store",
                    path: dir,
                    source: e,
                });
            }
            Err(e) => {
                w.issue(&rel, format!("directory not read ({e})"));
                w.blind.push(rel);
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    w.issue(&rel, format!("directory not fully read ({e})"));
                    w.blind.push(rel.clone());
                    break;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                let shown = join(&rel, &name.to_string_lossy());
                w.issue(&shown, "the name is not UTF-8; not tracked");
                continue;
            };
            // The name is checked before anything else is read about the entry.
            if is_excluded(name) {
                continue;
            }
            let path = join(&rel, name);
            let file_type = match entry.file_type() {
                Ok(t) => t,
                Err(e) => {
                    // It may be a directory: nothing under it is a delete either.
                    w.issue(&path, format!("type not read ({e})"));
                    w.blind.push(path.clone());
                    w.kept.insert(path);
                    continue;
                }
            };
            let kind = if file_type.is_dir() {
                dirs.push(path);
                continue;
            } else if file_type.is_symlink() {
                EntryKind::Link
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                // Sockets, FIFOs and devices are never opened and not tracked.
                continue;
            };
            observe(&mut w, prev, &path, &root.join(&path), kind, full);
        }
    }
    Ok(w)
}

/// `lstat` one path; hash it when its stamp differs from the record or `full`.
fn observe(
    w: &mut Walk,
    prev: &BTreeMap<String, FileRow>,
    path: &str,
    abs: &Path,
    kind: EntryKind,
    full: bool,
) {
    let meta = match fs::symlink_metadata(abs) {
        Ok(meta) => meta,
        // Gone since the directory was listed: absent, so a delete if recorded.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            w.issue(path, format!("not read ({e})"));
            w.kept.insert(path.to_string());
            return;
        }
    };
    let stamp = Stamp::of(&meta);
    if let Some(old) = prev.get(path)
        && !full
        && old.kind == kind
        && stamp_of(old) == stamp
    {
        w.seen.insert(path.to_string(), old.clone());
        return;
    }
    let hashed = match kind {
        EntryKind::File => hash_file(abs),
        EntryKind::Link => hash_link(abs).map(|sha| (stamp, sha)),
    };
    match hashed {
        Ok((stamp, sha256)) => {
            w.hashed += 1;
            w.seen.insert(path.to_string(), row(kind, stamp, sha256));
        }
        Err(e) => {
            w.issue(path, format!("not hashed ({e})"));
            w.kept.insert(path.to_string());
        }
    }
}

/// A `files` row from a stamp and a digest.
pub(super) fn row(kind: EntryKind, stamp: Stamp, sha256: String) -> FileRow {
    FileRow {
        kind,
        size: stamp.size,
        mtime_ns: stamp.mtime_ns,
        ctime_ns: stamp.ctime_ns,
        inode: stamp.inode,
        sha256,
    }
}

/// The stamp a `files` row records.
fn stamp_of(row: &FileRow) -> Stamp {
    Stamp {
        size: row.size,
        mtime_ns: row.mtime_ns,
        ctime_ns: row.ctime_ns,
        inode: row.inode,
    }
}

/// Join a store-relative directory and a name with `/`.
fn join(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}
