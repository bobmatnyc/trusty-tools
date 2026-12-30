//! The checks shared by plan, apply and undo.
//!
//! What: a folder is entered only after it and the folders above it were
//! checked as not cloud-only. The macOS I/O policy that forbids such downloads
//! needs `unsafe`, which this crate forbids, so an eviction between check and
//! use can still cause one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::Metadata;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{CWD, Mode, OFlags, mkdirat, openat};
use rustix::io::Errno;
use trusty_common::integrity::Sha256Digest;

use crate::error::{FilerError, is_not_found};
use crate::host::{Entry, Host, Probe, VolumeKind, probe};
use crate::model::{Stamp, StampKind};
use crate::names::{has_hidden_flag, is_dot_name, is_package_name, is_skill_file};
use crate::scope::{Scope, resolve_local};
use crate::view::split;

/// Where a folder lies. Two folders with equal places allow a move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub volume: u64,
    pub cloud: Option<PathBuf>,
}

/// Why a file has no stamp.
#[derive(Debug)]
pub(crate) enum NoStamp {
    Dataless,
    NotAFile,
    Unreadable(String),
}

impl std::fmt::Display for NoStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dataless => f.write_str("is only in the cloud"),
            Self::NotAFile => f.write_str("is not a regular file"),
            Self::Unreadable(e) => write!(f, "cannot be read: {e}"),
        }
    }
}

/// Answers about folders, each asked once per call of plan, apply or undo.
pub(crate) struct Facts<'a> {
    pub host: &'a dyn Host,
    pub scope: &'a Scope,
    checked: RefCell<HashMap<PathBuf, Place>>,
    protection: RefCell<HashMap<PathBuf, Option<&'static str>>>,
}

impl<'a> Facts<'a> {
    pub(crate) fn new(host: &'a dyn Host, scope: &'a Scope) -> Self {
        Self {
            host,
            scope,
            checked: RefCell::default(),
            protection: RefCell::default(),
        }
    }

    /// The place of a folder; refused when it is not usable or unknown.
    pub(crate) fn place(&self, dir: &Path) -> Result<Place, FilerError> {
        let volume = self
            .host
            .volume(dir)
            .map_err(|e| FilerError::refused(dir, format!("the volume check failed: {e}")))?;
        if let VolumeKind::Refused(reason) = volume.kind {
            return Err(FilerError::refused(dir, reason));
        }
        let cloud = self
            .host
            .cloud_root(dir)
            .map_err(|e| FilerError::refused(dir, format!("the cloud check failed: {e}")))?;
        Ok(Place {
            volume: volume.id,
            cloud,
        })
    }

    /// Checks an existing folder that files leave or enter: resolved, in
    /// scope, not protected, on a usable volume. Asks the system once.
    pub(crate) fn folder(&self, dir: &Path) -> Result<Place, FilerError> {
        if let Some(place) = self.checked.borrow().get(dir) {
            return Ok(place.clone());
        }
        self.check_resolved(dir)?;
        if let Some(reason) = self.protected(dir)? {
            return Err(FilerError::refused(dir, reason));
        }
        let place = self.place(dir)?;
        self.checked
            .borrow_mut()
            .insert(dir.to_path_buf(), place.clone());
        Ok(place)
    }

    /// Fails unless `dir` exists, has no symlink in its path, is in scope, and
    /// neither it nor a folder above it is only in the cloud.
    pub(crate) fn check_resolved(&self, dir: &Path) -> Result<(), FilerError> {
        let resolved = resolve_local(self.host, dir)?;
        self.scope.root_of(&resolved)?;
        if resolved != dir {
            return Err(FilerError::refused(dir, "the path goes through a symlink"));
        }
        Ok(())
    }

