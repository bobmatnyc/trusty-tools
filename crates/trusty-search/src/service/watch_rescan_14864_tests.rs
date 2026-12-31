//! #14864: the start-up rescan and a watcher save skip minified content, as
//! the full reindex does.
//!
//! Why: only the full reindex ran the minified-content check, so a restart
//! over an unchanged tree let the start-up rescan index minified files the
//! reindex had left out, and the chunk count grew with no change on disk.
//! What: a real temp tree with one minified and one normal JS file, driven
//! through the production reindex, rescan and watcher save.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14864_tests`.

use super::*;

use std::path::Path;

use crate::core::registry::IndexHandle;
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress};
use crate::service::walker::should_skip_content;
use crate::service::watch_loop::handle_modified;

/// A readable JS file with one function.
const NORMAL_JS: &str = "function alpha14864(a) {\n  return a + 1;\n}\n";

/// One physical line of JS, longer than the walker's minified threshold.
fn minified_js() -> String {
    let body: String = (0..40)
        .map(|i| format!("function m{i}(a){{return a+{i}}}"))
        .collect();
    format!("{body}\n")
}

/// Every chunk the index holds, as `(file, id)` pairs, sorted.
async fn chunk_rows(indexer: &Arc<RwLock<CodeIndexer>>) -> Vec<(String, String)> {
    let chunks = indexer
        .read()
        .await
        .raw_chunks_snapshot()
        .await
        .expect("chunk snapshot");
    let mut rows: Vec<(String, String)> = chunks.into_iter().map(|c| (c.file, c.id)).collect();
    rows.sort();
    rows
}

/// Why: the #14864 defect. A full reindex skips `packed.js`; the rescan a
/// watch start sends must leave the chunks exactly as the reindex left them.
/// Red before the fix: the rescan finds no stored hash for `packed.js`, so it
/// indexes it, and the chunk-row assertion fails with the extra rows.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_rescan_after_a_full_reindex_indexes_no_minified_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let minified = minified_js();
    assert!(
        should_skip_content(Path::new("packed.js"), &minified),
        "setup: the content must read as minified"
    );
    std::fs::write(root.join("packed.js"), &minified).expect("write minified");
    std::fs::write(root.join("app.js"), NORMAL_JS).expect("write normal");
    let (id, indexer, tracker) = fixture(&root);
    let bare = IndexHandle::bare(id.clone(), Arc::clone(&indexer), root.clone());
    let handle = Arc::new(bare);

    spawn_reindex_awaitable(handle, Arc::new(ReindexProgress::new()), false)
        .await
        .expect("reindex task must not panic");
    let before = chunk_rows(&indexer).await;
    assert!(
        before.iter().any(|(f, _)| f == "app.js"),
        "setup: the reindex must index app.js: {before:?}"
    );
    assert!(
        before.iter().all(|(f, _)| f != "packed.js"),
        "setup: the reindex must skip packed.js: {before:?}"
    );

    let pass = reconcile_after_rescan(&id, &root, &root, &indexer, &tracker)
        .await
        .expect("rescan");
    let after = chunk_rows(&indexer).await;
    assert_eq!(after, before, "the rescan changed the chunks: {pass:?}");
    let packed = indexer.read().await.chunk_ids_for_file("packed.js").await;
    assert!(
        packed.is_empty(),
        "the rescan must not index packed.js: {pass:?}"
    );
}

/// Why: the watcher's per-event path had the same gap. A save of minified
/// content indexes nothing; a save of normal content still lands.
/// Red before the fix: `packed.js` holds the chunks of its functions.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_watcher_save_of_minified_content_indexes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let (id, indexer, tracker) = fixture(&root);
    let packed = root.join("packed.js");
    let app = root.join("app.js");
    std::fs::write(&packed, minified_js()).expect("write minified");
    std::fs::write(&app, NORMAL_JS).expect("write normal");

    handle_modified(&packed, &id, &root, &root, &indexer, &tracker).await;
    handle_modified(&app, &id, &root, &root, &indexer, &tracker).await;

    let idx = indexer.read().await;
    assert!(
        !idx.chunk_ids_for_file("app.js").await.is_empty(),
        "setup: a normal save must be indexed"
    );
    assert!(
        idx.chunk_ids_for_file("packed.js").await.is_empty(),
        "a minified save must not be indexed"
    );
}
