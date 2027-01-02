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

use super::zero_walk_13768_tests::{rules_hold_on_tantivy, Index};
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
    index.assert_words(&["deletedgamma"], &[]).await;
    std::fs::remove_file(index.root.join("deleted.rs")).expect("delete");

    mode(&nested, 0o000);
    let status = index.reindex(false).await;
    assert_eq!(status, ReindexStatus::Complete);
    assert!(
        holds(&index, "nested/betazulu.rs").await,
        "#13873: a file under the locked folder was pruned"
    );
    assert!(!holds(&index, "deleted.rs").await, "a real deletion goes");
    let (kept, deleted) = (["alphazero", "betazulu"], ["deletedgamma"]);
    index.assert_words(&kept, &deleted).await;
    reindex_withholding(&index, "nested").await;
    index.assert_words(&kept, &deleted).await;
    mode(&nested, 0o755);

    std::fs::remove_file(nested.join("betazulu.rs")).expect("delete");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert_eq!(files(&index).await, vec!["alphazero.rs"]);
    index.assert_words(&["alphazero"], &["betazulu"]).await;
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
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;
    let root = index.root.display().to_string();
    reindex_withholding(&index, &root).await;
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;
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
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;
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
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;

    let status = index.reindex(true).await;
    assert_eq!(rows(&index).await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;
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

/// Why: a folder that can be entered but not listed (mode 0o100, or a macOS
/// privacy denial) lets the stat of a stored file succeed, so the settings check
/// could not answer; the file was kept without a report and the run was stamped.
/// A forced run is refused on the same folder.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_folder_that_cannot_be_listed_withholds_the_stamps() {
    if is_root() {
        return;
    }
    let (index, nested) = seeded_with_subfolder("ts-13873-unlistable").await;
    let before = rows(&index).await;
    mode(&nested, 0o100);
    let stat = std::fs::metadata(nested.join("betazulu.rs"));
    assert!(stat.is_ok(), "setup: the stored file answers a stat");

    reindex_withholding(&index, "nested").await;
    assert_eq!(rows(&index).await, before, "#13873: stored rows changed");
    index.assert_words(&["alphazero", "betazulu"], &[]).await;
    let forced = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(forced, ReindexStatus::Failed);
    index.assert_words(&["alphazero", "betazulu"], &[]).await;
    assert_eq!(rows(&index).await, before, "#13873: stored rows changed");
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
        index.assert_words(&["alphazero", "pushedgamma"], &[]).await;
        mode(&nested, 0o000);
        let status = index.reindex(force).await;
        mode(&nested, 0o755);
        assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
        assert_eq!(files(&index).await, vec!["alphazero.rs"], "force={force}");
        let gone = ["pushedgamma", "lockedbeta"];
        index.assert_words(&["alphazero"], &gone).await;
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
    let id = "ts-13873-unknown";
    let (index, nested) = seeded_with_subfolder(id).await;
    index.fail_corpus().await;
    mode(&nested, 0o000);
    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Failed);
    let reason = report(&index).await;
    assert!(reason.contains("nothing was replaced"), "{reason}");
    index.reopen_corpus(id).await;
    index.assert_words(&["alphazero", "betazulu"], &[]).await;
}

/// Run the prune alone, as if the walk had delivered `walked`; answers how
/// many files it counted as failed.
async fn prune_failures(index: &Index, walked: &[PathBuf]) -> usize {
    let hashes = Arc::new(dashmap::DashMap::new());
    super::prune::prune_deleted_files_from_staging(
        &index.handle,
        walked,
        &index.root,
        &hashes,
        &index.handle.id,
    )
    .await
    .failed
}

/// Why: Architect ruling. Refusing would switch vector search off after every
/// model change until every placeholder is downloaded, so a forced run goes on
/// and names each stored file it leaves out, with the way back.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_names_the_evicted_cloud_file_it_leaves_out() {
    let index = Index::seeded("ts-13873-cloud-force").await;
    // Evicted too, but never in the index, so it is not named.
    write(&index.root, "never.rs", "nevergamma");
    let _never = crate::core::cloud_file::mark_dataless_for_test(&index.root.join("never.rs"));
    let evicted = index.root.join("betazulu.rs");
    let _mark = crate::core::cloud_file::mark_dataless_for_test(&evicted);

    let status = index.reindex(true).await;
    let reason = report(&index).await;
    assert_eq!(status, ReindexStatus::Complete, "{reason}");
    assert_eq!(files(&index).await, vec!["alphazero.rs"]);
    for part in ["betazulu.rs", "only in the cloud", "Download"] {
        assert!(reason.contains(part), "{part}: {reason}");
    }
    assert!(!reason.contains("never.rs"), "never indexed: {reason}");
    let diag = index.handle.walk_diagnostics.read().await.clone();
    assert!(!diag.walk_refused, "{diag:?}");
}

