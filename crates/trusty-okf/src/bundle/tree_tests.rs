//! Tests of the counting read-only walk, with folders swapped for links at
//! the test seam (#14392).

use std::os::unix::fs::symlink;
use std::path::PathBuf;

use super::*;
use crate::bundle::ops::fail;

const NOTE: &[u8] = b"---\ntype: Note\ntitle: Own\n---\n";
const FOREIGN: &[u8] = b"---\ntype: Note\ntitle: Foreign\n---\n";

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Why (#14392): a skipped file must be counted, a link never followed.
/// What: two good concepts beside one of each skip, at the root and below.
/// Test: self-contained.
#[test]
fn tree_reads_concepts_and_counts_every_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, outside) = (tmp.path().join("kb"), tmp.path().join("outside"));
    write(&root, "people/ann.md", b"---\ntype: Person\n---\nHi\n");
    write(&root, "notes/deep/plain.md", b"no frontmatter\n");
    write(&root, "notes/index.md", b"# generated\n");
    write(&root, "_sources/x.md", NOTE);
    write(&root, "notes/empty.md", b"");
    write(&root, "notes/half.md", b"---\ntype: Note\ntitle: Ha");
    write(&root, "notes/yaml.md", b"---\n: : x : :\n---\n");
    write(&root, "notes/binary.md", b"\xff\xfe\x00");
    write(&root, "notes/a:b.md", NOTE);
    write(&root, "_draft.md", NOTE);
    write(&root, ".hidden.md", NOTE);
    write(&root, "SHOUT.MD", NOTE);
    let deleted = b"---\nsource_status: deleted\n---\nold\n";
    write(&root, "notes/gone.md", deleted);
    write(&outside, "secret.md", FOREIGN);
    symlink(outside.join("secret.md"), root.join("notes/link.md")).unwrap();
    symlink(&outside, root.join("folder")).unwrap();

    let tree = read_tree(tmp.path(), "kb").unwrap();
    let ids: Vec<_> = tree.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["notes/deep/plain", "people/ann"]);
    let want = [
        (SkipReason::Damaged, 4),
        (SkipReason::Deleted, 1),
        (SkipReason::InvalidName, 4),
        (SkipReason::Link, 2),
    ];
    assert_eq!(tree.skipped, BTreeMap::from(want));
    // Neither the deleted entry nor a badly named file or a link.
    let unread: Vec<&str> = tree.unread.iter().map(String::as_str).collect();
    let want = ["notes/binary", "notes/empty", "notes/half", "notes/yaml"];
    assert_eq!(unread, want);
    assert_eq!(read_tree(tmp.path(), "absent").unwrap(), Tree::default());
}

/// Why (#14392): a linked parent or bundle folder is another tree.
/// Test: self-contained.
#[test]
fn a_linked_parent_or_root_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let at = |name: &str| tmp.path().join(name);
    write(&at("other"), "kb/notes/a.md", FOREIGN);
    symlink(at("other"), at("linked")).unwrap();
    std::fs::create_dir(at("parent")).unwrap();
    symlink(at("other/kb"), at("parent/kb")).unwrap();
    for parent in ["linked", "parent"] {
        let read = read_tree(&at(parent), "kb");
        assert!(matches!(read, Err(OkfError::PathEscape(_))), "{parent}");
    }
    for folder in ["", "..", "kb/notes"] {
        let read = read_tree(&at("other"), folder);
        assert!(matches!(read, Err(OkfError::PathEscape(_))), "{folder}");
    }
    let read = read_tree(&at("absent"), "kb");
    assert!(matches!(read, Err(OkfError::Io { .. })));
}

/// A parent with one own note, and another parent with more files, one of them
/// damaged, so a foreign listing would show in the entries or the counts.
fn two_parents() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (own, other) = (tmp.path().join("own"), tmp.path().join("other"));
    write(&own, "kb/notes/a.md", NOTE);
    write(&other, "kb/notes/a.md", FOREIGN);
    write(&other, "kb/notes/b.md", FOREIGN);
    write(&other, "kb/notes/half.md", b"---\ntitle: Ha");
    (tmp, own, other)
}

/// Read `own`, and when the walk reaches `at`, move `folder` away and put a
/// link to `target` in its place, as a racing writer would.
fn read_with_swap(own: &Path, at: PathBuf, folder: PathBuf, target: PathBuf) -> Tree {
    let away = own.with_file_name("away");
    let mut swapped = false;
    fail::set_before_walk(move |path| {
        if path == at && !swapped {
            swapped = true;
            std::fs::rename(&folder, &away).unwrap();
            symlink(&target, &folder).unwrap();
        }
    });
    let read = read_tree(own, "kb");
    fail::clear();
    assert!(own.with_file_name("away").exists(), "the swap did not run");
    read.unwrap()
}

/// Why (#14392 review B1): the parent and the bundle folder were checked, then
/// looked up again by path, so a swap in between showed another tree.
/// What: swaps each of them right after it is opened and again before the
/// first file is opened; the opened tree is read, nothing of the other.
/// Test: self-contained.
#[test]
fn a_root_swapped_for_a_link_is_never_read() {
    for (seam, folder) in [("", ""), ("kb", "kb"), ("kb", ""), ("kb/notes/a.md", "kb")] {
        let (_tmp, own, other) = two_parents();
        // `join("")` would add a trailing slash.
        let under = |parent: &Path, rel: &str| match rel {
            "" => parent.to_path_buf(),
            rel => parent.join(rel),
        };
        let (at, from) = (under(&own, seam), under(&own, folder));
        let tree = read_with_swap(&own, at, from, under(&other, folder));
        let titles: Vec<_> = tree
            .entries
            .iter()
            .map(|e| e.entity.get_str("title"))
            .collect();
        assert_eq!(titles, [Some("Own")], "{seam:?} {folder:?}");
        assert!(tree.skipped.is_empty(), "{seam:?}: {:?}", tree.skipped);
    }
}

/// Why (#14392 review B1): a folder inside the tree can be swapped too, before
/// it is listed or between its listing and a file's open.
/// What: neither shows an entry or a count of the other tree; the own path
/// that became a link is counted once.
/// Test: self-contained.
#[test]
fn a_subfolder_swapped_for_a_link_is_never_read() {
    let (_tmp, own, other) = two_parents();
    let notes = own.join("kb/notes");
    let tree = read_with_swap(&own, notes.clone(), notes, other.join("kb/notes"));
    assert!(tree.entries.is_empty());
    assert_eq!(tree.skipped, BTreeMap::from([(SkipReason::Link, 1)]));

    let (_tmp, own, other) = two_parents();
    write(&own, "kb/aaa/first.md", NOTE);
    // `aaa/first.md` is opened first; `notes` is listed but not yet opened.
    let at = own.join("kb/aaa/first.md");
    let tree = read_with_swap(&own, at, own.join("kb/notes"), other.join("kb/notes"));
    let ids: Vec<_> = tree.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["aaa/first"]);
    assert_eq!(tree.skipped, BTreeMap::from([(SkipReason::Link, 1)]));
}
