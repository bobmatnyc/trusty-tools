//! The walk of one store: what is there now, read with `lstat` only.
//!
//! Why: the scan compares the tree with the record; the walk must never
//! follow a link, open an excluded name, block on a FIFO, or read an unread
//! directory as empty.
//! What: [`walk`] opens the store root once with `O_NOFOLLOW` and lists the
//! tree depth-first through directory handles: each directory is opened
//! relative to its parent's handle with `O_DIRECTORY|O_NOFOLLOW`, each entry
//! is read with `statat(AT_SYMLINK_NOFOLLOW)`, and each file is opened
//! relative to its directory with `O_NOFOLLOW`. No path string is resolved
//! again after the root, so a directory swapped for a link during the walk
//! is refused (`blind`), never followed. A file or link whose stamp
//! ([`Stamp`]: kind, size, mtime, ctime, inode) equals the recorded one is
//! taken from the record unhashed, unless `full` asks for a full rehash. A
//! directory that cannot be read, or an entry whose type cannot be read, is
//! `blind` (nothing recorded under it is a delete); a path that cannot be
//! read is `kept` (its recorded state stays). Either makes the walk
//! incomplete.
//! Test: `super::tests::a_store_root_swapped_for_a_link_is_never_read`,
//! `super::tests::a_directory_swapped_for_a_link_mid_walk_is_never_read`,
//! `super::tests::an_unreadable_file_is_reported_and_its_state_does_not_advance`,
//! `super::tests::an_unread_entry_type_blocks_deletes_under_it`,
//! `super::tests::excluded_names_are_never_recorded_or_opened`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, readlinkat, statat};
use rustix::io::Errno;

use super::FileStoreError;
use super::exclude::is_excluded;
use super::hash::{Stamp, hash_open, hash_target};
use super::record::{EntryKind, FileRow};
use super::scan::ScanIssue;

/// How a directory is opened: to list it, never through a link.
fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// A test hook run with a directory's store-relative path just before the
/// walk opens it, so a test can swap the directory for a link at that point.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;

    type Hook = Box<dyn FnMut(&str)>;

    thread_local! {
        pub(crate) static BEFORE_DIR: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn before_dir(rel: &str) {
        BEFORE_DIR.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook(rel);
            }
        });
    }
}

/// Production: no hook.
#[cfg(not(test))]
mod seam {
    pub(super) fn before_dir(_rel: &str) {}
}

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
    // The root: no scan, so nothing reads as deleted.
    let fail = |e: Errno| FileStoreError::Io {
        what: "read the store (a link is not followed)",
        path: root.to_path_buf(),
        source: io::Error::from(e),
    };
    let dir = open(root, dir_flags(), Mode::empty()).map_err(fail)?;
    let mut w = Walk::default();
    list(&mut w, dir.as_fd(), "", prev, full).map_err(fail)?;
    Ok(w)
}

/// List the open directory `dir` (store-relative `rel`) and everything below
/// it; `Err` only when `dir` itself cannot be listed.
fn list(
    w: &mut Walk,
    dir: BorrowedFd<'_>,
    rel: &str,
    prev: &BTreeMap<String, FileRow>,
    full: bool,
) -> Result<(), Errno> {
    for entry in Dir::read_from(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                w.issue(
                    rel,
                    format!("directory not fully read ({})", io::Error::from(e)),
                );
                w.blind.push(rel.to_string());
                break;
            }
        };
        let raw = entry.file_name();
        if matches!(raw.to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(name) = raw.to_str() else {
            let shown = join(rel, &raw.to_string_lossy());
            w.issue(&shown, "the name is not UTF-8; not tracked");
            continue;
        };
        // The name is checked before anything else is read about the entry.
        if is_excluded(name) {
            continue;
        }
        let path = join(rel, name);
        let stat = match statat(dir, raw, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            // Gone since the directory was listed: absent, so a delete if recorded.
            Err(Errno::NOENT) => continue,
            Err(e) => {
                // It may be a directory: nothing under it is a delete either.
                w.issue(&path, format!("type not read ({})", io::Error::from(e)));
                w.blind.push(path.clone());
                w.kept.insert(path);
                continue;
            }
        };
        let stamp = Stamp::of_stat(&stat);
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                seam::before_dir(&path);
                let listed = openat(dir, raw, dir_flags(), Mode::empty())
                    .and_then(|sub| list(w, sub.as_fd(), &path, prev, full));
                if let Err(e) = listed {
                    // LOOP or NOTDIR: swapped for a link since it was listed.
                    w.issue(
                        &path,
                        format!("directory not read ({})", io::Error::from(e)),
                    );
                    w.blind.push(path);
                }
            }
            FileType::Symlink => observe(w, prev, dir, raw, &path, EntryKind::Link, stamp, full),
            FileType::RegularFile => {
                observe(w, prev, dir, raw, &path, EntryKind::File, stamp, full);
            }
            // Sockets, FIFOs and devices are never opened and not tracked.
            _ => {}
        }
    }
    Ok(())
}

/// One file or link: taken from the record when its stamp is unchanged
/// (and not `full`), else hashed relative to `dir` without following a link.
#[allow(clippy::too_many_arguments)]
fn observe(
    w: &mut Walk,
    prev: &BTreeMap<String, FileRow>,
    dir: BorrowedFd<'_>,
    raw: &CStr,
    path: &str,
    kind: EntryKind,
    stamp: Stamp,
    full: bool,
) {
    if let Some(old) = prev.get(path)
        && !full
        && old.kind == kind
        && stamp_of(old) == stamp
    {
        w.seen.insert(path.to_string(), old.clone());
        return;
    }
    let hashed = match kind {
        EntryKind::File => {
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            openat(dir, raw, flags, Mode::empty())
                .map_err(io::Error::from)
                .and_then(|fd| hash_open(File::from(fd)))
        }
        EntryKind::Link => readlinkat(dir, raw, Vec::new())
            .map_err(io::Error::from)
            .map(|target| (stamp, hash_target(target.as_bytes()))),
    };
    match hashed {
        Ok((stamp, sha256)) => {
            w.hashed += 1;
            w.seen.insert(path.to_string(), row(kind, stamp, sha256));
        }
        // Gone since it was listed: absent, so a delete if recorded.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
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
