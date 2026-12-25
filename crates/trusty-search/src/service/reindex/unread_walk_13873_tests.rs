//! #13873: a reindex never drops a stored file it could not see.
//!
//! Why: #13768 refuses only a walk that found zero files. A walk that found
//! some files but missed a root or a locked folder let a forced run promote a
//! corpus without those chunks, and let an incremental run prune them, because
//! each unwalked path looked deleted.
//! What: each test drives the real `run_reindex` over the #13768 fixture with
//! one location made unreadable, absent or empty. First drafts of the folder
//! and root tests are from PR #13923.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::zero_walk_13768_tests::Index;
use crate::service::reindex::auto_launch::{run_force_rebuild, LaunchMaps, LaunchOutcome};
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};

/// A `last_indexed_at` no run writes, so a stamp is visible.
const SENTINEL: &str = "sentinel-13873";

/// Write a one-function Rust file at `root/rel`.
fn write(root: &Path, rel: &str, word: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("rel has a parent")).expect("mkdir");
    std::fs::write(&path, format!("pub fn {word}() -> u8 {{\n    7\n}}\n")).expect("write");
}

/// Whether the corpus holds a content hash for the corpus key `key`.
async fn holds(index: &Index, key: &str) -> bool {
    let hashes = index.stored().await.hashes;
    hashes.iter().any(|(path, _)| path == key)
}

/// The walk report the run left on `walk_diagnostics`.
async fn report(index: &Index) -> String {
    let diag = index.handle.walk_diagnostics.read().await.clone();
    diag.last_walk_error.unwrap_or_default()
}

/// Store `key` without a file on disk, as a pushed write does.
#[cfg(unix)]
async fn push(index: &Index, key: &str) {
    let indexer = index.handle.indexer.read().await;
    indexer
        .index_file(key, "pub fn pushedgamma() -> u8 {\n    7\n}\n")
        .await
        .expect("push");
}

/// The durable rows: chunk ids and content hashes.
async fn rows(index: &Index) -> (Vec<String>, Vec<(String, String)>) {
    let stored = index.stored().await;
    (stored.chunk_ids, stored.hashes)
}

/// The corpus keys that have at least one stored chunk.
#[cfg(unix)]
async fn files(index: &Index) -> Vec<String> {
    let indexer = index.handle.indexer.read().await;
    let corpus = indexer.corpus_store().expect("a corpus is attached");
    let mut files = corpus.list_indexed_files().expect("files");
    files.sort();
    files
}

/// Run an incremental reindex that must complete, keep what it could not see,
/// report `named` and stamp nothing.
async fn reindex_withholding(index: &Index, named: &str) {
    *index.handle.last_indexed_at.write().await = Some(SENTINEL.to_owned());
    let progress = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(index.handle.clone(), progress.clone(), false)
        .await
        .expect("reindex task must not panic");
    assert_eq!(progress.status.load(), ReindexStatus::Complete);
    let stamp = index.handle.last_indexed_at.read().await.clone();
    assert_eq!(stamp.as_deref(), Some(SENTINEL), "#13873: stamped");
    assert!(progress.errors.load(Ordering::Acquire) > 0, "no error");
    let reason = report(index).await;
    assert!(reason.contains(named), "names {named}: {reason}");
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

/// A seeded index with `alphazero.rs` at the root and `nested/betazulu.rs`;
/// answers the index and `nested`.
#[cfg(unix)]
async fn seeded_with_subfolder(id: &str) -> (Index, PathBuf) {
    let index = Index::new(id);
    write(&index.root, "alphazero.rs", "alphazero");
    write(&index.root, "nested/betazulu.rs", "betazulu");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "nested/betazulu.rs").await, "setup");
    let nested = index.root.join("nested");
    (index, nested)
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

/// Why: a stat under a locked folder fails, which the prune read as deleted.
/// A file deleted in the readable part still goes, and so does the kept one
/// once its folder is readable and it is really gone.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_an_unreadable_subdirectory_keeps_its_files() {
    if is_root() {
        return;
    }
    let (index, nested) = seeded_with_subfolder("ts-13873-a-incremental").await;
    write(&index.root, "deleted.rs", "deletedgamma");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "deleted.rs").await, "setup");
    std::fs::remove_file(index.root.join("deleted.rs")).expect("delete");

    mode(&nested, 0o000);
    let status = index.reindex(false).await;
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "nested/betazulu.rs").await,
        "#13873: a file under the locked folder was pruned"
    );
    assert!(!holds(&index, "deleted.rs").await, "a real deletion goes");
    reindex_withholding(&index, "nested").await;
    mode(&nested, 0o755);

    std::fs::remove_file(nested.join("betazulu.rs")).expect("delete");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert_eq!(files(&index).await, vec!["alphazero.rs"]);
    let stamp = index.handle.last_indexed_at.read().await.clone();
    assert_ne!(stamp.as_deref(), Some(SENTINEL), "a proven run stamps");
}

/// Why: with files in an additional root the walk is not empty, so an absent
/// primary root passed the #13768 check and lost every file.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_an_absent_primary_root_keeps_its_files() {
    let (_dir, extra) = extra_root();
    let index = seeded_with_extra_root("ts-13873-c", &extra).await;
    let before = rows(&index).await;
    let aside = index.root.with_extension("aside13873");
    std::fs::rename(&index.root, &aside).expect("unmount");

    let status = index.reindex(false).await;
    assert_eq!(rows(&index).await, before, "#13873: pruned ({status:?})");
    let root = index.root.display().to_string();
    reindex_withholding(&index, &root).await;
    std::fs::rename(&aside, &index.root).expect("remount");
}

