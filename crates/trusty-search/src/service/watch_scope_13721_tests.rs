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

/// Why: #13721 — the split mode judges the root-relative path; the single
/// recursive mode keeps main's whole-path test, on every host.
/// What: for a nested `.worktrees/` save and a save under a root inside
/// `.claude/worktrees/`, `SingleRecursive` answers as `path_in_skipped_dir`
/// (keep, drop) and `Split` the reverse (drop, keep).
/// Test: this test.
#[test]
fn the_skip_test_follows_the_watch_mode() {
    use crate::service::watcher::WatchMode;
    let nested = (
        Path::new("/r/crates/y/.worktrees/w/src/b.rs"),
        Path::new("crates/y/.worktrees/w/src/b.rs"),
    );
    let under_claude = (
        Path::new("/r/.claude/worktrees/x/src/a.rs"),
        Path::new("src/a.rs"),
    );
    for (path, rel) in [nested, under_claude] {
        assert_eq!(
            WatchMode::SingleRecursive.skips_event(path, rel),
            path_in_skipped_dir(path),
            "{path:?}"
        );
    }
    assert!(!WatchMode::SingleRecursive.skips_event(nested.0, nested.1));
    assert!(WatchMode::SingleRecursive.skips_event(under_claude.0, under_claude.1));
    assert!(WatchMode::Split.skips_event(nested.0, nested.1));
    assert!(!WatchMode::Split.skips_event(under_claude.0, under_claude.1));
}

/// Save every `rels` file under `root` through the consumer's save path and
/// return the indexed file set, sorted.
async fn indexed_after_saves(root: &Path, name: &str, rels: &[&str]) -> Vec<String> {
    let id = IndexId::new(name);
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(name, root.to_path_buf())));
    let tracker = IndexedFiles::new();
    for rel in rels {
        let path = root.join(rel);
        let parent = path.parent().expect("parent");
        std::fs::create_dir_all(parent).expect("dirs");
        std::fs::write(&path, "fn saved() {}\n").expect("write");
        handle_modified(&path, &id, root, root, &indexer, &tracker).await;
    }
    let mut files = indexer
        .read()
        .await
        .indexed_file_set()
        .await
        .expect("file set");
    files.sort();
    files
}

/// Why: #13721 — off FSEvents the consumer keeps main's skip-dir handling;
/// on FSEvents it judges the root-relative path. Fails at the commit that ran
/// the root-relative test on every backend: on inotify (a) dropped
/// `b.rs` and (b) indexed `src/a.rs`.
/// What: through the consumer's save path, (a) a root `<tmp>/r` saving
/// `src/a.rs` and a nested `crates/y/.worktrees/w/src/b.rs`, and (b) a root
/// at `<tmp>/.claude/worktrees/x` saving `src/a.rs`, `node_modules/m.rs` and
/// `crates/y/target/z.rs`. Off FSEvents, as on main: (a) indexes both files,
/// (b) indexes nothing. On FSEvents: (a) indexes only `src/a.rs`, (b) only
/// `src/a.rs`.
/// Test: this test.
#[tokio::test]
async fn the_consumer_skips_dirs_as_main_did_off_fsevents() {
    use crate::service::watcher::{watch_mode_for, WatchMode};
    use notify::Watcher;
    let split = watch_mode_for(notify::RecommendedWatcher::kind()) == WatchMode::Split;
    let (_dir, base) = canonical_tempdir();

    let nested = "crates/y/.worktrees/w/src/b.rs";
    let a = indexed_after_saves(
        &base.join("r"),
        "nested-worktrees-13721",
        &["src/a.rs", nested],
    )
    .await;
    let want_a = if split {
        vec!["src/a.rs".to_string()]
    } else {
        vec![nested.to_string(), "src/a.rs".to_string()]
    };
    assert_eq!(a, want_a, "(a) nested .worktrees, split {split}");

    let root = base.join(".claude").join("worktrees").join("x");
    let b = indexed_after_saves(
        &root,
        "claude-worktree-root-13721",
        &["src/a.rs", "node_modules/m.rs", "crates/y/target/z.rs"],
    )
    .await;
    let want_b = if split {
        vec!["src/a.rs".to_string()]
    } else {
        Vec::new()
    };
    assert_eq!(
        b, want_b,
        "(b) root inside .claude/worktrees, split {split}"
    );
}

