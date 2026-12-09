//! #12159: the watcher's new-file ingest honours the walk's `IndexBudget`.
//!
//! Each test injects a small budget through
//! `watch_budget::set_budget_for_test` rather than writing
//! `TRUSTY_MAX_INDEX_FILES` (#3769). The gates are a process-wide map, so
//! every test runs in the unnamed `#[serial]` group.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::index_budget::IndexBudget;
use crate::service::watch_budget::{
    fail_next_load_for_test, reset_for_test, set_budget_for_test, skipped,
};
use crate::service::watch_loop::{handle_modified, spawn_watch_loop};
use crate::service::watch_test_support::{await_watch_condition, start_until_ready};
use crate::service::IndexedFiles;

/// A fresh index over `root` whose watcher budget is `max_files` files.
fn fixture(name: &str, root: &Path, max_files: usize) -> (IndexId, Arc<RwLock<CodeIndexer>>) {
    let id = IndexId::new(name);
    reset_for_test(&id);
    set_budget_for_test(
        &id,
        IndexBudget {
            max_files: Some(max_files),
            max_total_bytes: Some(1 << 30),
        },
    );
    (id, Arc::new(RwLock::new(CodeIndexer::new(name, root))))
}

fn canonical_tempdir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    (dir, root)
}

async fn file_count(indexer: &Arc<RwLock<CodeIndexer>>) -> usize {
    indexer
        .read()
        .await
        .indexed_file_set()
        .await
        .expect("file set")
        .len()
}

/// Write `name` under `root` and feed it to the watcher's ingest.
async fn save(
    root: &Path,
    name: &str,
    body: &str,
    id: &IndexId,
    indexer: &Arc<RwLock<CodeIndexer>>,
    tracker: &IndexedFiles,
) {
    let path = root.join(name);
    std::fs::write(&path, body).expect("write");
    handle_modified(&path, id, root, root, indexer, tracker).await;
}

/// A bulk drop of 8 files into a watched root with a 3-file budget indexes 3
/// and reports the rest as skipped. The files are re-saved until the watcher
/// has seen them all, which gives the gate more chances to let one through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn bulk_drop_over_budget_indexes_only_the_budget() {
    let (_dir, root) = canonical_tempdir();
    let (id, indexer) = fixture("watch-budget-bulk", &root, 3);
    let tracker = IndexedFiles::new();
    let _task = start_until_ready("watch loop", || {
        spawn_watch_loop(
            &root,
            id.clone(),
            Arc::clone(&indexer),
            tracker.clone(),
            Arc::new(crate::core::file_events::FileEventFeed::new()),
        )
    });

    let settled = {
        let (root, indexer, id) = (root.clone(), Arc::clone(&indexer), id.clone());
        await_watch_condition(
            |generation| {
                for i in 0..8 {
                    let body = format!("fn drop_{i}_{generation}() {{}}\n");
                    std::fs::write(root.join(format!("f{i}.rs")), body).expect("write");
                }
            },
            move || {
                let (indexer, id) = (Arc::clone(&indexer), id.clone());
                async move { file_count(&indexer).await == 3 && skipped(&id).0 >= 5 }
            },
        )
        .await
    };

    assert!(settled, "the watcher never indexed 3 files and skipped 5");
    assert_eq!(
        file_count(&indexer).await,
        3,
        "files past the budget were indexed"
    );
    assert_eq!(skipped(&id).1, Some("over_budget"));
}

/// A drop that fits the budget indexes every file and skips none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn drop_under_budget_indexes_every_file() {
    let (_dir, root) = canonical_tempdir();
    let (id, indexer) = fixture("watch-budget-under", &root, 3);
    let tracker = IndexedFiles::new();
    for i in 0..3 {
        save(
            &root,
            &format!("u{i}.rs"),
            &format!("fn under_{i}() {{}}\n"),
            &id,
            &indexer,
            &tracker,
        )
        .await;
    }
    assert_eq!(file_count(&indexer).await, 3);
    assert_eq!(skipped(&id), (0, None));
}

/// At the budget, a new file is refused but an edit to an indexed file is
/// still indexed: an edit does not add a file to the index.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn edit_at_budget_is_still_indexed() {
    let (_dir, root) = canonical_tempdir();
    let (id, indexer) = fixture("watch-budget-edit", &root, 2);
    let tracker = IndexedFiles::new();
    save(&root, "a.rs", "fn alpha() {}\n", &id, &indexer, &tracker).await;
    save(&root, "b.rs", "fn beta() {}\n", &id, &indexer, &tracker).await;
    save(&root, "c.rs", "fn gamma() {}\n", &id, &indexer, &tracker).await;
    assert_eq!(skipped(&id).0, 1, "the third file must be refused");

    save(
        &root,
        "a.rs",
        "fn alpha_edited_12159() {}\n",
        &id,
        &indexer,
        &tracker,
    )
    .await;

    let chunks = indexer.read().await.all_chunks().await;
    assert!(
        chunks
            .iter()
            .any(|c| c.content.contains("alpha_edited_12159")),
        "the edit to an indexed file must land"
    );
    assert_eq!(file_count(&indexer).await, 2);
    assert_eq!(skipped(&id).0, 1, "an edit is not a refusal");
}

/// When the index's file set cannot be read, a new file is refused rather than
/// indexed, and the reason says the check failed. A file the last good load
/// held is still treated as an edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn unreadable_file_set_refuses_a_new_file() {
    let (_dir, root) = canonical_tempdir();
    let (id, indexer) = fixture("watch-budget-fail", &root, 10);
    let tracker = IndexedFiles::new();
    save(&root, "a.rs", "fn alpha() {}\n", &id, &indexer, &tracker).await;

    fail_next_load_for_test(&id).await;
    save(&root, "b.rs", "fn beta() {}\n", &id, &indexer, &tracker).await;

    assert_eq!(
        file_count(&indexer).await,
        1,
        "a file the check could not judge was indexed"
    );
    assert_eq!(skipped(&id), (1, Some("budget_check_failed")));
}

/// A dropped-event rescan over a tree larger than the budget indexes only the
/// budget: the rescan is the watcher's other new-file path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn rescan_over_budget_indexes_only_the_budget() {
    let (_dir, root) = canonical_tempdir();
    let (id, indexer) = fixture("watch-budget-rescan", &root, 2);
    let tracker = IndexedFiles::new();
    for i in 0..6 {
        std::fs::write(
            root.join(format!("r{i}.rs")),
            format!("fn rescan_{i}() {{}}\n"),
        )
        .expect("write");
    }
    crate::service::watch_rescan::reconcile_after_rescan(&id, &root, &root, &indexer, &tracker)
        .await
        .expect("rescan");
    assert_eq!(file_count(&indexer).await, 2);
    assert_eq!(skipped(&id).0, 4);
}
