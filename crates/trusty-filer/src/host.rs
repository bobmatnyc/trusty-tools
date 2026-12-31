//! What Filer asks the operating system, behind one trait.
//!
//! Why: a test cannot make a file cloud-only, mount a network volume or lose a
//! race on demand. The trait is private, so no caller can weaken a check.
//! What: [`Os`] is the real one. A question without an answer is an `Err` with
//! the cause, and every caller refuses on it.
//! Test: `src/tests/` implements the trait over [`Os`].

use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Write};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::error::is_not_found;
use crate::names::fold_key;
use crate::times::Mtime;
use rustix::fs::{
    AtFlags, RenameFlags, Timespec, Timestamps, UTIME_OMIT, futimens, renameat_with, statfs,
    unlinkat,
};

/// A name in a folder that is held open.
///
/// Why: a rename by path looks the folders up again, and a folder swapped for
/// a symlink in the meantime sends the file elsewhere (#14734).
/// What: `dir` is the open folder and `name` the entry in it; `path` is the
/// same entry by path, for messages and tests only.
/// Test: `a_parent_swapped_for_a_symlink_during_the_move_keeps_files_in_scope`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry<'a> {
    pub dir: BorrowedFd<'a>,
    pub name: &'a str,
    pub path: &'a Path,
}

/// What kind of volume a folder is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VolumeKind {
    /// Local, with an exclusive rename.
    Usable,
    /// Not usable, with the reason.
    Refused(String),
}

/// The volume of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Volume {
    /// The device number. Equal numbers mean one volume.
    pub id: u64,
    pub kind: VolumeKind,
}

/// The questions and the four changes that tests replace.
pub(crate) trait Host {
    /// The volume that holds the folder `dir`.
    fn volume(&self, dir: &Path) -> Result<Volume, String>;
    /// The cloud-synced folder that holds `dir` or is `dir`.
    fn cloud_root(&self, dir: &Path) -> Result<Option<PathBuf>, String>;
    /// Whether the content is only in the cloud. Never opens the entry.
    fn is_dataless(&self, path: &Path, meta: &Metadata) -> bool;
    /// Whether the Finder's bundle bit is set on a folder.
    fn has_bundle_bit(&self, dir: &Path) -> Result<bool, String>;
    /// Moves `from` to `to` within their open folders, and fails when `to`
    /// exists.
    fn rename(&self, from: Entry<'_>, to: Entry<'_>) -> io::Result<()>;
    /// Removes the empty folder `dir` from its open parent.
    fn remove_dir(&self, dir: Entry<'_>) -> io::Result<()>;
    /// Writes a line of the receipt file. An error can leave a part of it.
    fn append(&self, file: &mut File, line: &[u8]) -> io::Result<()>;
    /// Sets the mtime of the open folder `dir`, and leaves its access time.
    /// `path` is the same folder by path, for tests only.
    // #14734: a seam, so a test can make the set fail.
    fn set_mtime(&self, dir: &File, path: &Path, to: Mtime) -> io::Result<()>;
}

/// What a look below a folder found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Absent,
    Found,
    /// A folder on the way is a symlink or only in the cloud.
    Closed,
}

/// Looks for `inner` below `base`, entering no folder that is a symlink or
/// only in the cloud. The caller has checked `base`.
///
/// Test: `a_folder_with_evicted_contents_is_not_entered`.
pub(crate) fn probe(host: &dyn Host, base: &Path, inner: &[&str]) -> io::Result<Probe> {
    let mut path = base.to_path_buf();
    for (i, part) in inner.iter().enumerate() {
        path.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if is_not_found(&e) => return Ok(Probe::Absent),
            Err(e) => return Err(e),
        };
        if i + 1 < inner.len() && (meta.is_symlink() || host.is_dataless(&path, &meta)) {
            return Ok(Probe::Closed);
        }
    }
    Ok(Probe::Found)
}

/// The running system.
pub(crate) struct Os;

