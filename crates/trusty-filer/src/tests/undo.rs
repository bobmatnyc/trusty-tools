//! `undo`: the old state comes back, and nothing newer is lost.

use std::os::unix::fs::symlink;

use super::folder_times::{mtime, mtime_of, set_all};
use super::*;
use crate::undo::undo_on;
use crate::{RECEIPT_FORMAT, Receipt, StepState, apply, undo};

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

/// Applies the moves `b -> c` and then `a -> b` of a file `x`.
fn chain(in_a: &str, in_b: &str) -> (Tree, Receipt, BTreeMap<String, String>) {
    let tree = Tree::new(&[("a/x", in_a), ("b/x", in_b), ("c/y", "")]);
    tree.date("b/x", MARCH - 1);
    let day = chrono::NaiveDate::from_ymd_opt(2026, 3, 5);
    let new = Match {
        name: Some("x".into()),
        modified_from: day,
        ..Match::default()
    };
    let old = Match {
        name: Some("x".into()),
        modified_before: day,
        ..Match::default()
    };
    let rules = [(new, "b"), (old, "c")].map(|(when, into)| Rule {
        when,
        into: into.into(),
    });
    let before = tree.state();
    let plan = tree.plan(&rules);
    assert_eq!(
        moves(&tree, &plan),
        [pair("b/x", "c/x"), pair("a/x", "b/x")]
    );
    let receipt = apply(&tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete());
    (tree, receipt, before)
}

#[test]
fn a_second_undo_of_a_chain_moves_nothing() {
    for (in_a, in_b) in [("1", "2"), ("same", "same")] {
        let (tree, receipt, before) = chain(in_a, in_b);
        let report = undo(&tree.scope(), &receipt).unwrap();
        assert_eq!(report.restored.len(), 2, "{report:?}");
        assert_eq!(tree.state(), before);

        let report = undo(&tree.scope(), &receipt).unwrap();
        assert!(report.is_complete(), "{report:?}");
        assert_eq!(report.already_restored.len(), 2);
        assert_eq!(tree.state(), before);

        // The user removes `a/x`; `b/x` is the user's own file, not the moved one.
        std::fs::remove_file(tree.at("a/x")).unwrap();
        let report = undo(&tree.scope(), &receipt).unwrap();
        assert!(report.restored.is_empty(), "{report:?}");
        assert_eq!(report.refused.len(), 1);
        assert_eq!(tree.state()["b/x"], in_b);
        assert!(!tree.at("a/x").exists());
    }
}

#[test]
fn a_chain_without_its_intent_lines_is_not_complete_after_undo() {
    let (tree, _, _) = chain("same", "same");
    let text = std::fs::read_to_string(tree.receipt()).unwrap();
    let first = text.split_inclusive('\n').next().unwrap();
    std::fs::write(tree.receipt(), first).unwrap();

    let receipt = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(receipt.steps[0].state, StepState::Unclear);
    assert_eq!(receipt.steps[1].state, StepState::Done);
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert!(!report.is_complete(), "{report:?}");
}

/// #14734: the swap happens after the check, just before the removal. A
/// removal by path would follow the link and remove the outside folder.
#[test]
fn a_parent_swapped_for_a_symlink_during_undo_keeps_outside_folders() {
    let (tree, receipt, _) = applied();
    let outside = Tree::new(&[("keep", "")]);
    std::fs::create_dir(outside.at("2026")).unwrap();
    let before = outside.state();
    let (created, real, aside) = (tree.at("Docs/2026"), tree.at("Docs"), tree.at("aside"));
    let link = outside.root.clone();
    let host = Fake {
        before_remove: Some(Box::new(move |dir: &Path| {
            if dir == created {
                std::fs::rename(&real, &aside)?;
                symlink(&link, &real)?;
            }
            Ok(())
        })),
        ..Fake::default()
    };
    let report = undo_on(&host, &tree.scope(), &receipt).unwrap();
    assert_eq!(outside.state(), before, "{report:?}");
    // The folder that was opened, now at `aside`, lost its empty `2026`.
    assert!(
        report.removed_folders.contains(&tree.at("Docs/2026")),
        "{report:?}"
    );
    let state = tree.state();
    assert_eq!((&*state["aside"], &*state["in/a.pdf"]), ("<dir>", "1"));
    assert!(!state.contains_key("aside/2026"));
    // `Docs` is a link now, so it is kept and reported.
    assert!(!report.is_complete());
}

// #14734: the set fails for the root, the first folder, and `in` is still set.
#[test]
fn undo_reports_a_folder_mtime_it_cannot_set_and_sets_the_rest() {
    let tree = Tree::new(&[("in/a.pdf", "1")]);
    let fixed = [
        ("", mtime_of(1_609_462_861, 101_000_001)),
        ("in", mtime_of(1_612_231_322, 202_000_002)),
    ];
    set_all(&tree, &fixed);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let receipt = apply(&tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete(), "{receipt:?}");
    assert_eq!(receipt.folder_times[0].path, tree.root);
    let root = tree.root.clone();
    let host = Fake {
        before_set_mtime: Some(Box::new(move |dir: &Path| {
            if dir == root {
                return Err(io::Error::other("read-only volume"));
            }
            Ok(())
        })),
        ..Fake::default()
    };
    let report = undo_on(&host, &tree.scope(), &receipt).unwrap();
    assert_eq!(report.restored, [tree.at("in/a.pdf")], "{report:?}");
    assert_eq!(
        mtime(&tree, "in"),
        fixed[1].1,
        "undo went on after the root"
    );
    let [kept] = report.kept_times.as_slice() else {
        panic!("one folder is reported: {report:?}");
    };
    assert_eq!((&kept.path, kept.found), (&tree.root, None));
    assert!(
        kept.reason.starts_with("its mtime cannot be set: ")
            && kept.reason.contains("read-only volume"),
        "{kept:?}"
    );
    assert!(!report.is_complete());
}