/// Why: the cloud exception covers placeholders only; another stored file the
/// run cannot see still refuses it.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_reindex_with_an_evicted_and_an_unreadable_file_is_refused() {
    if is_root() {
        return;
    }
    let id = "ts-13873-cloud-locked";
    let (index, nested) = seeded_with_subfolder(id).await;
    write(&index.root, "evicted.rs", "evictedgamma");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let before = index.stored().await;
    let evicted = index.root.join("evicted.rs");
    let _mark = crate::core::cloud_file::mark_dataless_for_test(&evicted);
    mode(&nested, 0o000);

    let status = index.reindex(true).await;
    mode(&nested, 0o755);
    assert_eq!(index.stored().await, before, "#13873: replaced");
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    assert!(reason.contains("nested"), "names the folder: {reason}");
}

/// Why: an evicted file is a normal state of a cloud folder, so it keeps its
/// chunks and does not withhold the stamps for ever.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_keeps_an_evicted_cloud_file_and_stamps() {
    let index = Index::seeded("ts-13873-cloud").await;
    let before = rows(&index).await;
    let evicted = index.root.join("betazulu.rs");
    let _mark = crate::core::cloud_file::mark_dataless_for_test(&evicted);
    *index.handle.last_indexed_at.write().await = None;

    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert_eq!(rows(&index).await, before);
    let stamp = index.handle.last_indexed_at.read().await.clone();
    assert!(stamp.is_some(), "{}", report(&index).await);
}

/// Why: a root absent during the walk and back before the check looks healthy,
/// but the forced run would still lose what the walk missed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_forced_check_refuses_files_missed_while_the_primary_root_was_absent() {
    let (_dir, extra) = extra_root();
    let index = seeded_with_extra_root("ts-13873-back", &extra).await;
    let aside = index.root.with_extension("aside13873");
    std::fs::rename(&index.root, &aside).expect("unmount");
    let walk = crate::service::index_admission::walk(&index.handle);
    std::fs::rename(&aside, &index.root).expect("remount");
    assert_eq!(walk.files, vec![extra.join("extra.rs")], "setup");

    let verdict = super::zero_walk::check_forced_walk(&index.handle, &walk).await;
    let reason = verdict.expect_err("#13873: primary.rs would be lost");
    assert!(reason.contains("primary.rs"), "{reason}");
    index
        .assert_words(&["primaryalpha", "extrabeta"], &[])
        .await;
}

/// Why: a file on disk that the settings admit and the walk did not deliver
/// was missed, so the run must not claim to be current.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_prune_counts_an_admitted_file_the_walk_missed() {
    let index = Index::seeded("ts-13873-missed").await;
    let before = rows(&index).await;
    let walked = [index.root.join("alphazero.rs")];
    assert_eq!(prune_failures(&index, &walked).await, 1);
    assert_eq!(rows(&index).await, before);
    let reason = report(&index).await;
    assert!(reason.contains("betazulu.rs"), "names the file: {reason}");
}

/// Why: a prune that cannot list the stored files proves nothing current, so
/// it must withhold the stamps.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_prune_that_cannot_list_the_stored_files_counts_a_failure() {
    let index = Index::seeded("ts-13873-list").await;
    let corpus = index.handle.indexer.read().await.corpus_store();
    let corpus = corpus.expect("a corpus is attached");
    crate::core::corpus::test_support::break_chunks_table(&corpus).expect("break the table");
    assert_eq!(prune_failures(&index, &[]).await, 1);
}