impl Host for Os {
    fn volume(&self, dir: &Path) -> Result<Volume, String> {
        let id = std::fs::symlink_metadata(dir)
            .map_err(|e| e.to_string())?
            .dev();
        let stat = statfs(dir).map_err(|e| e.to_string())?;
        Ok(Volume {
            id,
            kind: volume_kind(&stat),
        })
    }

    fn cloud_root(&self, dir: &Path) -> Result<Option<PathBuf>, String> {
        for folder in dir.ancestors() {
            if is_cloud_folder_by_path(folder)? || has_cloud_mark(folder)? {
                return Ok(Some(folder.to_path_buf()));
            }
        }
        // Second, since a provider folder can hold a `My Drive` of its own.
        for folder in dir.ancestors() {
            if is_legacy_sync_folder(folder)? {
                return Ok(Some(folder.to_path_buf()));
            }
        }
        Ok(None)
    }

    fn is_dataless(&self, _path: &Path, meta: &Metadata) -> bool {
        // Same bit as trusty-search `core::cloud_file::is_dataless`.
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt as _;
            /// `SF_DATALESS` from `<sys/stat.h>`.
            const SF_DATALESS: u32 = 0x4000_0000;
            meta.st_flags() & SF_DATALESS != 0
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = meta;
            false
        }
    }

    fn has_bundle_bit(&self, dir: &Path) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        {
            // `FinderInfo.finderFlags` is big-endian at byte 8; `kHasBundle` is 0x2000.
            let info = xattr(dir, "com.apple.FinderInfo")?;
            Ok(info.is_some_and(|i| i.get(8).is_some_and(|b| b & 0x20 != 0)))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = dir;
            Ok(false)
        }
    }

    fn rename(&self, from: Entry<'_>, to: Entry<'_>) -> io::Result<()> {
        for entry in [from, to] {
            debug_assert_eq!(entry.path.file_name(), Some(OsStr::new(entry.name)));
        }
        // #14734: relative to the open folders, so no name above them is looked up again.
        renameat_with(from.dir, from.name, to.dir, to.name, RenameFlags::NOREPLACE)
            .map_err(io::Error::from)
    }

    fn remove_dir(&self, dir: Entry<'_>) -> io::Result<()> {
        debug_assert_eq!(dir.path.file_name(), Some(OsStr::new(dir.name)));
        // #14734: relative to the open parent, like a move.
        unlinkat(dir.dir, dir.name, AtFlags::REMOVEDIR).map_err(io::Error::from)
    }

    fn append(&self, file: &mut File, line: &[u8]) -> io::Result<()> {
        file.write_all(line)
    }

    fn set_mtime(&self, dir: &File, _path: &Path, to: Mtime) -> io::Result<()> {
        let times = Timestamps {
            last_access: Timespec {
                tv_sec: 0,
                tv_nsec: UTIME_OMIT,
            },
            last_modification: Timespec {
                tv_sec: to.sec,
                tv_nsec: to.nsec,
            },
        };
        // #14734: `futimens` on the descriptor, never a path-based `utimes`.
        futimens(dir, &times).map_err(io::Error::from)
    }
}

/// Accepts only the file systems known to be local and to have an exclusive
/// rename, so an unknown one is refused.
#[cfg(target_os = "macos")]
fn volume_kind(stat: &rustix::fs::StatFs) -> VolumeKind {
    /// `MNT_LOCAL` from `<sys/mount.h>`.
    const MNT_LOCAL: u32 = 0x1000;
    let name: String = stat
        .f_fstypename
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| char::from(c.to_ne_bytes()[0]))
        .collect();
    if stat.f_flags & MNT_LOCAL == 0 {
        VolumeKind::Refused(format!("a network volume ({name})"))
    } else if matches!(name.as_str(), "apfs" | "hfs") {
        VolumeKind::Usable
    } else {
        VolumeKind::Refused(format!("volume type {name} has no known exclusive rename"))
    }
}

