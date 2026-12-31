//! #14734: folder mtimes in the receipt, and a later change kept by `undo`.
//! The plain restore is `tests/folder_mtimes.rs`, on the public API only.

use std::os::unix::fs::{MetadataExt, symlink};
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::apply::apply_on;
use crate::{FolderTime, Mtime, Receipt, apply, undo};

pub(super) fn mtime_of(sec: i64, nsec: i64) -> Mtime {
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
    set_mtime_at(&folder(tree, rel), to);
}

fn set_mtime_at(dir: &Path, to: Mtime) {
    let since = Duration::new(to.sec.try_into().unwrap(), to.nsec.try_into().unwrap());
    File::open(dir)
        .unwrap()
        .set_modified(UNIX_EPOCH + since)
        .unwrap();
}

pub(super) fn mtime(tree: &Tree, rel: &str) -> Mtime {
    mtime_at(&folder(tree, rel))
}

fn mtime_at(dir: &Path) -> Mtime {
    let meta = std::fs::symlink_metadata(dir).unwrap();
    mtime_of(meta.mtime(), meta.mtime_nsec())
}

/// Gives each folder its time; a time without nanoseconds would prove less.
pub(super) fn set_all(tree: &Tree, times: &[(&str, Mtime)]) {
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

/// `in/sub/a.pdf` goes to `Docs`; the receipt holds the root, then `in/sub`.
fn nested() -> (Tree, Plan, [(&'static str, Mtime); 2]) {
    let tree = Tree::new(&[("in/sub/a.pdf", "1")]);
    let fixed = [
        ("", mtime_of(1_609_462_861, 101_000_001)),
        ("in/sub", mtime_of(1_612_231_322, 202_000_002)),
    ];
    set_all(&tree, &fixed);
    let plan = tree.plan(&[by_extension("pdf", "Docs")]);
    (tree, plan, fixed)
}

// #14734: `apply` ended but could not read `in/sub`, so its later change is kept.
#[test]
fn undo_keeps_a_folder_whose_mtime_could_not_be_read_after_apply() {
    let (tree, plan, fixed) = nested();
    // Right after the last step `in/sub` is a symlink, which no read follows.
    let host = Fake {
        after_rename: Some(Box::new(|_: usize, from: &Path, _: &Path| {
            let dir = from.parent().unwrap();
            let real = dir.with_file_name("sub.real");
            std::fs::rename(dir, &real)?;
            symlink(&real, dir)
        })),
        ..Fake::default()
    };
    let receipt = apply_on(&host, &tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete(), "{receipt:?}");
    let read: Vec<(PathBuf, bool)> = receipt
        .folder_times
        .iter()
        .map(|t| (t.path.clone(), t.after.is_some()))
        .collect();
    assert_eq!(
        read,
        [(tree.root.clone(), true), (tree.at("in/sub"), false)]
    );

    std::fs::remove_file(tree.at("in/sub")).unwrap();
    std::fs::rename(tree.at("in/sub.real"), tree.at("in/sub")).unwrap();
    let user = mtime_of(1_700_000_000, 123_456_789);
    set_mtime(&tree, "in/sub", user);
    let loaded = Receipt::load(&tree.scope(), &tree.receipt()).unwrap();
    assert_eq!(loaded, receipt);
    let report = undo(&tree.scope(), &loaded).unwrap();
    assert_eq!(report.restored, [tree.at("in/sub/a.pdf")], "{report:?}");
    // Undo moved `a.pdf` back into `in/sub`, and still it has the user's time.
    assert_eq!(
        mtime(&tree, "in/sub"),
        user,
        "mtime_ns of in/sub after undo"
    );
    assert_eq!(mtime(&tree, ""), fixed[0].1, "the root is set back");
    let [kept] = report.kept_times.as_slice() else {
        panic!("one folder is reported: {report:?}");
    };
    assert_eq!(
        (&kept.path, kept.applied, kept.found, kept.reason.as_str()),
        (
            &tree.at("in/sub"),
            None,
            Some(user),
            "post-apply time unknown"
        )
    );
    assert!(!report.is_complete());
}

#[test]
fn undo_reports_a_folder_whose_mtime_cannot_be_read_and_leaves_it() {
    let (tree, plan, fixed) = nested();
    let receipt = apply(&tree.scope(), &plan, &tree.receipt()).unwrap();
    assert!(receipt.is_complete(), "{receipt:?}");
    // After apply, `in/sub` is swapped for a symlink to a folder outside.
    let outside = tree.receipts.join("outside");
    std::fs::rename(tree.at("in/sub"), &outside).unwrap();
    symlink(&outside, tree.at("in/sub")).unwrap();
    let mark = mtime_of(1_650_000_000, 404_000_004);
    set_mtime_at(&outside, mark);

    let report = undo(&tree.scope(), &receipt).unwrap();
    assert_eq!(
        mtime_at(&outside),
        mark,
        "the folder outside is not touched"
    );
    assert_eq!(mtime(&tree, ""), fixed[0].1, "the root is set back");
    let [kept] = report.kept_times.as_slice() else {
        panic!("one folder is reported: {report:?}");
    };
    assert_eq!((&kept.path, kept.found), (&tree.at("in/sub"), None));
    assert!(
        kept.reason.starts_with("its mtime cannot be read: "),
        "the reason names the mtime: {kept:?}"
    );
    assert!(!report.is_complete());
}
