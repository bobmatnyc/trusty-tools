//! Reading one path's state: its stamp from `lstat` and its sha256.
//!
//! Why: the scan and the writer must read a path the same way, or a write
//! recorded by one would read as a change to the other.
//! What: [`Stamp`] is what `lstat` gives (size, mtime, ctime, inode); a path
//! whose stamp equals the recorded one is not hashed. [`hash_file`] opens
//! without following a link and hashes from the open file; [`hash_link`]
//! hashes a link's target path, never what it points to. The walk's forms,
//! [`Stamp::of_stat`] and [`hash_open`], work from a `statat` result and a
//! file opened relative to its directory handle.
//! Test: `super::tests::a_replacement_with_the_same_size_and_mtime_is_recorded`,
//! `super::tests::links_are_recorded_and_never_followed`.

use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use sha2::{Digest, Sha256};

/// What `lstat` says about a path, without reading its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub size: u64,
    pub mtime_ns: i64,
    /// Status-change time: moves on any write, replace or `touch`, and a
    /// user cannot set it back.
    pub ctime_ns: i64,
    /// The inode number, as SQLite stores it (the bits of the `u64`).
    pub inode: i64,
}

impl Stamp {
    /// The stamp of `meta`.
    pub(crate) fn of(meta: &fs::Metadata) -> Self {
        Self {
            size: meta.len(),
            mtime_ns: nanos(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: nanos(meta.ctime(), meta.ctime_nsec()),
            inode: i64::from_ne_bytes(meta.ino().to_ne_bytes()),
        }
    }
}

impl Stamp {
    /// The stamp of an `lstat`-style `statat` result. The field types differ
    /// by platform, so each is converted, never cast.
    pub(crate) fn of_stat(st: &rustix::fs::Stat) -> Self {
        Self {
            size: u64::try_from(int(st.st_size)).unwrap_or(0),
            mtime_ns: nanos(int(st.st_mtime), int(st.st_mtime_nsec)),
            ctime_ns: nanos(int(st.st_ctime), int(st.st_ctime_nsec)),
            inode: i64::from_ne_bytes(uint(st.st_ino).to_ne_bytes()),
        }
    }
}

fn int<T: TryInto<i64>>(v: T) -> i64 {
    v.try_into().unwrap_or(0)
}

fn uint<T: TryInto<u64>>(v: T) -> u64 {
    v.try_into().unwrap_or(0)
}

fn nanos(secs: i64, nsec: i64) -> i64 {
    secs.saturating_mul(1_000_000_000).saturating_add(nsec)
}

/// Hex of a sha256 digest.
pub(crate) fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Open without following a link (and without blocking on a FIFO swapped
/// in), check it is still a regular file, and hash it; the stamp is taken
/// from the open file.
pub(crate) fn hash_file(abs: &Path) -> io::Result<(Stamp, String)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(abs)?;
    hash_open(file)
}

/// Hash an open file; the stamp is the open file's own (`fstat`).
pub(crate) fn hash_open(mut file: fs::File) -> io::Result<(Stamp, String)> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("no longer a regular file"));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok((Stamp::of(&meta), hex(&hasher.finalize())))
}

/// The sha256 of a link's target path, read without following it.
pub(crate) fn hash_link(abs: &Path) -> io::Result<String> {
    let target = fs::read_link(abs)?;
    Ok(hash_target(target.as_os_str().as_bytes()))
}

/// The sha256 of a link target's bytes.
pub(crate) fn hash_target(target: &[u8]) -> String {
    hex(&Sha256::digest(target))
}
