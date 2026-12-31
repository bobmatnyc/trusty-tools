//! #14864: the start-up and dropped-event rescans and a watcher save skip
//! minified content, as the full reindex does.
//!
//! Why: only the full reindex ran the minified-content check, so a restart
//! over an unchanged tree let the start-up rescan index minified files the
//! reindex had left out, and the chunk count grew with no change on disk.
//! What: a real temp tree with one minified and one normal JS file, driven
//! through the production reindex, both rescan entry points and a watcher save.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14864_tests`.

use super::*;

use std::path::Path;

use crate::core::registry::IndexHandle;
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress};
use crate::service::walker::should_skip_content;
use crate::service::watch_loop::handle_modified;
use crate::service::watch_rescan::reconcile_registered;
use crate::service::watch_roots::WatchedRoot;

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

/// Why: a queue overflow reconciles through the watch loop's `Rescan` arm,
/// `reconcile_registered`, not the start-up helper this file's first test
/// drives. Red before the fix: the pass finds no stored hash for `packed.js`
/// and indexes it.
/// What: the overflow event Linux delivers, through the production tagging
/// and classification, then the pass that arm runs.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_dropped_event_rescan_indexes_no_minified_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let (id, indexer, tracker) = fixture(&root);
    std::fs::write(root.join("packed.js"), minified_js()).expect("write minified");
    std::fs::write(root.join("app.js"), NORMAL_JS).expect("write normal");

    let tagged = tag_rescan(overflow_event_inotify());
    let sentinel = tagged
        .paths
        .last()
        .cloned()
        .expect("tag_rescan adds a path");
    let event = classify_debounced(sentinel);
    assert_eq!(event, WatchEvent::Rescan, "setup: an overflow is a rescan");

    let roots = [WatchedRoot::from_pair(&root, &root)];
    let pass = reconcile_registered(&id, &roots, &indexer, &tracker, None)
        .await
        .expect("dropped-event rescan");
    let idx = indexer.read().await;
    assert!(
        !idx.chunk_ids_for_file("app.js").await.is_empty(),
        "setup: the dropped-event rescan must index app.js: {pass:?}"
    );
    assert!(
        idx.chunk_ids_for_file("packed.js").await.is_empty(),
        "#14864 dropped-event rescan: packed.js must not be indexed: {pass:?}"
    );
}

/// Why: a sops-encrypted `.js` compact enough to read as minified must still
/// reach the sops purge (#8922), or its old plaintext chunks stay searchable.
/// Red on 4d4e8a4096: the minified skip returned first, so `app.js` kept the
/// chunks of its plaintext version.
/// What: `app.js` is indexed as plaintext, then rewritten as one-line sops
/// JSON and saved through the watcher.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_compact_sops_save_over_plaintext_leaves_no_plaintext_chunk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let (id, indexer, tracker) = fixture(&root);
    let app = root.join("app.js");
    std::fs::write(&app, NORMAL_JS).expect("write plaintext");
    handle_modified(&app, &id, &root, &root, &indexer, &tracker).await;
    let first = indexer.read().await.chunk_ids_for_file("app.js").await;
    assert!(
        !first.is_empty(),
        "setup: the plaintext save must be indexed"
    );

    let data = crate::core::sops::enc(&"QUJD".repeat(150));
    let mac = crate::core::sops::enc("bWFj");
    let sops =
        format!("{{\"data\":\"{data}\",\"sops\":{{\"mac\":\"{mac}\",\"version\":\"3.8.1\"}}}}\n");
    assert!(
        crate::core::sops::is_sops_encrypted(&sops) && should_skip_content(&app, &sops),
        "setup: the content must read as both sops and minified"
    );
    std::fs::write(&app, &sops).expect("write sops");
    handle_modified(&app, &id, &root, &root, &indexer, &tracker).await;

    let left = indexer.read().await.chunk_ids_for_file("app.js").await;
    assert!(
        left.is_empty(),
        "#14864 sops: a compact sops save must leave no plaintext chunk: {left:?}"
    );
}
