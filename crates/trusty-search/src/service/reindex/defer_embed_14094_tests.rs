//! #14094: a pass whose vectors were not saved never reports `Ready`.
//!
//! Why: in bench5d the index was unloaded mid-pass, so the durable write was
//! refused. The pass counted its vectors in memory, settled `Ready` and
//! cleared the marker that would have re-armed it.
//! What: the same fixtures as #10294, one wave long. The first case detaches
//! the corpus mid-pass; the second fails every save, then resumes the stage
//! the way the retry ticker does.
//! Test: this file.

use super::*;
use crate::service::embed_missing::{resume_semantic, ResumeAction};
use crate::service::embed_missing_support_tests::{refuse_saves_to, wait_for_stage};

/// Chunks in one wave on every host.
const N: usize = 3;

fn marker_kept(id: &str) -> bool {
    crate::service::persistence::load_index_registry()
        .expect("indexes.toml")
        .into_iter()
        .find(|e| e.id == id)
        .expect("row")
        .deferred_embed_pending
}

/// A corpus detached while the wave embeds: the vectors reach the live store,
/// the checkpoint is refused, and the pass settles `Failed` with its marker.
///
/// Fails before the fix: a refused write read as "nothing to save", so the
/// pass settled `Ready` and cleared the marker.
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_refused_checkpoint_fails_the_pass_and_keeps_the_marker() {
    if !isolate(
        "service::reindex::defer_embed::tests_10294::refused_save_14094::\
         a_refused_checkpoint_fails_the_pass_and_keeps_the_marker",
    ) {
        return;
    }
    let id = "refused-save-14094";
    let tmp = tempfile::tempdir().expect("tempdir");
    let (reached_tx, reached_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let embedder = Arc::new(ParkingEmbedder {
        park_at: 0,
        park: Mutex::new(Some((reached_tx, release_rx))),
        calls: AtomicUsize::new(0),
        answered: Arc::default(),
    });
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let handle = handle_with(id, tmp.path(), embedder, Arc::clone(&store), N).await;
    let pass = tokio::spawn(run_embed_catch_up(
        Arc::clone(&handle),
        Arc::new(ReindexProgress::new()),
    ));
    tokio::time::timeout(Duration::from_secs(20), reached_rx)
        .await
        .expect("the wave must start")
        .expect("the parked call signals");

    // What a park does to a pass that is still running.
    let detached = handle.indexer.write().await.take_corpus_store();
    assert!(detached.is_some(), "premise: a corpus was wired");
    let _ = release_tx.send(());
    tokio::time::timeout(Duration::from_secs(20), pass)
        .await
        .expect("the pass must end")
        .expect("the pass task must not panic");

    assert_eq!(
        store.len().await.expect("len"),
        N,
        "premise: every vector is in memory, so only the save can fail the pass"
    );
    let semantic = handle.stages.read().await.semantic.clone();
    assert_eq!(
        semantic.status,
        StageStatus::Failed,
        "a refused durable write must not settle Ready: {semantic:?}"
    );
    assert!(
        marker_kept(id),
        "the marker must survive to re-arm the pass"
    );
}

/// A pass that failed only on its save has every vector in memory and none on
/// disk. A resume must save them, not settle the stage on the count alone.
///
/// What: every save fails, so the pass ends `Failed`. A resume while saves
/// still fail queues a pass that fails again; once saves work, the next resume
/// writes the snapshot, settles `Ready` and clears the marker.
/// Fails before the fix: the first resume measured zero missing vectors,
/// settled `Ready` and cleared the marker with nothing on disk.
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_resume_never_settles_vectors_that_were_not_saved() {
    if !isolate(
        "service::reindex::defer_embed::tests_10294::refused_save_14094::\
         a_resume_never_settles_vectors_that_were_not_saved",
    ) {
        return;
    }
    let id = "unsaved-resume-14094";
    let tmp = tempfile::tempdir().expect("tempdir");
    let embedder = Arc::new(ParkingEmbedder {
        park_at: usize::MAX,
        park: Mutex::new(None),
        calls: AtomicUsize::new(0),
        answered: Arc::default(),
    });
    let saves = Arc::new(AtomicUsize::new(0));
    let healed = Arc::new(AtomicBool::new(false));
    let store: Arc<dyn VectorStore> = Arc::new(FailingSaveStore {
        inner: UsearchStore::new(DIM).expect("usearch"),
        saves: Arc::clone(&saves),
        healed: Arc::clone(&healed),
    });
    let handle = handle_with(id, tmp.path(), embedder, Arc::clone(&store), N).await;
    run_embed_catch_up(Arc::clone(&handle), Arc::new(ReindexProgress::new())).await;
    wait_for_stage(&handle, StageStatus::Failed).await;
    assert_eq!(
        store.len().await.expect("len"),
        N,
        "premise: no vector is missing from memory"
    );

    let dry = resume_semantic(&handle, true).await.expect("dry run");
    assert_eq!(dry.action, ResumeAction::WouldQueue, "{dry:?}");
    let tried = saves.load(Ordering::SeqCst);
    let resumed = resume_semantic(&handle, false).await.expect("resume");
    assert_eq!(resumed.action, ResumeAction::Queued, "{resumed:?}");
    wait_for_stage(&handle, StageStatus::Failed).await;
    assert!(
        saves.load(Ordering::SeqCst) > tried,
        "a pass with nothing to embed still retries the owed save"
    );
    assert!(marker_kept(id), "still unsaved, so still owed");

    healed.store(true, Ordering::SeqCst);
    let resumed = resume_semantic(&handle, false).await.expect("resume");
    assert_eq!(resumed.action, ResumeAction::Queued, "{resumed:?}");
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(!marker_kept(id), "saved, so nothing is owed");
    let path = StorageLayout::default()
        .file(id, tmp.path(), HNSW_FILE)
        .expect("hnsw path");
    let on_disk = UsearchStore::load_from(&path)
        .await
        .expect("load snapshot")
        .expect("the resumed pass wrote the snapshot");
    assert_eq!(on_disk.len().await.expect("len"), N);

    // Durable now: a later failure of anything else may settle on coverage.
    handle.stages.write().await.semantic.status = StageStatus::Failed;
    let settled = resume_semantic(&handle, false).await.expect("resume");
    assert_eq!(settled.action, ResumeAction::Settled, "{settled:?}");
}

/// `embed_unsaved` stays set until the live snapshot holds the vectors.
///
/// What: the shrink guard (#1717) refuses the first pass's save, because the
/// sidecar claims 4,000 vectors on disk. The second pass saves to staging. The
/// third writes the live snapshot, and only that one clears the flag.
/// Fails when a refused save clears the flag: the store answers `Ok(false)`,
/// not an error (#14269).
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn only_a_live_save_clears_the_unsaved_flag() {
    if !isolate(
        "service::reindex::defer_embed::tests_10294::refused_save_14094::\
         only_a_live_save_clears_the_unsaved_flag",
    ) {
        return;
    }
    let id = "unsaved-flag-14094";
    let tmp = tempfile::tempdir().expect("tempdir");
    let embedder = Arc::new(ParkingEmbedder {
        park_at: usize::MAX,
        park: Mutex::new(None),
        calls: AtomicUsize::new(0),
        answered: Arc::default(),
    });
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let handle = handle_with(id, tmp.path(), embedder, Arc::clone(&store), N).await;
    let path = StorageLayout::default()
        .file(id, tmp.path(), HNSW_FILE)
        .expect("hnsw path");
    let sidecar = refuse_saves_to(&path);
    let pass = || run_embed_catch_up(Arc::clone(&handle), Arc::new(ReindexProgress::new()));

    pass().await;
    assert_eq!(store.len().await.expect("len"), N, "premise: all in memory");
    assert!(!path.exists(), "premise: the guard refused the save");
    assert!(
        handle.indexer.read().await.embed_unsaved(),
        "a refused save cleared embed_unsaved over vectors held only in memory"
    );

    std::fs::remove_file(&sidecar).expect("lift the refusal");
    handle.indexer.read().await.begin_reindex_staging();
    pass().await;
    assert!(!path.exists(), "premise: the save went to staging");
    assert!(
        handle.indexer.read().await.embed_unsaved(),
        "a staging save cleared embed_unsaved"
    );

    handle.indexer.read().await.end_reindex_staging();
    pass().await;
    assert!(path.is_file(), "premise: the live snapshot was written");
    assert!(
        !handle.indexer.read().await.embed_unsaved(),
        "a live save must clear embed_unsaved"
    );
}

/// A pass whose final live save is refused ends `Failed` with its marker set,
/// so a restart embeds again. Once the save works, a resume settles it.
///
/// What: the marker starts unset, as for a gap backfill, so the pass must
/// write it.
/// Fails before the fix: the refusal read as a save, so the pass settled
/// `Ready` with no marker.
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_refused_final_save_fails_the_pass_and_keeps_the_marker() {
    if !isolate(
        "service::reindex::defer_embed::tests_10294::refused_save_14094::\
         a_refused_final_save_fails_the_pass_and_keeps_the_marker",
    ) {
        return;
    }
    let id = "refused-final-14094";
    let tmp = tempfile::tempdir().expect("tempdir");
    let embedder = Arc::new(ParkingEmbedder {
        park_at: usize::MAX,
        park: Mutex::new(None),
        calls: AtomicUsize::new(0),
        answered: Arc::default(),
    });
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let handle = handle_with(id, tmp.path(), embedder, Arc::clone(&store), N).await;
    crate::service::boot_markers::persist_deferred_embed_pending(id, false);
    let path = StorageLayout::default()
        .file(id, tmp.path(), HNSW_FILE)
        .expect("hnsw path");
    let sidecar = refuse_saves_to(&path);

    run_embed_catch_up(Arc::clone(&handle), Arc::new(ReindexProgress::new())).await;
    assert_eq!(store.len().await.expect("len"), N, "premise: all in memory");
    let semantic = handle.stages.read().await.semantic.clone();
    assert_eq!(
        semantic.status,
        StageStatus::Failed,
        "a refused final save must not settle Ready: {semantic:?}"
    );
    assert!(marker_kept(id), "the marker must be set to embed again");

    std::fs::remove_file(&sidecar).expect("lift the refusal");
    let resumed = resume_semantic(&handle, false).await.expect("resume");
    assert_eq!(resumed.action, ResumeAction::Queued, "{resumed:?}");
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(path.is_file(), "the resumed pass wrote the snapshot");
    assert!(!marker_kept(id), "saved, so nothing is owed");
}

/// A pass that embeds nothing but repairs the graph (#14095) owes a save.
///
/// Why: the repair is only in memory when the save fails. `embed_unsaved` was
/// set by a commit alone, so this pass left it clear, and the next resume
/// settled `Ready` and cleared the marker with nothing on disk.
/// What: the store holds every vector and an open build, and every save fails.
/// A resume must queue the save again and keep the marker; once saves work,
/// the next one writes the repaired graph and settles `Ready`.
/// Test: this IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_resume_never_settles_a_repaired_graph_that_was_not_saved() {
    if !isolate(
        "service::reindex::defer_embed::tests_10294::refused_save_14094::\
         a_resume_never_settles_a_repaired_graph_that_was_not_saved",
    ) {
        return;
    }
    let id = "unsaved-repair-14094";
    let tmp = tempfile::tempdir().expect("tempdir");
    let embedder = Arc::new(ParkingEmbedder {
        park_at: usize::MAX,
        park: Mutex::new(None),
        calls: AtomicUsize::new(0),
        answered: Arc::default(),
    });
    let healed = Arc::new(AtomicBool::new(false));
    let store = Arc::new(FailingSaveStore {
        inner: UsearchStore::new(DIM).expect("usearch"),
        saves: Arc::default(),
        healed: Arc::clone(&healed),
    });
    let dyn_embedder: Arc<dyn Embedder> = embedder.clone();
    let dyn_store: Arc<dyn VectorStore> = store.clone();
    let handle = handle_with(id, tmp.path(), dyn_embedder, dyn_store, N).await;
    let vectors: Vec<(String, Vec<f32>)> = (0..N)
        .map(|n| (chunk(n).id, (0..DIM).map(|d| (n + d + 1) as f32).collect()))
        .collect();
    store.upsert_batch(&vectors).await.expect("seed vectors");
    assert_eq!(
        store.inner.graph_heal_epoch(),
        0,
        "premise: a repair is due"
    );

    run_embed_catch_up(Arc::clone(&handle), Arc::new(ReindexProgress::new())).await;
    wait_for_stage(&handle, StageStatus::Failed).await;
    assert_eq!(
        embedder.calls.load(Ordering::SeqCst),
        0,
        "premise: the pass had nothing to embed"
    );
    assert_eq!(
        store.inner.graph_heal_epoch(),
        1,
        "premise: the pass repaired the graph"
    );

    let resumed = resume_semantic(&handle, false).await.expect("resume");
    let kept = marker_kept(id);
    assert_eq!(
        resumed.action,
        ResumeAction::Queued,
        "the repaired graph is not saved, so a resume must not settle it \
         (marker kept: {kept}): {resumed:?}"
    );
    wait_for_stage(&handle, StageStatus::Failed).await;
    assert!(marker_kept(id), "still unsaved, so still owed");

    healed.store(true, Ordering::SeqCst);
    let resumed = resume_semantic(&handle, false).await.expect("resume");
    assert_eq!(resumed.action, ResumeAction::Queued, "{resumed:?}");
    wait_for_stage(&handle, StageStatus::Ready).await;
    assert!(!marker_kept(id), "saved, so nothing is owed");
    let path = StorageLayout::default()
        .file(id, tmp.path(), HNSW_FILE)
        .expect("hnsw path");
    let on_disk = UsearchStore::load_from(&path)
        .await
        .expect("load snapshot")
        .expect("the resumed pass wrote the snapshot");
    assert_eq!(on_disk.len().await.expect("len"), N);
    assert_eq!(on_disk.graph_heal_epoch(), 1, "the repair is on disk");
}
