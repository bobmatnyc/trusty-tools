//! #12315: the batch writer removes a file's prior chunks before it commits.
//!
//! `index_files_batch` upserted by id and never removed the rows a file held
//! from an earlier chunking, so a long function committed whole kept its
//! parent row beside the windows that replaced it, and a line-shift edit kept
//! every old-span id. The rig is #10481's (`MockEmbedder` window 20).

use super::window_split_10481::{long_fn, rig, DIM, WINDOW};
use super::*;
use crate::core::registry::IndexId;
use crate::service::indexed_files::IndexedFiles;
use crate::service::watch_rescan::reconcile_after_rescan;
use tokio::sync::RwLock;

fn file(content: &str) -> Vec<(String, String)> {
    vec![("src/a.rs".to_string(), content.to_string())]
}

/// Sorted ids the indexer holds for `path`.
async fn stored_ids(indexer: &CodeIndexer, path: &str) -> Vec<String> {
    let mut ids: Vec<String> = indexer
        .raw_chunks_snapshot()
        .await
        .expect("chunks")
        .into_iter()
        .filter(|c| c.file == path)
        .map(|c| c.id)
        .collect();
    ids.sort();
    ids
}

/// A) A long function committed unsplit, then re-sent through the batch writer
/// once the window is known, keeps only its windows.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn a_batch_write_after_an_unsplit_commit_leaves_only_the_windows() {
    let r = rig(Some(WINDOW));
    let whole = r
        .indexer
        .parse_files_only(file(&long_fn("zebracrossing")))
        .await
        .expect("parse only");
    assert_eq!(whole.chunks.len(), 1, "the plain parse keeps one chunk");
    let parent_id = whole.chunks[0].id.clone();
    r.indexer
        .commit_parsed_batch(whole, false)
        .await
        .expect("commit unsplit");
    assert_eq!(
        stored_ids(&r.indexer, "src/a.rs").await,
        vec![parent_id.clone()]
    );

    let added = r
        .indexer
        .index_files_batch(&file(&long_fn("zebracrossing")))
        .await
        .expect("batch write");
    assert!(added > 1, "the batch writer split the long function");

    let ids = stored_ids(&r.indexer, "src/a.rs").await;
    assert_eq!(ids.len(), added, "only the windows remain: {ids:?}");
    assert!(!ids.contains(&parent_id), "the parent row is gone: {ids:?}");
}

/// B) A line-shift edit through the batch writer leaves no old-span id.
#[tokio::test]
#[serial_test::parallel]
async fn a_line_shift_through_the_batch_writer_leaves_no_old_span_id() {
    let r = rig(None);
    let before = "fn alpha() {}\nfn beta() {}\n";
    let after = "\n\n\nfn alpha() {}\nfn beta() {}\n";
    r.indexer
        .index_files_batch(&file(before))
        .await
        .expect("first write");
    let old = stored_ids(&r.indexer, "src/a.rs").await;
    assert!(!old.is_empty());

    r.indexer
        .index_files_batch(&file(after))
        .await
        .expect("second write");
    let new = stored_ids(&r.indexer, "src/a.rs").await;
    let fresh = r
        .indexer
        .parse_files_only(file(after))
        .await
        .expect("parse");
    let mut want: Vec<String> = fresh.chunks.into_iter().map(|c| c.id).collect();
    want.sort();
    assert!(
        old.iter().all(|id| !want.contains(id)),
        "precondition: the shift changes every id ({old:?} vs {want:?})"
    );
    assert_eq!(new, want, "no old-span id survives the edit");
}

/// C) A chunk the tokenizer cannot split keeps its parent id across a
/// re-send, and the removal never takes it.
/// Guard: passes before the change too, since the id never changes.
#[tokio::test]
#[serial_test::parallel]
async fn a_chunk_the_tokenizer_cannot_split_keeps_its_parent_id() {
    // A window no wider than the special tokens leaves no room for text, so the
    // plan fails and the chunk stays whole, as in
    // `a_window_that_cannot_be_split_keeps_the_chunk_whole`.
    let r = rig(Some(2));
    let content = long_fn("zebracrossing");
    let parent_id = r
        .indexer
        .parse_files_only(file(&content))
        .await
        .expect("parse")
        .chunks[0]
        .id
        .clone();
    for _ in 0..2 {
        r.indexer
            .index_files_batch(&file(&content))
            .await
            .expect("batch write");
        assert_eq!(
            stored_ids(&r.indexer, "src/a.rs").await,
            vec![parent_id.clone()]
        );
    }
}

