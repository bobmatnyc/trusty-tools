//! The folders that moves and new folders go through (#14734).

use std::os::unix::fs::symlink;

use super::*;
use crate::facts::Facts;

/// A tree with a folder `real` and a link `link` to an outside tree that has
/// a folder `x`.
fn linked() -> (Tree, Tree) {
    let tree = Tree::new(&[("real/x/a", "1")]);
    let outside = Tree::new(&[("x/keep", "")]);
    symlink(&outside.root, tree.at("link")).unwrap();
    (tree, outside)
}

#[test]
fn open_dir_refuses_a_symlink_on_the_way() {
    let (tree, outside) = linked();
    let (before, outside_before) = (tree.state(), outside.state());
    let (host, scope) = (Fake::default(), tree.scope());
    let facts = Facts::new(&host, &scope);
    for dir in ["link", "link/x"] {
        assert_refused(facts.open_dir(&tree.at(dir)), "symlink");
    }
    assert_eq!((tree.state(), outside.state()), (before, outside_before));
    // Nothing is held or changed, so the real folders still open.
    assert!(facts.open_dir(&tree.at("real/x")).is_ok());
}

#[test]
fn make_dir_creates_nothing_through_a_parent_swapped_for_a_symlink() {
    let (tree, outside) = linked();
    let outside_before = outside.state();
    let (host, scope) = (Fake::default(), tree.scope());
    let facts = Facts::new(&host, &scope);
    // Checked as a folder, then swapped for a link before the folder is made.
    facts.check_resolved(&tree.at("real")).unwrap();
    std::fs::rename(tree.at("real"), tree.at("aside")).unwrap();
    symlink(&outside.root, tree.at("real")).unwrap();
    assert!(facts.make_dir(&tree.at("real"), "new").is_err());
    assert_eq!(outside.state(), outside_before);
    assert!(!tree.at("aside/new").exists());
}
