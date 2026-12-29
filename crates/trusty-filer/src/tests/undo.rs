//! `undo`: the old state comes back, and nothing newer is lost.

use super::*;
use crate::{RECEIPT_FORMAT, Receipt, apply, undo};

/// Applies `Docs` and `Text` rules and returns the state before.
fn applied() -> (Tree, Receipt, BTreeMap<String, String>) {
    let tree = Tree::new(&[("in/a.pdf", "1"), ("b.txt", "2")]);
    let before = tree.state();
    let plan = tree.plan(&[
        by_extension("pdf", "Docs/{year}"),
        by_extension("txt", "Text"),
    ]);
    let receipt = apply(&tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete());
    (tree, receipt, before)
}

#[test]
fn undo_refuses_an_edited_file_and_restores_the_rest() {
    let (tree, receipt, _) = applied();
    tree.write("Docs/2026/a.pdf", "9");
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].path, tree.at("Docs/2026/a.pdf"));
    assert_eq!(report.restored, [tree.at("b.txt")]);
    assert_eq!(report.kept_folders.len(), 2, "both are not empty");
    let state = tree.state();
    assert_eq!((&*state["Docs/2026/a.pdf"], &*state["b.txt"]), ("9", "2"));
    assert!(!state.contains_key("in/a.pdf"));
}

#[test]
fn undo_does_not_overwrite() {
    // The second name is only equal to the old one.
    for taken in ["b.txt", "B.TXT"] {
        let (tree, receipt, _) = applied();
        tree.write(taken, "new");
        let report = undo(&tree.scope(), &receipt).unwrap();
        assert_eq!(report.refused.len(), 1, "{report:?}");
        let state = tree.state();
        assert_eq!((&*state[taken], &*state["Text/b.txt"]), ("new", "2"));
    }
}

#[test]
fn undo_keeps_a_folder_with_a_new_file() {
    let (tree, receipt, _) = applied();
    tree.write("Text/new.txt", "mine");
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert!(report.refused.is_empty());
    assert_eq!(report.kept_folders.len(), 1);
    assert_eq!(tree.state()["Text/new.txt"], "mine");
}

#[test]
fn undo_refuses_outside_the_scope() {
    let (tree, receipt, _) = applied();
    let after = tree.state();
    let other = Tree::new(&[]);
    let report = undo(&other.scope(), &receipt).unwrap();
    assert_eq!((report.restored.len(), report.refused.len()), (0, 2));
    assert_eq!(tree.state(), after);
}

#[test]
fn undo_refuses_an_unknown_receipt_format() {
    let (tree, mut receipt, _) = applied();
    receipt.format = RECEIPT_FORMAT + 1;
    let result = undo(&tree.scope(), &receipt);
    assert!(
        matches!(result, Err(FilerError::Format { .. })),
        "{result:?}"
    );
}

#[test]
fn undo_restores_the_tree() {
    let (tree, receipt, before) = applied();
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.removed_folders.len(), 3);
    assert_eq!(tree.state(), before);
}

#[test]
fn undo_twice_changes_nothing() {
    let (tree, receipt, before) = applied();
    undo(&tree.scope(), &receipt).unwrap();
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(
        (report.restored.len(), report.already_restored.len()),
        (0, 2)
    );
    assert_eq!(tree.state(), before);
}
