//! A bare repository git cannot read, and what a refused launch may not change
//! in it (#14431).

use std::path::{Path, PathBuf};
use std::process::Command;

/// What git says for [`damaged_bare`] when a call names it.
pub const GIT_ERROR: &str = "fatal: not a git repository: '.'";

/// A bare repository at `dir`, which must not exist yet; its canonical path.
pub fn bare(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir bare");
    let status = Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(dir)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git init --bare {}", dir.display());
    dir.canonicalize().expect("canonical bare")
}

/// [`bare`] with its `HEAD` overwritten, the damage of the live #14431 run: a
/// plain git call there says there is no repository at all.
pub fn damaged_bare(dir: &Path) -> PathBuf {
    let dir = bare(dir);
    std::fs::write(dir.join("HEAD"), "garbage\n").expect("damage HEAD");
    dir
}

/// Every way a bare repository can lose some of `HEAD`, `objects` and `refs`.
pub const MISSING: [&[&str]; 7] = [
    &["HEAD"],
    &["objects"],
    &["refs"],
    &["HEAD", "objects"],
    &["HEAD", "refs"],
    &["objects", "refs"],
    &["HEAD", "objects", "refs"],
];

/// [`bare`] with each entry of `missing` removed. git says the same there as
/// for [`damaged_bare`].
pub fn bare_without(dir: &Path, missing: &[&str]) -> PathBuf {
    let dir = bare(dir);
    for name in missing {
        let path = dir.join(name);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).expect("remove dir");
        } else {
            std::fs::remove_file(&path).expect("remove file");
        }
    }
    dir
}

/// Every path below `dir` with its bytes (`None` for a directory), sorted.
pub fn tree(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(at) = open.pop() {
        for entry in std::fs::read_dir(&at).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                open.push(path.clone());
                found.push((path, None));
            } else {
                let bytes = std::fs::read(&path).expect("read file");
                found.push((path, Some(bytes)));
            }
        }
    }
    found.sort();
    found
}