/// A windowed indexer rooted at `dir`, under an id no other test uses.
fn rescan_fixture(
    dir: &std::path::Path,
    window: Option<usize>,
) -> (IndexId, Arc<RwLock<CodeIndexer>>, IndexedFiles) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("w12315-rescan-{n}");
    let mut indexer = CodeIndexer::new(&id, dir);
    if let Some(w) = window {
        let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM).with_chunking(w));
        let store: Arc<dyn crate::core::store::VectorStore> =
            Arc::new(UsearchStore::new(DIM).expect("usearch new"));
        indexer = indexer.with_components(embedder, store);
    }
    (
        IndexId::new(&id),
        Arc::new(RwLock::new(indexer)),
        IndexedFiles::new(),
    )
}

/// The rescan records the ids the batch committed, the windows, not the
/// pre-split parse.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_records_the_committed_window_ids() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let (index_id, indexer, tracker) = rescan_fixture(&root, Some(WINDOW));
    std::fs::write(root.join("a.rs"), long_fn("zebracrossing")).expect("write");

    reconcile_after_rescan(&index_id, &root, &root, &indexer, &tracker)
        .await
        .expect("rescan");
    let stored = stored_ids(&*indexer.read().await, "a.rs").await;
    assert!(stored.len() > 1, "the long function split: {stored:?}");
    let mut recorded = tracker
        .take(std::path::Path::new("a.rs"))
        .await
        .expect("recorded");
    recorded.sort();
    assert_eq!(recorded, stored);
}

/// A batch commit that fails after the superseded rows left forgets the file's
/// hash, so the next rescan re-admits the file even when its content reverts
/// to the bytes the old hash named.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_batch_commit_forgets_the_hash_so_the_next_rescan_readmits() {
    use super::super::ingest::batch_write::TEST_FAIL_BATCH_COMMIT;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize");
    let (index_id, indexer, tracker) = rescan_fixture(&root, None);
    let key = std::path::Path::new("a.rs");
    let original = "fn alpha() {}\n";
    std::fs::write(root.join("a.rs"), original).expect("write");
    reconcile_after_rescan(&index_id, &root, &root, &indexer, &tracker)
        .await
        .expect("first rescan");
    let hashes = crate::service::reindex::hash::hashes_for(&index_id);
    assert!(hashes.get(key).is_some(), "the first pass recorded a hash");

    // A line shift: every old id is superseded, then the commit fails.
    std::fs::write(root.join("a.rs"), "\n\nfn alpha() {}\n").expect("edit");
    TEST_FAIL_BATCH_COMMIT
        .lock()
        .expect("seam")
        .push(index_id.0.clone());
    let failed = reconcile_after_rescan(&index_id, &root, &root, &indexer, &tracker).await;
    TEST_FAIL_BATCH_COMMIT
        .lock()
        .expect("seam")
        .retain(|id| *id != index_id.0);
    assert!(
        failed.is_err(),
        "the injected commit failure fails the pass"
    );
    assert!(
        stored_ids(&*indexer.read().await, "a.rs").await.is_empty(),
        "precondition: the old rows left before the commit failed"
    );
    assert!(
        hashes.get(key).is_none(),
        "the failed write forgot the hash"
    );

    // The content reverts to the bytes the old hash named.
    std::fs::write(root.join("a.rs"), original).expect("revert");
    let third = reconcile_after_rescan(&index_id, &root, &root, &indexer, &tracker)
        .await
        .expect("third rescan");
    assert_eq!(third.files_reindexed, 1, "the file is re-admitted");
    assert!(!stored_ids(&*indexer.read().await, "a.rs").await.is_empty());
}