/// Why: #7434 keeps the files of an absent additional root, but the run then
/// stamped the index as current.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_an_absent_additional_root_withholds_its_stamps() {
    let (_dir, extra) = extra_root();
    let index = seeded_with_extra_root("ts-13873-extra", &extra).await;
    let before = rows(&index).await;
    let aside = extra.with_extension("aside13873");
    std::fs::rename(&extra, &aside).expect("unmount");

    reindex_withholding(&index, &extra.display().to_string()).await;
    std::fs::rename(&aside, &extra).expect("remount");
    assert_eq!(rows(&index).await, before);
}

/// Why: ruling of 2026-12-20. An unmounted volume leaves an empty mount point,
/// which looks like a root whose files were all deleted.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_empty_primary_root_beside_a_live_root_keeps_its_files() {
    let (_dir, extra) = extra_root();
    let id = "ts-13873-d";
    let index = seeded_with_extra_root(id, &extra).await;
    let before = rows(&index).await;
    std::fs::remove_file(index.root.join("primary.rs")).expect("empty the root");

    let status = index.reindex(false).await;
    assert_eq!(rows(&index).await, before, "#13873: pruned ({status:?})");
    reindex_withholding(&index, "is empty").await;

    let status = index.reindex(true).await;
    assert_eq!(rows(&index).await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
}

/// Why: a forced run promoted a corpus without the locked folder's chunks. The
/// automatic rebuild after a model change runs the same path; its refusal is
/// a failed attempt, which `AutoRebuildQueue` retries a bounded number of times.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store() {
    if is_root() {
        return;
    }
    let id = "ts-13873-a-force";
    let (index, nested) = seeded_with_subfolder(id).await;
    let before = index.stored().await;
    mode(&nested, 0o000);

    let status = index.reindex(true).await;
    let auto = run_force_rebuild(index.handle.clone(), LaunchMaps::default()).await;
    mode(&nested, 0o755);
    // Includes BM25 hits for a word in each file: the old index still answers.
    assert_eq!(index.stored().await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
    assert_eq!(auto, LaunchOutcome::Finished(ReindexStatus::Failed));
    let reason = report(&index).await;
    assert!(reason.contains("nested"), "names the folder: {reason}");
    assert!(reason.contains("exclude_globs"), "the way out: {reason}");

    assert_eq!(index.reindex(true).await, ReindexStatus::Complete);
}

/// Why: the walk lists a file it cannot open, and a forced run then lost it.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_with_an_unreadable_stored_file_keeps_every_store() {
    if is_root() {
        return;
    }
    let id = "ts-13873-file";
    let index = Index::seeded(id).await;
    let before = index.stored().await;
    let locked = index.root.join("betazulu.rs");
    mode(&locked, 0o000);

    let status = index.reindex(true).await;
    mode(&locked, 0o644);
    assert_eq!(index.stored().await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    assert!(reason.contains("betazulu.rs"), "names the file: {reason}");
}

/// Why: case b. The primary root had files, so a forced run promoted a corpus
/// without the absent additional root's chunks.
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
    assert_eq!(index.stored().await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    let root = extra.display().to_string();
    assert!(reason.contains(&root), "names the root: {reason}");
}

/// Why: a folder with nothing in the index loses nothing, so it must not
/// block a forced run.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_beside_a_never_indexed_unreadable_folder_completes() {
    if is_root() {
        return;
    }
    let index = Index::seeded("ts-13873-never").await;
    let nested = index.root.join("nested");
    write(&index.root, "nested/unseen.rs", "unseengamma");
    mode(&nested, 0o000);

    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert_eq!(files(&index).await, vec!["alphazero.rs", "betazulu.rs"]);
}

/// Why: excluding a folder is the way out the refusal names, so stored files
/// the settings exclude neither block a forced run nor outlive a normal one.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_excluded_unreadable_folder_blocks_nothing_and_its_files_go() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-excluded", |handle, _| {
        handle.exclude_globs = vec!["nested/**".to_owned()];
    });
    write(&index.root, "alphazero.rs", "alphazero");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let nested = index.root.join("nested");
    for force in [false, true] {
        push(&index, "nested/locked.rs").await;
        assert_eq!(files(&index).await.len(), 2, "setup");
        mode(&nested, 0o000);
        let status = index.reindex(force).await;
        mode(&nested, 0o755);
        assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
        assert_eq!(files(&index).await, vec!["alphazero.rs"], "force={force}");
    }
}

/// Why: a link whose target is gone may point at an unmounted volume, so its
/// stored file is not proven deleted while the link exists.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_keeps_the_file_of_an_unresolved_link() {
    let index = Index::seeded("ts-13873-link").await;
    push(&index, "link.rs").await;
    std::os::unix::fs::symlink(index.root.join("gone.rs"), index.root.join("link.rs"))
        .expect("symlink");
    let status = index.reindex(false).await;
    let kept = files(&index).await;
    assert!(kept.contains(&"link.rs".to_owned()), "{status:?}: {kept:?}");
    reindex_withholding(&index, "link.rs").await;
}

/// Why: when the stored files cannot be listed, unknown is not "nothing lost":
/// a walk that missed a folder is refused.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_over_an_unlisted_corpus_is_refused_beside_an_unreadable_folder() {
    if is_root() {
        return;
    }
    let (index, nested) = seeded_with_subfolder("ts-13873-unknown").await;
    {
        let mut indexer = index.handle.indexer.write().await;
        drop(indexer.take_corpus_store());
        indexer.corpus_open_failed = true;
    }
    mode(&nested, 0o000);
    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Failed);
    let reason = report(&index).await;
    assert!(reason.contains("nothing was replaced"), "{reason}");
}
