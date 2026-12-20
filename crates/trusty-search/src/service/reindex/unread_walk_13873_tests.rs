//! #13873: a walk that could not read part of the index never drops its chunks.
//!
//! Why: #13768 refuses only a walk that found zero files. A walk that found
//! some files but missed a root, an include path or a locked directory let a
//! forced run promote a corpus without those chunks, and let an incremental
//! run prune them, because each unwalked path looked deleted.
//! What: each test drives the real `run_reindex` over the #13768 fixture with
//! one location made unreadable or absent. Cases a, b, c and g of the issue.
//! Test: this file.

use std::path::{Path, PathBuf};

use super::zero_walk_13768_tests::Index;
use crate::service::reindex::ReindexStatus;

/// Write a one-function Rust file at `root/rel`.
fn write(root: &Path, rel: &str, word: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("rel has a parent")).expect("mkdir");
    std::fs::write(&path, format!("pub fn {word}() -> u8 {{\n    7\n}}\n")).expect("write");
}

/// Whether the corpus holds a content hash for the corpus key `key`.
async fn holds(index: &Index, key: &str) -> bool {
    index
        .stored()
        .await
        .hashes
        .iter()
        .any(|(path, _)| path == key)
}

/// The walk report the run left on `walk_diagnostics`.
async fn report(index: &Index) -> String {
    let diag = index.handle.walk_diagnostics.read().await.clone();
    diag.last_walk_error.unwrap_or_default()
}

/// Whether the tests run as root, which ignores directory permissions.
#[cfg(unix)]
fn is_root() -> bool {
    nix::unistd::geteuid().is_root()
}

/// Set the Unix mode of `path`.
#[cfg(unix)]
fn mode(path: &Path, bits: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).expect("chmod");
}

/// An index over its root with `primary.rs` and `nested/locked.rs`, seeded.
#[cfg(unix)]
async fn seeded_with_subdirectory(id: &str) -> Index {
    let index = Index::new(id);
    write(&index.root, "primary.rs", "primaryalpha");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "nested/locked.rs").await, "setup");
    index
}

/// Why: case a. A forced run over a walk that missed a locked directory
/// promoted a corpus without that directory's chunks.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store() {
    if is_root() {
        return;
    }
    let id = "ts-13873-a-force";
    let index = seeded_with_subdirectory(id).await;
    let before = index.stored().await;
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(
        index.stored().await,
        before,
        "#13873: the index was replaced"
    );
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    assert!(reason.contains("nested"), "names the folder: {reason}");
    assert!(reason.contains("exclude_globs"), "how to skip it: {reason}");
}

/// Why: case a on the incremental path. Files under a locked directory are not
/// walked, `Path::exists` is false under it, so the prune dropped them. A file
/// really deleted under the readable part is still pruned (criterion 3).
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_an_unreadable_subdirectory_keeps_its_files() {
    if is_root() {
        return;
    }
    let index = seeded_with_subdirectory("ts-13873-a-incremental").await;
    write(&index.root, "deleted.rs", "deletedgamma");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "deleted.rs").await, "setup");
    std::fs::remove_file(index.root.join("deleted.rs")).expect("delete");
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(false).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "nested/locked.rs").await,
        "#13873: a file under the locked directory was pruned"
    );
    assert!(holds(&index, "primary.rs").await);
    assert!(
        !holds(&index, "deleted.rs").await,
        "criterion 3: a real deletion is still pruned"
    );
    let reason = report(&index).await;
    assert!(reason.contains("nested"), "the run reports it: {reason}");
}

/// Why: ruling 1, "excluded folders do not count". A locked directory the
/// index excludes does not block a forced run.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_ignores_an_unreadable_excluded_subdirectory() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-a-excluded", |handle, _| {
        handle.exclude_globs = vec!["nested/**".to_owned()];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert!(holds(&index, "primary.rs").await);
}