/// See the macOS version. ext2 to ext4 share one number.
#[cfg(not(target_os = "macos"))]
fn volume_kind(stat: &rustix::fs::StatFs) -> VolumeKind {
    const EXT: i64 = 0xEF53;
    const XFS: i64 = 0x5846_5342;
    const BTRFS: i64 = 0x9123_683E;
    const TMPFS: i64 = 0x0102_1994;
    const F2FS: i64 = 0xF2F5_2010;
    const OVERLAY: i64 = 0x794C_7630;
    // The field's type differs by architecture.
    #[allow(clippy::unnecessary_cast)]
    let magic = stat.f_type as i64;
    if [EXT, XFS, BTRFS, TMPFS, F2FS, OVERLAY].contains(&magic) {
        VolumeKind::Usable
    } else {
        VolumeKind::Refused(format!(
            "volume type {magic:#x} is not known to be local with an exclusive rename"
        ))
    }
}

/// Recognizes a synced folder by where it lies.
///
/// What: an iCloud container (`Library/Mobile Documents/<container>`), a
/// provider folder (`Library/CloudStorage/<provider>`), and a home's `Desktop`
/// or `Documents` when iCloud Drive holds a folder of that name.
/// Test: `cloud_folders_are_recognized_by_path`.
fn is_cloud_folder_by_path(folder: &Path) -> Result<bool, String> {
    let Some(parent) = folder.parent() else {
        return Ok(false);
    };
    if parent.ends_with("Library/Mobile Documents") || parent.ends_with("Library/CloudStorage") {
        return Ok(true);
    }
    let Some(name @ ("Desktop" | "Documents")) = folder.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    let twin = ["Library", "Mobile Documents", "com~apple~CloudDocs", name];
    // A closed way there counts as synced, since that is the careful answer.
    probe(&Os, parent, &twin)
        .map(|found| found != Probe::Absent)
        .map_err(|e| format!("cannot look for the iCloud copy of {name}: {e}"))
}

/// Recognizes a folder that a sync client keeps outside `Library/CloudStorage`.
///
/// Why: such a folder has no mark of the system, and a file moved out of it
/// disappears on every device.
/// What: by the client's usual folder name, also with an account after it, or
/// by a work folder the client keeps inside. The README lists both.
/// Test: `legacy_sync_folders_are_recognized`,
/// `files_do_not_leave_a_legacy_sync_folder`.
fn is_legacy_sync_folder(folder: &Path) -> Result<bool, String> {
    const NAMES: [&str; 5] = [
        "dropbox",
        "google drive",
        "my drive",
        "onedrive",
        "box sync",
    ];
    const INSIDE: [&str; 3] = [".dropbox.cache", ".tmp.drivedownload", ".tmp.driveupload"];
    let name = folder.file_name().and_then(|n| n.to_str()).map(fold_key);
    let by_name = name.is_some_and(|name| {
        NAMES.iter().any(|known| {
            name.strip_prefix(known).is_some_and(|account| {
                account.is_empty() || account.starts_with(" (") || account.starts_with(" - ")
            })
        })
    });
    if by_name {
        return Ok(true);
    }
    for inside in INSIDE {
        let found = probe(&Os, folder, &[inside])
            .map_err(|e| format!("cannot look into {}: {e}", folder.display()))?;
        if found != Probe::Absent {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The marks that iCloud and File Provider put on a synced folder.
#[cfg(target_os = "macos")]
fn has_cloud_mark(folder: &Path) -> Result<bool, String> {
    for name in [
        "com.apple.icloud.desktop",
        "com.apple.file-provider-domain-id",
    ] {
        if xattr(folder, name)?.is_some_and(|v| !v.is_empty()) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
fn has_cloud_mark(_folder: &Path) -> Result<bool, String> {
    Ok(false)
}

/// The first bytes of an extended attribute, or `None` when it is not set.
#[cfg(target_os = "macos")]
fn xattr(path: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    use rustix::io::Errno;
    let mut buf = [0u8; 1024];
    match rustix::fs::lgetxattr(path, name, &mut buf) {
        Ok(len) => Ok(Some(buf[..len].to_vec())),
        Err(Errno::NOATTR | Errno::NOTSUP) => Ok(None),
        Err(e) => Err(format!("cannot read {name} of {}: {e}", path.display())),
    }
}
