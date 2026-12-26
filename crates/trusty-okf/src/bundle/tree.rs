//! A read-only walk of one bundle tree that counts what it leaves out (#14392).
//!
//! Why: a browser over a tree must read that tree only, write nothing and
//! say what it skipped. [`super::Bundle::open`] may recover an interrupted
//! operation, which writes; [`super::graph::read_graph`] drops a malformed
//! file without a trace.
//! What: [`read_tree`] reads every concept file under a root, id-sorted, and
//! counts each path it did not return by [`SkipReason`]. A symbolic link,
//! the root included, is never followed: each file is opened component by
//! component with `O_NOFOLLOW` (`import::open_beneath`). It takes no lock.
//! Directories at the root starting with `_` or `.` hold build machinery and
//! are not part of the tree, as in [`super::graph::read_graph`].
//! Test: `tree_reads_concepts_and_counts_every_skip`,
//! `a_linked_root_is_refused`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use serde::Serialize;

use crate::OkfError;
use crate::bundle::paths::io_err;
use crate::format::concept::Entity;
use crate::format::container::is_reserved_file;
use crate::format::id::ConceptId;
use crate::format::raw::split_raw;
use crate::import::{open_beneath, read_checked};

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
}

impl Tree {
    fn skip(&mut self, reason: SkipReason) {
        *self.skipped.entry(reason).or_insert(0) += 1;
    }
}

/// Read the tree at `root`; a missing root is an empty tree.
///
/// What: see the module doc. Only an unreadable root is an error; anything
/// below it that cannot be read is counted. A root that is a link is
/// [`OkfError::PathEscape`].
/// Test: `tree_reads_concepts_and_counts_every_skip`,
/// `a_linked_root_is_refused`.
pub fn read_tree(root: &Path) -> Result<Tree, OkfError> {
    let mut tree = Tree::default();
    let meta = match std::fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(tree),
        Err(e) => return Err(io_err(root, e)),
    };
    if !meta.is_dir() {
        return Err(OkfError::PathEscape(root.to_path_buf()));
    }
    let mut files = Vec::new();
    walk(root, "", &mut files, &mut tree).map_err(|e| io_err(root, e))?;
    files.sort();
    for rel in files {
        match read_entry(root, &rel) {
            Ok(entry) => tree.entries.push(entry),
            Err(reason) => tree.skip(reason),
        }
    }
    tree.entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(tree)
}

/// Collect the concept file paths under `dir`; `Err` only when `dir` itself
/// cannot be listed.
fn walk(dir: &Path, prefix: &str, files: &mut Vec<String>, tree: &mut Tree) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            tree.skip(SkipReason::Unreadable);
            continue;
        };
        let name = entry.file_name();
        let name = name.to_str();
        if prefix.is_empty() && name.is_some_and(|n| n.starts_with(['.', '_'])) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            tree.skip(SkipReason::Unreadable);
            continue;
        };
        if kind.is_symlink() {
            tree.skip(SkipReason::Link);
            continue;
        }
        let Some(name) = name else {
            tree.skip(SkipReason::InvalidName);
            continue;
        };
        let rel = format!("{prefix}{name}");
        if kind.is_dir() {
            if walk(&entry.path(), &format!("{rel}/"), files, tree).is_err() {
                tree.skip(SkipReason::Unreadable);
            }
        } else if name.ends_with(".md") && !is_reserved_file(name) {
            files.push(rel);
        }
    }
    Ok(())
}

/// Read and parse the file at tree-relative `rel`, or say why not.
fn read_entry(root: &Path, rel: &str) -> Result<TreeEntry, SkipReason> {
    let id = ConceptId::parse(rel.strip_suffix(".md").unwrap_or(rel))
        .map_err(|_| SkipReason::InvalidName)?;
    let parts: Vec<&OsStr> = rel.split('/').map(OsStr::new).collect();
    let reason = |code: &str| match code {
        "symlink" => SkipReason::Link,
        "too_large" => SkipReason::TooLarge,
        _ => SkipReason::Unreadable,
    };
    let file = open_beneath(root, &parts).map_err(|(code, _)| reason(code))?;
    let bytes = read_checked(file).map_err(|(code, _)| reason(code))?;
    let text = String::from_utf8(bytes).map_err(|_| SkipReason::Damaged)?;
    // A half-written file: nothing yet, or a block whose fence never closes.
    let unclosed = text.lines().next() == Some("---") && split_raw(&text).is_none();
    if text.trim().is_empty() || text.contains('\0') || unclosed {
        return Err(SkipReason::Damaged);
    }
    let entity = Entity::from_content(&text).map_err(|_| SkipReason::Damaged)?;
    if entity.get_str("source_status") == Some("deleted") {
        return Err(SkipReason::Deleted);
    }
    Ok(TreeEntry { id, entity })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Why (#14392): a skipped file must be counted, a link never followed.
    /// What: two good concepts beside one of each skip.
    /// Test: self-contained.
    #[test]
    fn tree_reads_concepts_and_counts_every_skip() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, outside) = (tmp.path().join("okg"), tmp.path().join("outside"));
        write(&root, "people/ann.md", b"---\ntype: Person\n---\nHi\n");
        write(&root, "notes/deep/plain.md", b"no frontmatter\n");
        write(&root, "notes/index.md", b"# generated\n");
        write(&root, "_sources/x.md", b"---\ntype: X\n---\n");
        write(&root, "notes/empty.md", b"");
        write(&root, "notes/half.md", b"---\ntype: Note\ntitle: Ha");
        write(&root, "notes/yaml.md", b"---\n: : x : :\n---\n");
        write(&root, "notes/binary.md", b"\xff\xfe\x00");
        write(&root, "notes/a:b.md", b"---\ntype: Note\n---\n");
        write(
            &root,
            "notes/gone.md",
            b"---\nsource_status: deleted\n---\nold\n",
        );
        write(&outside, "secret.md", b"---\ntype: Note\n---\n");
        let link = std::os::unix::fs::symlink::<&Path, &Path>;
        link(&outside.join("secret.md"), &root.join("notes/link.md")).unwrap();
        link(&outside, &root.join("folder")).unwrap();

        let tree = read_tree(&root).unwrap();
        let ids: Vec<_> = tree.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["notes/deep/plain", "people/ann"]);
        let want = [
            (SkipReason::Damaged, 4),
            (SkipReason::Deleted, 1),
            (SkipReason::InvalidName, 1),
            (SkipReason::Link, 2),
        ];
        assert_eq!(tree.skipped, BTreeMap::from(want));
        assert_eq!(read_tree(&root.join("absent")).unwrap(), Tree::default());
    }

    /// Why (#14392): a linked root is another tree.
    /// Test: self-contained.
    #[test]
    fn a_linked_root_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "other/notes/a.md", b"---\ntype: Note\n---\n");
        let link = tmp.path().join("okg");
        std::os::unix::fs::symlink(tmp.path().join("other"), &link).unwrap();
        assert!(matches!(read_tree(&link), Err(OkfError::PathEscape(_))));
    }
}
