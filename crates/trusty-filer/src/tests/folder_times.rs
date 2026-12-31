//! #14734: folder mtimes in the receipt, and a later change kept by `undo`.
//! The plain restore is `tests/folder_mtimes.rs`, on the public API only.

use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::apply::apply_on;
use crate::{FolderTime, Mtime, Receipt, apply, undo};

fn mtime_of(sec: i64, nsec: i64) -> Mtime {
    Mtime { sec, nsec }
}

/// `rel` in the tree; `""` is the root.
fn folder(tree: &Tree, rel: &str) -> PathBuf {
    if rel.is_empty() {
        tree.root.clone()
    } else {
        tree.at(rel)
    }
}

fn set_mtime(tree: &Tree, rel: &str, to: Mtime) {
    let since = Duration::new(to.sec.try_into().unwrap(), to.nsec.try_into().unwrap());
    File::open(folder(tree, rel))
        .unwrap()
        .set_modified(UNIX_EPOCH + since)
        .unwrap();
}

fn mtime(tree: &Tree, rel: &str) -> Mtime {
    let meta = std::fs::symlink_metadata(folder(tree, rel)).unwrap();
    mtime_of(meta.mtime(), meta.mtime_nsec())
}

/// Gives each folder its time; a time without nanoseconds would prove less.
fn set_all(tree: &Tree, times: &[(&str, Mtime)]) {
    for (rel, to) in times {
        set_mtime(tree, rel, *to);
        assert_eq!(mtime(tree, rel), *to, "the volume keeps nanoseconds");
    }
}

#[test]
fn undo_keeps_a_folder_mtime_the_user_changed_after_apply() {
    let tree = Tree::new(&[("in/a.pdf", "1"), ("b.txt", "2"), ("Docs/old", "")]);
    let fixed = [
        ("", mtime_of(1_609_462_861, 101_000_001)),
        ("in", mtime_of(1_612_231_322, 202_000_002)),
        ("Docs", mtime_of(1_614_740_583, 303_000_003)),
    ];
    set_all(&tree, &fixed);
    let plan = tree.plan(&[by_extension("pdf", "Docs"), by_extension("txt", "Text")]);
    let receipt = apply(&tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete(), "{receipt:?}");
    let applied = receipt
        .folder_times
        .iter()
        .find(|t| t.path == tree.at("Docs"))
        .and_then(|t| t.after);
    assert!(applied.is_some(), "{receipt:?}");

    let user = mtime_of(1_700_000_000, 123_456_789);
    set_mtime(&tree, "Docs", user);
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert_eq!(report.restored.len(), 2, "{report:?}");
    // Undo moved `a.pdf` out of `Docs`, and still `Docs` has the user's time.
    assert_eq!(mtime(&tree, "Docs"), user);
    assert_eq!(
        (mtime(&tree, ""), mtime(&tree, "in")),
        (fixed[0].1, fixed[1].1)
    );
    let [kept] = report.kept_times.as_slice() else {
        panic!("one folder is reported: {report:?}");
    };
    assert_eq!(
        (&kept.path, kept.applied, kept.found),
        (&tree.at("Docs"), applied, Some(user))
    );
    assert!(!report.is_complete());
}

#[test]
fn a_receipt_holds_the_folder_mtimes_before_the_first_step() {
    let tree = Tree::new(&[("in/a.pdf", "1")]);
    let fixed = [
        ("", mtime_of(1_609_462_861, 101_000_001)),
        ("in", mtime_of(1_612_231_322, 202_000_002)),
    ];
    set_all(&tree, &fixed);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    let host = Fake {
        before_rename: Some(Box::new(|_, _, _| panic!("simulated crash"))),
        ..Fake::default()
    };
    let run = || apply_on(&host, &tree.scope(), &plan, &tree.receipt());
    assert!(catch_unwind(AssertUnwindSafe(run)).is_err(), "no crash");
    assert_ne!(mtime(&tree, ""), fixed[0].1, "creating `Docs` set it");

    // The crash came before the end, so the first line holds them.
    let text = std::fs::read_to_string(tree.receipt()).unwrap();
    assert!(!text.contains("\"end\""), "{text}");
    let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    let recorded: Vec<FolderTime> = serde_json::from_value(first["folder_times"].clone()).unwrap();
    let want: Vec<FolderTime> = fixed
        .iter()
        .map(|(rel, before)| FolderTime {
            path: folder(&tree, rel),
            before: *before,
            after: None,
        })
        .collect();
    assert_eq!(recorded, want);

    let receipt = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(receipt.folder_times, want);
    let report = undo(&tree.scope(), &receipt).unwrap();
    assert!(report.is_complete(), "{report:?}");
    for (rel, before) in fixed {
        assert_eq!(mtime(&tree, rel), before, "folder {rel:?}");
    }
}