/// Why: a stored key can be a second name of a file the walk delivers (a link
/// that is no longer followed, a case-only rename). Nothing is lost with it, so
/// it blocks neither a forced run nor the stamps.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_second_name_of_a_walked_file_blocks_nothing() {
    let index = Index::configured("ts-13873-alias", |handle, _| handle.follow_links = false);
    write(&index.root, "alphazero.rs", "alphazero");
    std::os::unix::fs::symlink(index.root.join("alphazero.rs"), index.root.join("alias.rs"))
        .expect("symlink");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    push(&index, "alias.rs").await;
    index.assert_words(&["alphazero", "pushedgamma"], &[]).await;
    *index.handle.last_indexed_at.write().await = None;

    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let stamp = index.handle.last_indexed_at.read().await.clone();
    assert!(stamp.is_some(), "{}", report(&index).await);
    index.assert_words(&["alphazero"], &[]).await;
    let status = index.reindex(true).await;
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert_eq!(files(&index).await, vec!["alphazero.rs"]);
    index.assert_words(&["alphazero"], &["pushedgamma"]).await;
}

/// Why: opening a file the walk did not deliver can block for ever, here on a
/// FIFO with no writer, or make a cloud provider download it.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_never_opens_an_unwalked_file() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let index = Index::seeded("ts-13873-fifo").await;
    push(&index, "pipe.rs").await;
    let fifo = index.root.join("pipe.rs");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("no NUL");
    // SAFETY: NUL-terminated path in a private temp dir; creates the node.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());

    let bound = std::time::Duration::from_secs(20);
    let run = tokio::time::timeout(bound, index.reindex(false)).await;
    // Release a reader blocked in open, so a red run still ends; never blocks.
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo);
    assert_eq!(
        run.expect("the run opened the FIFO"),
        ReindexStatus::Complete
    );
    assert_eq!(files(&index).await, vec!["alphazero.rs", "betazulu.rs"]);
}

/// Why (#14194): see `the_zero_walk_rules_hold_on_tantivy`. The list holds
/// every rule of this file.
/// Test: this test.
#[cfg(unix)]
#[test]
#[serial_test::parallel]
fn the_unread_walk_rules_hold_on_tantivy() {
    rules_hold_on_tantivy(
        "unread_walk_13873_tests",
        &[
            "a_forced_reindex_with_an_unreadable_subdirectory_keeps_every_store",
            "a_forced_reindex_with_an_unreadable_stored_file_keeps_every_store",
            "a_forced_reindex_with_an_absent_additional_root_keeps_every_store",
            "a_forced_reindex_beside_a_never_indexed_unreadable_folder_completes",
            "an_incremental_reindex_keeps_the_file_of_an_unresolved_link",
            "a_forced_reindex_names_the_evicted_cloud_file_it_leaves_out",
            "a_forced_reindex_with_an_evicted_and_an_unreadable_file_is_refused",
            "an_incremental_reindex_keeps_an_evicted_cloud_file_and_stamps",
            "an_incremental_reindex_never_opens_an_unwalked_file",
            "a_prune_counts_an_admitted_file_the_walk_missed",
            "a_prune_that_cannot_list_the_stored_files_counts_a_failure",
            "an_incremental_reindex_with_an_unreadable_subdirectory_keeps_its_files",
            "an_incremental_reindex_with_an_absent_primary_root_keeps_its_files",
            "an_incremental_reindex_with_an_absent_additional_root_withholds_its_stamps",
            "an_empty_primary_root_beside_a_live_root_keeps_its_files",
            "a_folder_that_cannot_be_listed_withholds_the_stamps",
            "an_excluded_unreadable_folder_blocks_nothing_and_its_files_go",
            "a_forced_reindex_over_an_unlisted_corpus_is_refused_beside_an_unreadable_folder",
            "a_forced_check_refuses_files_missed_while_the_primary_root_was_absent",
            "a_second_name_of_a_walked_file_blocks_nothing",
            "an_incremental_zero_file_walk_ignores_an_unreadable_excluded_folder",
            "a_zero_file_refusal_names_the_unread_folder",
            "an_incremental_reindex_with_a_locked_include_parent_is_refused",
            "an_incremental_reindex_with_a_locked_symlinked_include_path_is_refused",
            "a_reindex_reports_a_locked_folder_with_no_stored_files",
        ],
    );
}

/// Why: ruling 1 on the zero-file path. A locked folder the index excludes
/// counted as unreadable, so an incremental run over a tree whose indexed
/// files were all deleted was refused instead of pruning them.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_zero_file_walk_ignores_an_unreadable_excluded_folder() {
    if is_root() {
        return;
    }
    let index = Index::configured("ts-13873-excluded-zero", |handle, _| {
        handle.exclude_globs = vec!["nested/**".to_owned()];
    });
    write(&index.root, "primaryalpha.rs", "primaryalpha");
    write(&index.root, "nested/locked.rs", "lockedbeta");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert_eq!(files(&index).await, vec!["primaryalpha.rs"], "setup");
    std::fs::remove_file(index.root.join("primaryalpha.rs")).expect("delete");
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(false).await;
    mode(&nested, 0o755);
    assert_eq!(status, ReindexStatus::Complete, "{}", report(&index).await);
    assert!(files(&index).await.is_empty(), "criterion 3: pruned");
}