/// An index over its root and one additional root, with a file in each, seeded.
async fn seeded_with_extra_root(id: &str, extra: &Path) -> Index {
    let extra = extra.to_path_buf();
    let index = Index::configured(id, move |handle, _| {
        handle.additional_roots = vec![extra];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    write(&index.handle.additional_roots[0], "extra.rs", "extrabeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "primary.rs").await, "setup");
    assert!(holds(&index, "@root1/extra.rs").await, "setup");
    index
}

/// A canonical temporary directory for an additional root.
fn extra_root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().canonicalize().expect("canonical");
    (dir, path)
}

/// Why: case b. A forced run with an absent additional root promoted a corpus
/// without that root's chunks, because the primary root had files.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_with_an_absent_additional_root_keeps_every_store() {
    let (_dir, extra) = extra_root();
    let id = "ts-13873-b";
    let index = seeded_with_extra_root(id, &extra).await;
    let before = index.stored().await;
    let aside = extra.with_extension("aside13873");
    std::fs::rename(&extra, &aside).expect("unmount");

    let status = index.reindex(true).await;
    std::fs::rename(&aside, &extra).expect("remount");
    assert_eq!(
        index.stored().await,
        before,
        "#13873: the index was replaced"
    );
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    assert!(
        reason.contains(&extra.display().to_string()),
        "names the root: {reason}"
    );
}

/// Why: case c. An incremental run with an absent PRIMARY root and files in
/// an additional root pruned every primary file: only additional roots were
/// protected.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_an_absent_primary_root_keeps_its_files() {
    let (_dir, extra) = extra_root();
    let index = seeded_with_extra_root("ts-13873-c", &extra).await;
    let before = index.stored().await;
    let aside = index.root.with_extension("aside13873");
    std::fs::rename(&index.root, &aside).expect("unmount");

    let status = index.reindex(false).await;
    std::fs::rename(&aside, &index.root).expect("remount");
    let after = index.stored().await;
    assert_eq!(
        (after.chunk_ids, after.hashes),
        (before.chunk_ids, before.hashes),
        "#13873: the primary root's files were pruned ({status:?})"
    );
    let reason = report(&index).await;
    assert!(
        reason.contains(&index.root.display().to_string()),
        "the run reports it: {reason}"
    );
}

/// Why: case g, criterion 6. An include path whose parent cannot be entered
/// was dropped from the walk uncounted, so a zero-file run passed the #13768
/// gate and pruned every file.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_a_locked_include_parent_prunes_nothing() {
    if is_root() {
        return;
    }
    let id = "ts-13873-g";
    let index = Index::configured(id, |handle, root| {
        handle.include_paths = vec![root.join("pkg").join("src")];
    });
    write(&index.root, "pkg/src/lib.rs", "includedalpha");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "pkg/src/lib.rs").await, "setup");
    let before = index.stored().await;
    let pkg = index.root.join("pkg");
    mode(&pkg, 0o000);

    let status = index.reindex(false).await;
    mode(&pkg, 0o755);
    assert_eq!(
        index.stored().await,
        before,
        "#13873: the include path's files were pruned"
    );
    index.assert_refused(id, status).await;
    // #13873 item 3: the zero-file refusal names the unread location.
    let reason = report(&index).await;
    assert!(
        reason.contains(&pkg.join("src").display().to_string()),
        "names the include path: {reason}"
    );
}

/// Why: ruling 1 on the zero-file path. A locked folder the index excludes
/// counted as unreadable, so an incremental run over a tree whose indexed
/// files were all deleted was refused instead of pruning them.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_zero_file_walk_ignores_an_unreadable_excluded_subdirectory() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-excluded-zero", |handle, _| {
        handle.exclude_globs = vec!["nested/**".to_owned()];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "primary.rs").await, "setup");
    std::fs::remove_file(index.root.join("primary.rs")).expect("delete");
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(false).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert!(
        !holds(&index, "primary.rs").await,
        "criterion 3: a real deletion is pruned"
    );
}

