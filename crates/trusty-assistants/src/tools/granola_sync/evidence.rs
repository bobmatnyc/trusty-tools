//! Bounded, no-follow reads of the sync evidence (#12986).
//!
//! Why: the evidence paths come from data in an assistant's home, so every
//! read must be capped, must not follow a symbolic link at the final path
//! component, and must turn every failure into a fixed reason, never into an
//! OS message or file text that could reach the model.
//! What: [`read_capped`] reads one regular file as UTF-8 under a byte cap;
//! [`list_dir`] lists one directory under an entry cap. Both refuse a
//! symlink at the final component and answer a [`Fault`].
//! Test: `super::tests::a_symlinked_evidence_path_degrades`,
//! `super::tests::a_listing_over_the_entry_cap_is_a_fault`.

use std::fs::Metadata;
use std::io::Read;
use std::path::Path;

/// Why one piece of evidence could not be read. Each variant degrades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    #[error("missing")]
    Missing,
    #[error("is a symbolic link")]
    Symlink,
    #[error("is not the expected kind of file system entry")]
    WrongKind,
    #[error("cannot be read")]
    Unreadable,
    #[error("is over its size cap")]
    TooLarge,
    #[error("holds more entries than its cap")]
    TooManyEntries,
    #[error("is not UTF-8 text")]
    NotUtf8,
    #[error("changed while it was being read")]
    Changed,
}

/// One directory entry, read without following a symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
}

/// The kind of a directory entry, from the entry itself (never followed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Other,
}

/// The final component's metadata, not followed.
fn lstat(path: &Path) -> Result<Metadata, Fault> {
    std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Fault::Missing,
        _ => Fault::Unreadable,
    })
}

/// `path` as UTF-8 text of at most `cap` bytes.
///
/// Why: #12986 — a read of an evidence file is bounded and never follows a
/// symlink at the final component.
/// What: refuses a symlink or a non-regular file from `lstat`; opens with
/// `O_NOFOLLOW | O_NONBLOCK`; checks the opened file is the one `lstat` saw
/// (device and inode), which closes the window between check and open; reads
/// at most `cap + 1` bytes, so a file over `cap` is [`Fault::TooLarge`] even
/// when it grew after the check.
/// Test: `super::tests::a_symlinked_evidence_path_degrades`,
/// `super::tests::an_oversized_probe_file_degrades`,
/// `super::tests::a_non_utf8_log_degrades`.
pub fn read_capped(path: &Path, cap: u64) -> Result<String, Fault> {
    let seen = lstat(path)?;
    if seen.file_type().is_symlink() {
        return Err(Fault::Symlink);
    }
    if !seen.is_file() {
        return Err(Fault::WrongKind);
    }
    if seen.len() > cap {
        return Err(Fault::TooLarge);
    }
    let file = open_no_follow(path)?;
    let opened = file.metadata().map_err(|_| Fault::Unreadable)?;
    if !same_file(&seen, &opened) {
        return Err(Fault::Changed);
    }
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Fault::Unreadable)?;
    if bytes.len() as u64 > cap {
        return Err(Fault::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| Fault::NotUtf8)
}

/// The entries of directory `path`, at most `cap` of them, hidden or not.
///
/// What: refuses a symlink or a non-directory from `lstat`, lists, then
/// `lstat`s again and answers [`Fault::Changed`] when the directory is no
/// longer the same one. A name that is not UTF-8 is [`Fault::NotUtf8`];
/// more than `cap` entries is [`Fault::TooManyEntries`].
/// Test: `super::tests::a_listing_over_the_entry_cap_is_a_fault`,
/// `super::tests::a_missing_meetings_directory_degrades`.
pub fn list_dir(path: &Path, cap: usize) -> Result<Vec<Entry>, Fault> {
    let seen = lstat(path)?;
    if seen.file_type().is_symlink() {
        return Err(Fault::Symlink);
    }
    if !seen.is_dir() {
        return Err(Fault::WrongKind);
    }
    let listing = std::fs::read_dir(path).map_err(|_| Fault::Unreadable)?;
    let mut entries = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|_| Fault::Unreadable)?;
        if entries.len() == cap {
            return Err(Fault::TooManyEntries);
        }
        let Ok(name) = entry.file_name().into_string() else {
            return Err(Fault::NotUtf8);
        };
        let kind = entry.file_type().map_err(|_| Fault::Unreadable)?;
        // `DirEntry::file_type` does not follow a symlink: a link is neither.
        let kind = if kind.is_dir() {
            EntryKind::Dir
        } else if kind.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        entries.push(Entry { name, kind });
    }
    let after = lstat(path)?;
    if after.file_type().is_symlink() || !same_file(&seen, &after) {
        return Err(Fault::Changed);
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Open `path` read-only without following a symlink at the final component.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> Result<std::fs::File, Fault> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(code) if code == libc::ELOOP => Fault::Symlink,
            _ => match e.kind() {
                std::io::ErrorKind::NotFound => Fault::Missing,
                _ => Fault::Unreadable,
            },
        })
}

/// No no-follow open off Unix: every read degrades.
#[cfg(not(unix))]
fn open_no_follow(_path: &Path) -> Result<std::fs::File, Fault> {
    Err(Fault::Unreadable)
}

/// True when `a` and `b` describe the same file (device and inode).
#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Off Unix the identity cannot be checked, so it never matches.
#[cfg(not(unix))]
fn same_file(_a: &Metadata, _b: &Metadata) -> bool {
    false
}
