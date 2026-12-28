//! Whether a file an index stores is proven deleted (#14284).
//!
//! Why: a stored file is removed for good on this answer, and "the stat
//! failed" is what an unmounted volume, a privacy denial and a real deletion
//! all look like. ADR-0045: absent and undeterminable are separate answers.
//! What: [`for_key`] judges a corpus key and [`for_event`] a watcher event
//! path. Both ask [`presence`], which only reads the filesystem. It cannot see
//! a mount point nested inside a healthy root, or one that holds stray files:
//! both look like a deletion.
//! Test: `crate::service::watch_rescan_tests::watch_rescan_14284_tests`.

use std::fs::Metadata;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::core::index_roots::additional_root_slot;
use crate::service::colocated_storage::COLOCATED_DIR_NAME;
use crate::service::watch_loop::watcher_relative_path;
use crate::service::watch_roots::{absolute_for_key, WatchedRoot};

/// What the filesystem says about one stored file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Presence {
    /// The path holds an entry; a dangling symlink counts.
    OnDisk,
    /// Proven deleted: its root is healthy and has no entry for the path.
    Deleted,
    /// No root of the index covers the path, so no rescan can judge it.
    Outside,
    /// The filesystem gave no proof; ask again later. Holds the reason.
    Unproven(String),
    /// No proof, because permission on a folder is missing (#14513). Asking
    /// again helps only once `folder`, the nearest one that exists, opens.
    Denied {
        root: PathBuf,
        folder: PathBuf,
        reason: String,
    },
}

/// The absolute path of corpus key `key`, and its presence.
///
/// What: judged against the deepest root holding the path. A key of an
/// additional root that `roots` does not have is `Outside`, never a path under
/// the primary root.
/// Test: `an_untracked_file_outside_the_walk_is_kept`.
pub(crate) fn for_key(roots: &[WatchedRoot], key: &Path) -> (PathBuf, Presence) {
    let abs = absolute_for_key(roots, key);
    let slot = match key.components().next() {
        Some(Component::Normal(head)) => additional_root_slot(&head.to_string_lossy(), usize::MAX),
        _ => None,
    };
    if slot.is_some() && !roots.iter().any(|r| r.slot() == slot) {
        return (abs, Presence::Outside);
    }
    let owner = roots
        .iter()
        .map(WatchedRoot::canonical)
        .filter(|root| abs.starts_with(root))
        .max_by_key(|root| root.components().count());
    let found = owner.map_or(Presence::Outside, |root| presence(root, &abs));
    (abs, found)
}

/// The presence of a watcher event's path under the root it was watched from.
///
/// Test: `an_empty_mount_point_removes_nothing_and_is_retried`.
pub(crate) fn for_event(watched: &WatchedRoot, path: &Path) -> Presence {
    let root = watched.canonical();
    // An absolute answer (outside the root) replaces `root` in the join.
    let abs = root.join(watcher_relative_path(root, watched.raw(), path));
    presence(root, &abs)
}

/// Whether `abs`, a path under `root`, is deleted.
///
/// What: `Deleted` needs all of these, in this order: the stat answers
/// `NotFound` or `NotADirectory`; `root` lists at least one entry; the nearest
/// existing path above `abs`, `root` at the highest, is a folder that can be
/// listed or a regular file, which holds nothing (owner ruling); and `root`
/// still lists an entry. The root is read on both sides of the walk, so a
/// volume that goes or comes in between is not taken for a deletion. An empty
/// root may be a bare mount point; [`NOT_CONTENT`] entries do not count. Every
/// other failure is `Unproven`, or `Denied` for a missing permission. Listing matters on macOS, where a privacy
/// denial refuses the listing only.
/// Test: `an_absent_root_removes_nothing_and_is_retried`,
/// `an_unreadable_parent_folder_removes_nothing_and_ends_the_retries`,
/// `a_stat_error_other_than_not_found_removes_nothing_and_is_retried`,
/// `a_folder_replaced_by_a_file_proves_its_files_deleted`,
/// `an_offline_delete_of_a_folder_is_swept_and_raises_the_generation`.
pub(crate) fn presence(root: &Path, abs: &Path) -> Presence {
    let climbs = abs.components().any(|c| c == Component::ParentDir);
    if climbs || abs == root || !abs.starts_with(root) {
        return Presence::Outside;
    }
    if std::fs::symlink_metadata(abs).is_ok() {
        return Presence::OnDisk;
    }
    let judged = root_has_entries(root)
        .and_then(|()| nearest_existing(root, abs))
        .and_then(|(nearest, meta)| {
            if nearest == abs {
                return Ok(Presence::OnDisk);
            }
            if !meta.is_file() {
                listable(nearest)?;
            }
            root_has_entries(root)?;
            Ok(Presence::Deleted)
        });
    judged.unwrap_or_else(|err| match err.kind() {
        io::ErrorKind::PermissionDenied => Presence::Denied {
            root: root.to_path_buf(),
            folder: closed_folder(root, abs).to_path_buf(),
            reason: err.to_string(),
        },
        _ => Presence::Unproven(err.to_string()),
    })
}

/// The folder whose permission hides `abs`: `root` when it cannot be listed,
/// else the nearest one above `abs` that a stat finds (#14513).
fn closed_folder<'a>(root: &'a Path, abs: &'a Path) -> &'a Path {
    if listable(root).is_err() {
        return root;
    }
    abs.ancestors()
        .skip(1)
        .take_while(|path| path.starts_with(root))
        .find(|path| std::fs::symlink_metadata(path).is_ok())
        .unwrap_or(root)
}

/// The deepest of `abs` and its parents, up to `root`, that exists.
fn nearest_existing<'a>(root: &Path, abs: &'a Path) -> io::Result<(&'a Path, Metadata)> {
    use io::ErrorKind::{NotADirectory, NotFound};
    for path in abs.ancestors().take_while(|p| p.starts_with(root)) {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => return Ok((path, meta)),
            Err(err) if matches!(err.kind(), NotFound | NotADirectory) => {}
            Err(err) => return Err(named(path, &err)),
        }
    }
    Err(io::Error::new(
        NotFound,
        format!("index root {} is absent", root.display()),
    ))
}

/// Names that do not show a root's volume is mounted: the index's own folder,
/// which this daemon creates in a bare mount point too, and Finder's file.
const NOT_CONTENT: [&str; 2] = [COLOCATED_DIR_NAME, ".DS_Store"];

/// `Ok` when `root` is a directory that lists an entry not in [`NOT_CONTENT`].
fn root_has_entries(root: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(root).map_err(|err| named(root, &err))? {
        let name = entry.map_err(|err| named(root, &err))?.file_name();
        if !NOT_CONTENT.iter().any(|skip| name == *skip) {
            return Ok(());
        }
    }
    Err(io::Error::other(format!(
        "index root {} is empty; its volume may not be mounted",
        root.display()
    )))
}

/// `Ok` when directory `dir` can be listed, empty or not.
fn listable(dir: &Path) -> io::Result<()> {
    let first = std::fs::read_dir(dir).and_then(|mut entries| entries.next().transpose());
    first.map(|_| ()).map_err(|err| named(dir, &err))
}

/// `err` with the path it is about.
fn named(path: &Path, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}
