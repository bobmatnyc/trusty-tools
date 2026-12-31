//! Undo sets back the mtime of every folder that apply changed (#14734).
//!
//! What: a nested tree with pre-existing source and destination folders, each
//! at its own fixed mtime with nanoseconds, through plan, apply and undo. The
//! public API only, so this file also runs against a library without the fix.

use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use trusty_filer::{Job, Match, Organize, Rule, Scope, apply, plan, undo};

/// Every folder of the tree before apply, with seconds and nanoseconds.
const FOLDERS: [(&str, u64, u32); 7] = [
    ("", 1_609_462_861, 101_000_001),
    ("Photos", 1_612_231_322, 202_000_002),
    ("Text", 1_614_740_583, 303_000_003),
    ("in", 1_617_505_444, 404_000_004),
    ("in/a", 1_620_191_105, 505_000_005),
    ("in/a/b", 1_622_959_566, 606_000_006),
    ("stay", 1_625_641_627, 707_000_007),
];

const FILES: [&str; 8] = [
    "loose.md",
    "Photos/old.jpg",
    "Text/keep.dat",
    "in/keep.dat",
    "in/a/bill.pdf",
    "in/a/b/photo.jpg",
    "in/a/b/notes.txt",
    "stay/stay.dat",
];

/// `rel` below `root`; `""` is the root.
fn at(root: &Path, rel: &str) -> PathBuf {
    if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

fn mtime_ns(path: &Path) -> i128 {
    let meta = std::fs::symlink_metadata(path).unwrap();
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

/// The mtime of every folder in [`FOLDERS`], with its name.
fn folder_mtimes(root: &Path) -> Vec<(&'static str, i128)> {
    FOLDERS
        .iter()
        .map(|(rel, _, _)| (*rel, mtime_ns(&at(root, rel))))
        .collect()
}

fn rule(extension: &str, into: &str) -> Rule {
    Rule {
        when: Match {
            extensions: vec![extension.into()],
            ..Match::default()
        },
        into: into.into(),
    }
}

#[test]
fn undo_restores_the_mtimes_of_pre_existing_folders() {
    let (dir, receipts) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path().canonicalize().unwrap();
    for rel in FILES {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, rel).unwrap();
    }
    // After the files, since a new entry sets the mtime of its folder.
    for (rel, sec, nsec) in FOLDERS {
        let time = UNIX_EPOCH + Duration::new(sec, nsec);
        File::open(at(&root, rel))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    let before = folder_mtimes(&root);
    let fixed: Vec<(&str, i128)> = FOLDERS
        .iter()
        .map(|(rel, sec, nsec)| (*rel, i128::from(*sec) * 1_000_000_000 + i128::from(*nsec)))
        .collect();
    assert_eq!(before, fixed, "the volume keeps nanoseconds");

    let scope = Scope::new([&root]).unwrap();
    let job = Job::Organize(Organize {
        sources: vec![root.clone()],
        target: root.clone(),
        rules: vec![
            rule("pdf", "Finance"),
            rule("txt", "Text/{year}"),
            rule("jpg", "Photos"),
            rule("md", "Notes"),
        ],
    });
    let planned = plan(&scope, &job).unwrap();
    let receipt = apply(&scope, &planned, &receipts.path().join("receipt.jsonl")).unwrap();
    assert!(receipt.is_complete(), "{:?}", receipt.failure);
    let changed: Vec<&str> = folder_mtimes(&root)
        .into_iter()
        .zip(&before)
        .filter(|(now, then)| now != *then)
        .map(|((rel, _), _)| rel)
        .collect();
    assert_eq!(changed, ["", "Photos", "Text", "in/a", "in/a/b"]);

    let report = undo(&scope, &receipt).unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(
        folder_mtimes(&root),
        before,
        "mtime_ns per folder after undo"
    );
}
