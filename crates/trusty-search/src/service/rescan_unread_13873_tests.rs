//! #13873 case e: a rescan with the primary root absent keeps its files.
//!
//! Why: the rescan sweep protected absent ADDITIONAL roots only, so a dropped-
//! event rescan while the primary root was unmounted dropped the chunks of
//! every file the watcher tracked under it.
//! What: an index over a primary and one additional root with a redb corpus
//! kept outside both trees, driven through `reconcile_with_policy`.
//! Test: this file.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::core::corpus::CorpusStore;
use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::watch_rescan::reconcile_with_policy;
use crate::service::watch_roots::WatchedRoot;
use crate::service::IndexedFiles;

const CONTENT: &str = "pub fn rescan_13873() {}\n";

/// Index and track `key`; write `on_disk` when given.
async fn track(
    indexer: &Arc<RwLock<CodeIndexer>>,
    files: &IndexedFiles,
    key: &str,
    on_disk: Option<PathBuf>,
) {
    if let Some(path) = on_disk {
        std::fs::write(path, CONTENT).expect("write");
    }
    let idx = indexer.read().await;
    idx.index_file(key, CONTENT).await.expect("seed");
    let ids = idx.chunk_ids_for_file(key).await;
    assert!(!ids.is_empty(), "setup: {key} must hold chunks");
    files.record(PathBuf::from(key), ids).await;
}

/// Why: criterion 5. The primary root is renamed away; its tracked file must
/// keep its chunks and the pass must not read as complete. A file really
/// deleted under the present additional root is still swept (criterion 3).
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_rescan_with_an_absent_primary_root_keeps_its_tracked_files() {
    let (primary_dir, extra_dir, store) = (
        tempfile::tempdir().expect("p"),
        tempfile::tempdir().expect("e"),
        tempfile::tempdir().expect("store"),
    );
    let primary = primary_dir.path().canonicalize().expect("canonical");
    let extra = extra_dir.path().canonicalize().expect("canonical");
    let id = IndexId::new("rescan-unread-13873");
    let mut indexer = CodeIndexer::new(id.0.as_str(), primary.as_path());
    indexer.set_additional_roots(vec![extra.clone()]);
    indexer.set_corpus_store(Arc::new(
        CorpusStore::open(&store.path().join("index.redb")).expect("corpus"),
    ));
    let indexer = Arc::new(RwLock::new(indexer));
    let table = WatchedRoot::table(&primary, std::slice::from_ref(&extra));
    let files = IndexedFiles::new();
    track(&indexer, &files, "kept.rs", Some(primary.join("kept.rs"))).await;
    track(
        &indexer,
        &files,
        "@root1/live.rs",
        Some(extra.join("live.rs")),
    )
    .await;
    track(&indexer, &files, "@root1/gone.rs", None).await;
    let aside = primary.with_extension("aside13873");
    std::fs::rename(&primary, &aside).expect("unmount the primary root");

    let stats = reconcile_with_policy(&id, &table, &indexer, &files, None)
        .await
        .expect("pass");
    std::fs::rename(&aside, &primary).expect("remount");

    let ids = |key: &'static str| {
        let indexer = indexer.clone();
        async move { indexer.read().await.chunk_ids_for_file(key).await }
    };
    assert!(
        !ids("kept.rs").await.is_empty(),
        "#13873: the absent primary root's file was swept: {stats:?}"
    );
    assert!(files.paths().await.contains(&PathBuf::from("kept.rs")));
    assert!(
        ids("@root1/gone.rs").await.is_empty(),
        "control: still sweeps"
    );
    assert_eq!(stats.files_removed, 1, "only the gone file: {stats:?}");
    assert!(
        !stats.is_complete(),
        "the pass reports the kept files: {stats:?}"
    );
}