/// Why: the zero-file refusal gave a count of unread entries, so the operator
/// could not tell which folder to unlock or exclude.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_zero_file_refusal_names_the_unread_folder() {
    if is_root() {
        return;
    }
    let id = "ts-13873-named";
    let index = Index::new(id);
    write(&index.root, "nested/betazulu.rs", "betazulu");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    let before = rows(&index).await;
    let nested = index.root.join("nested");
    mode(&nested, 0o000);

    let status = index.reindex(false).await;
    mode(&nested, 0o755);
    assert_eq!(rows(&index).await, before, "#13768: pruned");
    index.assert_refused(id, status).await;
    let reason = report(&index).await;
    assert!(reason.contains(&nested.display().to_string()), "{reason}");
    assert!(reason.contains("exclude_globs"), "the way out: {reason}");
}

/// Refuse an incremental run over `index`, whose include path `include` lost
/// its readable parent `locked`; nothing stored changes.
#[cfg(unix)]
async fn assert_locked_include_refused(id: &str, index: &Index, include: &Path, locked: &Path) {
    let before = rows(index).await;
    mode(locked, 0o000);
    let status = index.reindex(false).await;
    mode(locked, 0o755);
    assert_eq!(rows(index).await, before, "#13873: rows changed");
    index.assert_refused(id, status).await;
    let reason = report(index).await;
    assert!(reason.contains(&include.display().to_string()), "{reason}");
}

/// Why: criterion 6. An include path under a parent that cannot be entered
/// failed to resolve and was dropped uncounted, so the zero-file run went
/// through as if every file were deleted.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_a_locked_include_parent_is_refused() {
    if is_root() {
        return;
    }
    let id = "ts-13873-include-parent";
    let index = Index::configured(id, |handle, root| {
        handle.include_paths = vec![root.join("pkg/src")];
    });
    write(&index.root, "pkg/src/lib.rs", "includealpha");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "pkg/src/lib.rs").await, "setup");
    let (include, locked) = (index.root.join("pkg/src"), index.root.join("pkg"));
    assert_locked_include_refused(id, &index, &include, &locked).await;
}

/// Why: criterion 6 for an include path that is a symlink inside the root
/// (`pkg -> vendor/pkg`): its target's folder cannot be entered, so the link
/// does not resolve and the path was dropped uncounted.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_incremental_reindex_with_a_locked_symlinked_include_path_is_refused() {
    if is_root() {
        return;
    }
    let id = "ts-13873-linked-include";
    let index = Index::configured(id, |handle, root| {
        handle.include_paths = vec![root.join("pkg")];
    });
    write(&index.root, "vendor/pkg/lib.rs", "linkedalpha");
    std::os::unix::fs::symlink("vendor/pkg", index.root.join("pkg")).expect("symlink");
    assert_eq!(index.reindex(false).await, ReindexStatus::Complete);
    assert!(holds(&index, "vendor/pkg/lib.rs").await, "setup");
    let (include, locked) = (index.root.join("pkg"), index.root.join("vendor"));
    assert_locked_include_refused(id, &index, &include, &locked).await;
}

/// Why: a locked folder with nothing in the index lost nothing, so neither
/// run said it existed, and its files stayed out of the index unreported.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_reindex_reports_a_locked_folder_with_no_stored_files() {
    if is_root() {
        return;
    }
    let index = Index::seeded("ts-13873-unstored").await;
    let nested = index.root.join("nested");
    write(&index.root, "nested/unseen.rs", "unseengamma");
    mode(&nested, 0o000);
    let mut runs = Vec::new();
    for force in [false, true] {
        let status = index.reindex(force).await;
        runs.push((force, status, report(&index).await));
    }
    mode(&nested, 0o755);
    for (force, status, reason) in runs {
        assert_eq!(status, ReindexStatus::Complete, "force={force}: {reason}");
        let named = reason.contains(&nested.display().to_string());
        assert!(named, "#13873: force={force} did not report it: {reason}");
    }
    assert_eq!(files(&index).await, vec!["alphazero.rs", "betazulu.rs"]);
}
