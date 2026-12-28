//! A read-only walk of one bundle tree that counts what it leaves out (#14392).
//!
//! Why: a browser over a tree must read that tree only, write nothing and
//! say what it skipped. [`super::Bundle::open`] may recover an interrupted
//! operation, which writes; [`super::graph::read_graph`] drops a malformed
//! file without a trace.
//! What: [`read_tree`] reads every concept file of the bundle in one folder
//! of a parent directory, id-sorted, and counts each path it did not return by
//! [`SkipReason`]. It takes no lock. The parent is opened once, the bundle
//! folder relative to it, and everything below through that open folder, each
//! step with `O_NOFOLLOW`: a link is never followed, and a folder swapped for
//! a link during the read is refused or not noticed, never read.
//! Folders at the root starting with `_` or `.` hold build machinery and are
//! not part of the tree, as in [`super::graph::read_graph`].
//! Test: `tree_reads_concepts_and_counts_every_skip`,
//! `a_linked_parent_or_root_is_refused`,
//! `a_root_swapped_for_a_link_is_never_read`,
//! `a_subfolder_swapped_for_a_link_is_never_read`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
use rustix::io::Errno;
use serde::Serialize;

use crate::OkfError;
use crate::bundle::ops::walk_seam;
use crate::bundle::paths::io_err;
use crate::format::concept::Entity;
use crate::format::container::is_reserved_file;
use crate::format::id::ConceptId;
use crate::format::raw::split_raw;
use crate::import::{dir_flags, open_below, read_checked};

/// Why a path of the tree is not among [`Tree::entries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SkipReason {
    /// Empty, not UTF-8 text, an unclosed frontmatter block or bad YAML.
    Damaged,
    /// The source item was deleted (`source_status: deleted`).
    Deleted,
    /// The path breaks the concept ID rules (SPEC-OKF-01 §2.11).
    InvalidName,
    /// A symbolic link; never followed.
    Link,
    /// Over the item size limit.
    TooLarge,
    /// A file or folder the system refused to read.
    Unreadable,
}

impl SkipReason {
    /// The word the JSON form uses.
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::Damaged => "damaged",
            SkipReason::Deleted => "deleted",
            SkipReason::InvalidName => "invalid_name",
            SkipReason::Link => "link",
            SkipReason::TooLarge => "too_large",
            SkipReason::Unreadable => "unreadable",
        }
    }
}

/// One concept file, read.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeEntry {
    /// The tree-relative path without `.md`; the entry's stable id.
    pub id: ConceptId,
    /// Its frontmatter and body.
    pub entity: Entity,
}

/// What one walk read and what it left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tree {
    /// Every readable concept, sorted by id.
    pub entries: Vec<TreeEntry>,
    /// How many paths were left out, per reason.
    pub skipped: BTreeMap<SkipReason, usize>,
    /// The ids of the files counted as damaged, too large or unreadable.
    pub unread: BTreeSet<String>,
    /// The readable entries counted as deleted, sorted by id. #14537: a
    /// writer must know that they exist; a reader must not show them.
    pub hidden: Vec<TreeEntry>,
}

impl Tree {
    fn skip(&mut self, reason: SkipReason) {
        *self.skipped.entry(reason).or_insert(0) += 1;
    }
}

/// Read the bundle in the folder `folder` of the directory `parent`.
///
/// What: see the module doc. `folder` is one plain name. A missing `folder`
/// is an empty tree. A missing or unreadable `parent`, or an unreadable
/// `folder`, is [`OkfError::Io`]; either one being a link or not a directory
/// is [`OkfError::PathEscape`]. Anything below that cannot be read is counted.
/// Test: `tree_reads_concepts_and_counts_every_skip`,
/// `a_linked_parent_or_root_is_refused`,
/// `a_root_swapped_for_a_link_is_never_read`.
pub fn read_tree(parent: &Path, folder: &str) -> Result<Tree, OkfError> {
    let mut tree = Tree::default();
    let root = parent.join(folder);
    if matches!(folder, "" | "." | "..") || folder.contains('/') {
        return Err(OkfError::PathEscape(root));
    }
    let failed = |path: &Path, e: Errno| match e {
        Errno::LOOP | Errno::NOTDIR => OkfError::PathEscape(path.to_path_buf()),
        _ => io_err(path, e.into()),
    };
    let flags = dir_flags() | OFlags::NOFOLLOW;
    let parent_dir = open(parent, flags, Mode::empty()).map_err(|e| failed(parent, e))?;
    walk_seam(parent);
    let dir = match openat(&parent_dir, folder, flags, Mode::empty()) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(tree),
        Err(e) => return Err(failed(&root, e)),
    };
    walk_seam(&root);
    let mut files = Vec::new();
    walk(dir.as_fd(), &root, "", &mut files, &mut tree).map_err(|e| failed(&root, e))?;
    files.sort();
    for rel in files {
        match read_entry(dir.as_fd(), &root, &rel) {
            Ok(e) if e.entity.get_str("source_status") == Some("deleted") => {
                tree.skip(SkipReason::Deleted);
                tree.hidden.push(e);
            }
            Ok(entry) => tree.entries.push(entry),
            Err(reason) => {
                tree.skip(reason);
                // #14392: a caller asking for this id must not hear "not found".
                if matches!(
                    reason,
                    SkipReason::Damaged | SkipReason::TooLarge | SkipReason::Unreadable
                ) {
                    let id = rel.strip_suffix(".md").unwrap_or(&rel);
                    tree.unread.insert(id.to_string());
                }
            }
        }
    }
    tree.entries.sort_by(|a, b| a.id.cmp(&b.id));
    tree.hidden.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(tree)
}