    /// Why a folder is left alone, looking at it and the folders above it.
    ///
    /// What: a package counts wherever it is above `dir`. Hidden folders and
    /// skill folders count below the granted root only, since the caller
    /// named that root; the root itself counts when it holds a `SKILL.md`.
    fn protected(&self, dir: &Path) -> Result<Option<&'static str>, FilerError> {
        let root = self.scope.root_of(dir)?;
        let named_package = dir
            .components()
            .any(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(is_package_name)));
        if named_package {
            return Ok(Some("inside a macOS package"));
        }
        for folder in dir.ancestors().take_while(|a| a.starts_with(root)) {
            if let Some(reason) = self.protected_itself(folder, folder == root)? {
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    /// The part of [`Self::protected`] about one folder, asked once.
    fn protected_itself(
        &self,
        folder: &Path,
        is_root: bool,
    ) -> Result<Option<&'static str>, FilerError> {
        if let Some(known) = self.protection.borrow().get(folder) {
            return Ok(*known);
        }
        let meta = std::fs::symlink_metadata(folder).map_err(|e| FilerError::io(folder, e))?;
        let dot = folder
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dot_name);
        let reason = if self.host.is_dataless(folder, &meta) {
            Some("a folder that is only in the cloud")
        } else if !is_root && (dot || has_hidden_flag(&meta)) {
            Some("inside a hidden folder")
        } else if self.is_package(folder)? {
            Some("inside a macOS package")
        } else if holds_skill(folder).map_err(|e| FilerError::io(folder, e))? {
            Some("inside a skill folder")
        } else {
            None
        };
        self.protection
            .borrow_mut()
            .insert(folder.to_path_buf(), reason);
        Ok(reason)
    }

    /// Whether a folder is a macOS package: by extension, by the Finder's
    /// bundle bit, or by its `Contents/Info.plist`. When `Contents` cannot be
    /// entered, the folder counts as a package.
    pub(crate) fn is_package(&self, dir: &Path) -> Result<bool, FilerError> {
        let by_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_package_name);
        if by_name {
            return Ok(true);
        }
        let bit = self
            .host
            .has_bundle_bit(dir)
            .map_err(|e| FilerError::refused(dir, format!("the package check failed: {e}")))?;
        if bit {
            return Ok(true);
        }
        probe(self.host, dir, &["Contents", "Info.plist"])
            .map(|found| found != Probe::Absent)
            .map_err(|e| FilerError::io(dir, e))
    }

    /// Moves a file when nothing has the new name.
    ///
    /// What: the operating system makes the move and the test for the name one
    /// action, so a file created at `to` in the meantime is never replaced.
    /// The move is made within the two folders as [`Self::open_dir`] opened
    /// them, so a folder swapped for a symlink later cannot redirect it.
    /// Test: `a_destination_taken_in_a_race_is_not_overwritten`,
    /// `a_parent_swapped_for_a_symlink_during_the_move_keeps_files_in_scope`.
    pub(crate) fn move_exclusive(&self, from: &Path, to: &Path) -> Result<(), FilerError> {
        let plain = |path: &Path| FilerError::refused(path, "not a plain path");
        let (from_dir, from_name) = split(from).ok_or_else(|| plain(from))?;
        let (to_dir, to_name) = split(to).ok_or_else(|| plain(to))?;
        for parent in [from_dir, to_dir] {
            self.check_resolved(parent)?;
        }
        // #14734: hold both folders open, so the names above them are not looked up again.
        let (from_fd, to_fd) = (self.open_dir(from_dir)?, self.open_dir(to_dir)?);
        let source = Entry {
            dir: from_fd.as_fd(),
            name: from_name,
            path: from,
        };
        let target = Entry {
            dir: to_fd.as_fd(),
            name: to_name,
            path: to,
        };
        self.host
            .rename(source, target)
            .map_err(|e| FilerError::io(to, e))
    }

    /// Creates the folder `name` in `dir`, which must exist.
    ///
    /// Test: `apply_moves_the_files_and_keeps_their_dates`,
    /// `make_dir_creates_nothing_through_a_parent_swapped_for_a_symlink`.
    pub(crate) fn make_dir(&self, dir: &Path, name: &str) -> Result<(), FilerError> {
        self.check_resolved(dir)?;
        // #14734: in the folder held open, like a move.
        let fd = self.open_dir(dir)?;
        mkdirat(fd, name, Mode::RWXU | Mode::RWXG | Mode::RWXO)
            .map_err(|e| FilerError::io(&dir.join(name), e.into()))
    }

    /// Removes the empty folder `name` from `dir`, the caller having checked
    /// `dir`.
    ///
    /// Test: `a_parent_swapped_for_a_symlink_during_undo_keeps_outside_folders`.
    pub(crate) fn remove_dir(&self, dir: &Path, name: &str) -> Result<(), FilerError> {
        // #14734: in the folder held open, like a move.
        let fd = self.open_dir(dir)?;
        let path = dir.join(name);
        let entry = Entry {
            dir: fd.as_fd(),
            name,
            path: &path,
        };
        self.host
            .remove_dir(entry)
            .map_err(|e| FilerError::io(&path, e))
    }

    /// Opens `dir` from its granted root, one folder at a time, following no
    /// symlink.
    ///
    /// Why: a check by path and a later change by path can meet two different
    /// folders (#14734).
    /// What: refuses a part that is a symlink, not a folder or not a plain
    /// name, and a `dir` outside the granted folders. A folder moved away
    /// whole after it was opened takes the moved file with it, as it takes the
    /// files already inside.
    /// Test: `a_parent_swapped_for_a_symlink_during_the_move_keeps_files_in_scope`,
    /// `open_dir_refuses_a_symlink_on_the_way`.
    pub(crate) fn open_dir(&self, dir: &Path) -> Result<OwnedFd, FilerError> {
        let root = self.scope.root_of(dir)?;
        let outside = || FilerError::OutsideScope {
            path: dir.to_path_buf(),
        };
        let below = dir.strip_prefix(root).map_err(|_| outside())?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let failed = |e: Errno| match e {
            Errno::LOOP | Errno::NOTDIR => {
                FilerError::refused(dir, "a folder on the way is a symlink or not a folder")
            }
            e => FilerError::io(dir, e.into()),
        };
        let mut fd = openat(CWD, root, flags, Mode::empty()).map_err(failed)?;
        for part in below.components() {
            let Component::Normal(name) = part else {
                return Err(outside());
            };
            fd = openat(fd.as_fd(), name, flags, Mode::empty()).map_err(failed)?;
        }
        Ok(fd)
    }

    /// Hashes a regular file.
    ///
    /// What: refuses a cloud-only file before it is opened, and a file that
    /// changed while it was read.
    /// Test: `a_dataless_file_is_skipped_and_never_read`.
    pub(crate) fn stamp(&self, path: &Path) -> Result<Stamp, NoStamp> {
        let unreadable = |e: io::Error| NoStamp::Unreadable(e.to_string());
        let before = std::fs::symlink_metadata(path).map_err(unreadable)?;
        if !before.is_file() {
            return Err(NoStamp::NotAFile);
        }
        if self.host.is_dataless(path, &before) {
            return Err(NoStamp::Dataless);
        }
        let digest = Sha256Digest::of_file(path).map_err(|e| NoStamp::Unreadable(e.to_string()))?;
        let after = std::fs::symlink_metadata(path).map_err(unreadable)?;
        if identity(&before) != identity(&after) {
            return Err(NoStamp::Unreadable("it changed while it was read".into()));
        }
        Ok(Stamp {
            kind: StampKind::File,
            len: after.len(),
            sha256: digest.as_hex().to_string(),
        })
    }
}

/// What stays equal while nobody writes a file.
fn identity(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
    )
}

/// Whether a folder holds a `SKILL.md`, in any case.
fn holds_skill(dir: &Path) -> io::Result<bool> {
    for entry in std::fs::read_dir(dir)? {
        if entry?.file_name().to_str().is_some_and(is_skill_file) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether nothing is at `path`. An error other than "not found" is no answer.
pub(crate) fn is_absent(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if is_not_found(&e) => Ok(true),
        Err(e) => Err(e),
    }
}