/// Why: #13721 points 1 and 2 — the raw filter must drop nested skip
/// directories under every root, and the Architect's churn paths only under
/// the Architect's root.
/// What: `is_noise_path` over one root, with and without the Architect flag:
/// `a/node_modules/x.js`, `scripts/__pycache__/m.pyc` and
/// `pkg/sub/target/debug/foo` are noise either way; `local/cache/c.rs`,
/// `local/meta/sched.alive.tmp` and `inbox/statusline-usage.json.tmp` are
/// noise only with the flag; `local/cache2/k.rs`, `src/lib.rs`, the root
/// itself and a path outside the root are never noise.
/// Test: this test.
#[test]
fn nested_skip_dirs_are_noise_and_architect_paths_only_under_an_architect_root() {
    let root = Path::new("/r");
    for rel in [
        "a/node_modules/x.js",
        "scripts/__pycache__/m.pyc",
        "pkg/sub/target/debug/foo",
    ] {
        for architect in [false, true] {
            assert!(
                is_noise_path(root, architect, &root.join(rel)),
                "{rel} kept, architect {architect}"
            );
        }
    }
    for rel in [
        "local/cache/c.rs",
        "local/meta/sched.alive.tmp",
        "inbox/statusline-usage.json.tmp",
    ] {
        assert!(is_noise_path(root, true, &root.join(rel)), "{rel} kept");
        assert!(
            !is_noise_path(root, false, &root.join(rel)),
            "{rel} dropped under a plain root"
        );
    }
    for path in [
        root.join("local/cache2/k.rs"),
        root.join("src/lib.rs"),
        root.to_path_buf(),
        PathBuf::from("/elsewhere/node_modules/x.js"),
    ] {
        for architect in [false, true] {
            assert!(
                !is_noise_path(root, architect, &path),
                "{} dropped, architect {architect}",
                path.display()
            );
        }
    }
}

/// Why: #13721 point 2 — the Architect-root check must match the Architect's
/// project only, and fail toward keeping events.
/// What: `.trusty-mpm.toml` with `profile = "supervisor"` is an Architect
/// root; `profile = "pm"`, no profile key, no file and a file that does not
/// parse are not.
/// Test: this test.
#[test]
fn only_a_supervisor_profile_marks_an_architect_root() {
    let cases: [(Option<&str>, bool); 5] = [
        (Some("profile = \"supervisor\"\n"), true),
        (Some("profile = \"pm\"\n"), false),
        (Some("[other]\nprofile = \"supervisor\"\n"), false),
        (Some("profile = \n"), false),
        (None, false),
    ];
    for (body, want) in cases {
        let (_dir, root) = canonical_tempdir();
        if let Some(body) = body {
            std::fs::write(root.join(".trusty-mpm.toml"), body).expect("project file");
        }
        assert_eq!(is_architect_root(&root), want, "body {body:?}");
    }
}

/// Why: #13721 failure path — a project file that cannot be trusted must
/// leave the root unmarked, so every event is kept, and must never panic.
/// What: a `profile` that is an integer, boolean, array or table; a file of
/// invalid UTF-8; a directory named `.trusty-mpm.toml`; and (unix) a
/// supervisor file with mode 000, asserted only when the process cannot read
/// it anyway, which is the case when the suite runs as root.
/// Test: this test.
#[test]
fn an_untrustworthy_project_file_never_marks_an_architect_root() {
    for body in [
        "profile = 5\n".as_bytes(),
        b"profile = true\n",
        b"profile = [\"supervisor\"]\n",
        b"[profile]\nname = \"supervisor\"\n",
        b"profile = \"supervisor\"\n\xff\xfe",
    ] {
        let (_dir, root) = canonical_tempdir();
        std::fs::write(root.join(".trusty-mpm.toml"), body).expect("project file");
        assert!(
            !is_architect_root(&root),
            "body {:?}",
            String::from_utf8_lossy(body)
        );
    }
    let (_dir, root) = canonical_tempdir();
    std::fs::create_dir(root.join(".trusty-mpm.toml")).expect("directory in its place");
    assert!(
        !is_architect_root(&root),
        "a directory is not a project file"
    );
}

/// Why: as above, for a project file the process may not read.
/// What: a supervisor file with mode 000. Root reads it regardless, so the
/// assertion runs only when this process is refused (checked by reading it).
/// Test: this test.
#[cfg(unix)]
#[test]
fn an_unreadable_project_file_does_not_mark_an_architect_root() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root) = canonical_tempdir();
    let file = root.join(".trusty-mpm.toml");
    std::fs::write(&file, "profile = \"supervisor\"\n").expect("project file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    // Running as root, the read succeeds and the file is legitimately marked.
    if std::fs::read_to_string(&file).is_ok() {
        return;
    }
    assert!(!is_architect_root(&root));
}
