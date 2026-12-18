//! #13721: the OS watch list and the consumer's root-relative skip check.
//!
//! Why: the watch list decides what the OS delivers at all, and the skip check
//! decides what the consumer drops; both must judge paths below the root, never
//! the root's own path.
//! What: the watch list over a tree holding every excluded name, over roots
//! whose own path holds `.claude/worktrees` or `.worktrees`, and the skip
//! check on the save path the watch loop runs.
//! Test: this file.

use super::*;

use std::sync::Arc;

use tokio::sync::RwLock;

use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::walker::rel_path_in_skipped_dir;
use crate::service::watch_loop::handle_modified;
use crate::service::IndexedFiles;

fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    (dir, root)
}

fn names(list: &[PathBuf]) -> Vec<String> {
    list.iter()
        .map(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

/// Why: criterion 1 at the OS boundary — no excluded name may reach the OS.
/// What: every excluded name, ordinary directories, a near-miss name, files
/// and (on unix) a symlinked directory at the top level; only the ordinary
/// directories are listed, each a direct child of the root.
/// Test: this test.
#[test]
fn watch_list_skips_each_excluded_name_and_keeps_the_rest() {
    let (_dir, root) = canonical_tempdir();
    // #13721: the colocated storage directory is never handed to the OS.
    assert!(EXCLUDED_TOP_LEVEL.contains(&".trusty-search"));
    for name in EXCLUDED_TOP_LEVEL {
        std::fs::create_dir(root.join(name)).expect("excluded dir");
    }
    for name in ["src", "crates", "docs", ".github", "targets"] {
        std::fs::create_dir(root.join(name)).expect("dir");
    }
    std::fs::write(root.join("README.md"), "readme\n").expect("file");
    std::fs::write(root.join("Cargo.toml"), "[package]\n").expect("file");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("src"), root.join("linked")).expect("symlink");

    let list = os_watch_list(&root).expect("list");
    assert_eq!(
        names(&list),
        vec![".github", "crates", "docs", "src", "targets"],
        "only non-excluded real directories are handed to the OS"
    );
    assert!(list.iter().all(|p| p.parent() == Some(root.as_path())));
}

/// Why: criterion 2 — an index rooted inside a directory with an excluded
/// name is watched like any other root.
/// What: roots at `.claude/worktrees/x`, `.worktrees/y` and `node_modules/z`
/// each list their own `src`; a file root lists nothing; a missing root is an
/// error, as the single recursive watch was.
/// Test: this test.
#[test]
fn watch_list_ignores_the_roots_own_path() {
    let (_dir, base) = canonical_tempdir();
    for root in [
        base.join(".claude").join("worktrees").join("x"),
        base.join(".worktrees").join("y"),
        base.join("node_modules").join("z"),
    ] {
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::create_dir_all(root.join("target")).expect("target");
        let list = os_watch_list(&root).expect("list");
        assert_eq!(names(&list), vec!["src"], "root {root:?}");
    }
    let file_root = base.join("single.rs");
    std::fs::write(&file_root, "fn single() {}\n").expect("file root");
    assert!(os_watch_list(&file_root).expect("file root").is_empty());
    assert!(os_watch_list(&base.join("missing")).is_err());
}

/// Why: the skip check scanned the absolute path, so a root under
/// `.claude/worktrees/` dropped every save.
/// What: judged on the root-relative path, `src/a.rs` passes while a top-level
/// `node_modules/` and a nested `target/` still skip; an event outside the
/// root keeps the whole-path test.
/// Test: this test.
#[test]
fn skip_check_is_root_relative_and_still_skips_nested_build_dirs() {
    let root = Path::new("/r/.claude/worktrees/x");
    for (rel, skipped) in [
        ("src/a.rs", false),
        ("node_modules/a.js", true),
        ("crates/y/target/z", true),
    ] {
        assert_eq!(
            event_in_skipped_dir(&root.join(rel), Path::new(rel)),
            skipped,
            "{rel}"
        );
    }
    let outside = Path::new("/elsewhere/node_modules/a.js");
    assert!(event_in_skipped_dir(outside, outside));
}

/// Why: `.worktrees` is not in the walker's skip list, so the watcher must
/// drop it on its own without changing what a full walk admits.
/// What: a nested and a top-level `.worktrees/` path are skipped by the
/// watcher check; the walker's predicate still admits the nested one.
/// Test: this test.
#[test]
fn nested_worktrees_is_dropped_by_the_watcher_but_not_by_the_walker() {
    let root = Path::new("/r");
    for rel in ["crates/y/.worktrees/w/src/b.rs", ".worktrees/w/src/b.rs"] {
        assert!(
            event_in_skipped_dir(&root.join(rel), Path::new(rel)),
            "{rel}"
        );
    }
    assert!(
        !rel_path_in_skipped_dir(Path::new("crates/y/.worktrees/w/src/b.rs"), &[]),
        "the walk's admission is unchanged"
    );
}

/// Why: criterion 2 on the consumer's save path, and the nested exclusions on
/// the same path. Fails before #13721: the absolute-path skip check matched
/// the root's own `.claude` segment and dropped `src/a.rs`.
/// What: four saves under a root at `.claude/worktrees/x`; only `src/a.rs` is
/// indexed — `node_modules/`, a nested `target/` and a nested `.worktrees/`
/// are not.
/// Test: this test.
#[tokio::test]
async fn a_save_under_a_root_inside_claude_worktrees_is_indexed() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".claude").join("worktrees").join("x");
    let id = IndexId::new("claude-worktree-root-13721");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(
        "claude-worktree-root-13721",
        root.clone(),
    )));
    let tracker = IndexedFiles::new();
    for rel in [
        "src/a.rs",
        "node_modules/m.rs",
        "crates/y/target/z.rs",
        "crates/y/.worktrees/w/src/b.rs",
    ] {
        let path = root.join(rel);
        let parent = path.parent().expect("parent");
        std::fs::create_dir_all(parent).expect("dirs");
        std::fs::write(&path, "fn saved() {}\n").expect("write");
        handle_modified(&path, &id, &root, &root, &indexer, &tracker).await;
    }
    let files = indexer
        .read()
        .await
        .indexed_file_set()
        .await
        .expect("file set");
    assert_eq!(files, vec!["src/a.rs".to_string()], "indexed: {files:?}");
}