/// Why: a file-name glob matched the probe child `excluded_dir` tested, so a
/// locked folder read as excluded and the prune dropped its files.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_file_name_glob_does_not_exclude_a_locked_folder() {
    if is_root() {
        return;
    }
    // Matches any path holding a digit; no indexed path here holds one.
    let index = Index::configured("ts-13873-name-glob", |handle, _| {
        handle.exclude_globs = vec!["*[0-9]*".to_owned()];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "nested/locked.rs").await, "setup");
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(false).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "nested/locked.rs").await,
        "#13873: a file under the locked folder was pruned"
    );
    let reason = report(&index).await;
    assert!(reason.contains("nested"), "the run reports it: {reason}");
}

/// Why: `excluded_dir` tested a folder's bare name against file globs, so the
/// std-v1 glob `**/*.db` read a locked folder `x.db/` as excluded, though its
/// files do not match it, and the prune dropped them.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_file_glob_does_not_exclude_a_locked_folder_of_the_same_name() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-folder-name-glob", |handle, _| {
        handle.exclude_globs = vec!["**/*.db".to_owned()];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    let folder = index.root.join("x.db");
    std::fs::create_dir_all(&folder).expect("mkdir");
    std::fs::write(folder.join("a.py"), "def dbfolderbeta():\n    return 7\n").expect("write");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "x.db/a.py").await, "setup");
    mode(&folder, 0o000);

    let status = index.reindex(false).await;
    mode(&folder, 0o755);
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "x.db/a.py").await,
        "#13873: a file under the locked folder was pruned"
    );
    let reason = report(&index).await;
    assert!(reason.contains("x.db"), "the run reports it: {reason}");
}

/// Why: a glob ending in a bare `/` (`**/x.db/`) matches the folder form
/// `x.db/` but not its files, so counting it as an exclusion let the prune
/// drop the locked folder's admitted files.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_trailing_slash_glob_does_not_exclude_a_locked_folder() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-trailing-slash-glob", |handle, _| {
        handle.exclude_globs = vec!["**/x.db/".to_owned()];
    });
    write(&index.root, "primary.rs", "primaryalpha");
    let folder = index.root.join("x.db");
    std::fs::create_dir_all(&folder).expect("mkdir");
    std::fs::write(
        folder.join("a.py"),
        "def slashfolderbeta():\n    return 7\n",
    )
    .expect("write");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "x.db/a.py").await, "setup");
    mode(&folder, 0o000);

    let status = index.reindex(false).await;
    mode(&folder, 0o755);
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "x.db/a.py").await,
        "#13873: a file under the locked folder was pruned"
    );
    let reason = report(&index).await;
    assert!(reason.contains("x.db"), "the run reports it: {reason}");
}

/// Why: an include path symlinked inside the root (`pkg -> vendor/pkg`) is
/// stored under `vendor/pkg/`. When the link no longer resolves, the unread
/// location was `<root>/pkg`, which no stored key starts with, so the prune
/// dropped them.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_unresolved_symlinked_include_path_keeps_its_files() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-linked-include", |handle, root| {
        handle.include_paths = vec![root.join("pkg"), root.join("app")];
    });
    write(&index.root, "vendor/pkg/lib.rs", "linkedalpha");
    write(&index.root, "app/main.rs", "appbeta");
    std::os::unix::fs::symlink("vendor/pkg", index.root.join("pkg")).expect("symlink");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "vendor/pkg/lib.rs").await, "setup");
    assert!(holds(&index, "app/main.rs").await, "setup");
    let vendor = index.root.join("vendor");
    mode(&vendor, 0o000);

    let status = index.reindex(false).await;
    mode(&vendor, 0o755);
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert!(
        holds(&index, "vendor/pkg/lib.rs").await,
        "#13873: the symlinked include path's files were pruned"
    );
    assert!(holds(&index, "app/main.rs").await);
}