/// Collect the concept file paths under the open folder `dir`; `Err` only
/// when `dir` itself cannot be listed. `root` names the tree for the seam.
///
/// What: a name ending in `.md` in any case is collected; [`read_entry`]
/// refuses and counts the ones that are no concept ID.
fn walk(
    dir: BorrowedFd<'_>,
    root: &Path,
    prefix: &str,
    files: &mut Vec<String>,
    tree: &mut Tree,
) -> Result<(), Errno> {
    for entry in Dir::read_from(dir)? {
        let Ok(entry) = entry else {
            tree.skip(SkipReason::Unreadable);
            continue;
        };
        let raw = entry.file_name();
        if matches!(raw.to_bytes(), b"." | b"..") {
            continue;
        }
        let kind = match entry.file_type() {
            // Some file systems do not report the type in the listing.
            FileType::Unknown => statat(dir, raw, AtFlags::SYMLINK_NOFOLLOW)
                .map_or(FileType::Unknown, |s| FileType::from_raw_mode(s.st_mode)),
            kind => kind,
        };
        if kind == FileType::Symlink {
            tree.skip(SkipReason::Link);
            continue;
        }
        let Ok(name) = raw.to_str() else {
            tree.skip(SkipReason::InvalidName);
            continue;
        };
        let rel = format!("{prefix}{name}");
        if kind == FileType::Directory {
            if prefix.is_empty() && name.starts_with(['.', '_']) {
                continue;
            }
            walk_seam(&root.join(&rel));
            let flags = dir_flags() | OFlags::NOFOLLOW;
            let listed = openat(dir, raw, flags, Mode::empty())
                .and_then(|sub| walk(sub.as_fd(), root, &format!("{rel}/"), files, tree));
            match listed {
                Ok(()) => {}
                Err(Errno::LOOP | Errno::NOTDIR) => tree.skip(SkipReason::Link),
                Err(_) => tree.skip(SkipReason::Unreadable),
            }
        } else if name.to_ascii_lowercase().ends_with(".md") && !is_reserved_file(name) {
            files.push(rel);
        }
    }
    Ok(())
}

/// Read and parse the file at tree-relative `rel` below the open folder
/// `dir`, or say why not. `root` names the tree for the seam.
fn read_entry(dir: BorrowedFd<'_>, root: &Path, rel: &str) -> Result<TreeEntry, SkipReason> {
    let id = ConceptId::parse(rel.strip_suffix(".md").unwrap_or(rel))
        .map_err(|_| SkipReason::InvalidName)?;
    let parts: Vec<&OsStr> = rel.split('/').map(OsStr::new).collect();
    let reason = |code: &str| match code {
        "symlink" => SkipReason::Link,
        "too_large" => SkipReason::TooLarge,
        _ => SkipReason::Unreadable,
    };
    let file = open_below(dir, root, &parts).map_err(|(code, _)| reason(code))?;
    let bytes = read_checked(file).map_err(|(code, _)| reason(code))?;
    let text = String::from_utf8(bytes).map_err(|_| SkipReason::Damaged)?;
    // A half-written file: nothing yet, or a block whose fence never closes.
    let unclosed = text.lines().next() == Some("---") && split_raw(&text).is_none();
    if text.trim().is_empty() || text.contains('\0') || unclosed {
        return Err(SkipReason::Damaged);
    }
    let entity = Entity::from_content(&text).map_err(|_| SkipReason::Damaged)?;
    Ok(TreeEntry { id, entity })
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
