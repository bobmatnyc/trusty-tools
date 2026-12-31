//! #14284: a file deleted while the daemon was down leaves the index at the
//! first rescan after the restart, and a file not proven deleted never does.
//!
//! Why: the rescan's sweep and the watcher's delete acted only on files this
//! process had tracked, and the tracker is empty after a restart.
//! What: the production rescan, delete handler and watch loop over a real redb
//! corpus. A restart drops the in-process state and loads a new indexer.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14284_tests`.

use super::watch_rescan_14269_tests::{row, Fx, A, A_EDITED, B};
use super::watch_rescan_14269_vectors_tests::{
    after_a_kill, only_id, vector_fixture, RecordingEmbedder,
};
use super::*;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::core::indexer::SearchQuery;
use crate::core::store::VectorStore;
use crate::core::symbol_graph::SymbolGraph;
use crate::service::reindex::hash::hashes_for;
use crate::service::storage_layout::StorageLayout;
use crate::service::watch_loop::{handle_removed, spawn_watch_loop};
use crate::service::watch_test_support::{await_watch_condition_within, start_until_ready};

/// `a.rs` and `b.rs` indexed by one pass, with an entity row for `a.rs`.
async fn two_files() -> Fx {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("b.rs", B);
    fx.rescan().await.expect("first pass");
    plant_entities(&fx, "a.rs");
    fx
}

/// An entity row for `file`, whatever the extractor found in it.
fn plant_entities(fx: &Fx, file: &str) {
    fx.corpus
        .upsert_entities(&[(file.to_string(), Vec::new())])
        .expect("entity row");
}

/// [`Fx::restart`] for a [`vector_fixture`]: the vectors come from the snapshot.
async fn restart_with_vectors(
    fx: &mut Fx,
    embedder: &Arc<RecordingEmbedder>,
) -> Arc<dyn VectorStore> {
    let store: Arc<dyn VectorStore> = Arc::new(after_a_kill(fx).await);
    hashes_for(&fx.id).clear();
    let mut fresh = CodeIndexer::new(&fx.id.0, &fx.root)
        .with_components(embedder.clone(), store.clone())
        .with_storage_layout(StorageLayout::Colocated);
    fresh.set_corpus_store(fx.corpus.clone());
    fresh.load_chunks_from_redb().await.expect("load chunks");
    fx.indexer = Arc::new(RwLock::new(fresh));
    fx.tracker = IndexedFiles::new();
    store
}

/// Whether a search for `text` returns a chunk of `file`.
async fn finds(fx: &Fx, text: &str, file: &str) -> bool {
    let query = SearchQuery {
        text: text.to_string(),
        top_k: 5,
        expand_graph: false,
        ..Default::default()
    };
    let hits = fx.indexer.read().await.search(&query).await;
    // A hit names its file by absolute path (#402).
    let tail = format!("/{file}");
    hits.expect("search")
        .iter()
        .any(|h| h.file.ends_with(&tail))
}

/// Require that no store of the index holds `file`.
async fn assert_gone(fx: &Fx, file: &str, when: &str) {
    let idx = fx.indexer.read().await;
    let ids = idx.chunk_ids_for_file(file).await;
    assert!(ids.is_empty(), "{when}: {file} keeps chunks {ids:?}");
    assert_eq!(fx.durable_text(file), "", "{when}: {file} keeps rows");
    let hashes = fx.saved();
    assert!(
        hashes.iter().all(|(f, _)| f != file),
        "{when}: {file} keeps a hash: {hashes:?}"
    );
    let entities = fx.corpus.load_all_entities().expect("entity rows");
    assert!(
        entities.iter().all(|(f, _)| f != file),
        "{when}: {file} keeps an entity row"
    );
    let durable = SymbolGraph::load_from_corpus(&fx.corpus).expect("stored graph");
    let mut nodes = idx.symbol_graph().await.all_nodes();
    nodes.extend(durable.map(|g| g.all_nodes()).unwrap_or_default());
    assert!(
        nodes.iter().all(|(_, _, f)| f != file),
        "{when}: {file} keeps graph nodes: {nodes:?}"
    );
}

/// Stored rows, each a file and its chunk id or hash.
type Rows = Vec<(String, String)>;

/// Every durable `(file, chunk id)` row and `(file, hash)` row, sorted.
fn stored(fx: &Fx) -> (Rows, Rows) {
    let chunks = fx.corpus.load_all_chunks().expect("chunk rows");
    let mut rows: Rows = chunks.into_iter().map(|c| (c.file, c.id)).collect();
    rows.sort();
    (rows, fx.saved())
}

/// Rescan and require that the pass removed nothing and asks for a retry.
async fn assert_keeps_all_and_retries(fx: &Fx, why: &str) {
    let before = stored(fx);
    assert!(!before.0.is_empty(), "{why}: precondition");
    let pass = fx.rescan().await.expect("pass");
    assert_eq!(stored(fx), before, "{why}: rows left: {pass:?}");
    assert_eq!(pass.files_removed, 0, "{why}: {pass:?}");
    assert_eq!(
        rescan_follow_up(Ok(&pass), 0),
        RescanFollowUp::Retry { attempt: 1 },
        "{why}: the pass must be retried: {pass:?}"
    );
}

async fn remove_live(fx: &Fx, path: &Path) {
    handle_removed(path, &fx.id, &fx.root, &fx.root, &fx.indexer, &fx.tracker).await;
}

/// Why: the defect. Red before the fix: the pass removes nothing.
/// Test: this test.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn an_offline_delete_leaves_nothing_after_one_restart_or_two() {
    let (mut fx, embedder, _store) = vector_fixture().await;
    plant_entities(&fx, "a.rs");
    let vector = only_id(&fx, "a.rs").await;
    assert!(finds(&fx, "alpha", "a.rs").await, "precondition");

    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    let store = restart_with_vectors(&mut fx, &embedder).await;
    assert!(
        store.contains(&vector).await,
        "precondition: the old vector"
    );
    let pass = fx.rescan().await.expect("first pass after the restart");
    assert_gone(&fx, "a.rs", "after the first pass").await;
    assert_eq!(pass.files_removed, 1, "{pass:?}");
    assert!(pass.is_complete(), "{pass:?}");
    assert!(!store.contains(&vector).await, "the vector stays");
    assert!(!finds(&fx, "alpha", "a.rs").await, "a search hit stays");
    assert!(finds(&fx, "beta", "b.rs").await, "control: b.rs is found");

    restart_with_vectors(&mut fx, &embedder).await;
    assert_gone(&fx, "a.rs", "after the second restart").await;
    assert!(!finds(&fx, "alpha", "a.rs").await, "the hit came back");
    let again = fx.rescan().await.expect("pass after the second restart");
    assert_eq!(again.files_removed, 0, "{again:?}");
    assert_gone(&fx, "a.rs", "after the second restart's pass").await;
    assert_eq!(fx.saved(), vec![row("b.rs", B)]);
}

/// Why: a whole folder deleted offline has no parent left to list, and a file
/// with no chunks holds only a hash row. SPEC-OKF-01 §5.6 D1: a removal no
/// caller asked for raises the index generation. Red before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_offline_delete_of_a_folder_is_swept_and_raises_the_generation() {
    let mut fx = two_files().await;
    std::fs::create_dir_all(fx.root.join("src/deep")).expect("mkdir");
    fx.write("src/deep/x.rs", "fn deep() {}\n");
    fx.write("src/deep/empty.rs", "");
    fx.rescan().await.expect("second pass");
    assert_eq!(fx.saved().len(), 4, "precondition");
    let before = crate::service::index_identity::current(&fx.id.0).expect("identity");

    std::fs::remove_dir_all(fx.root.join("src")).expect("delete src");
    fx.restart().await;
    let pass = fx.rescan().await.expect("pass after the restart");
    assert_gone(&fx, "src/deep/x.rs", "after the pass").await;
    assert_gone(&fx, "src/deep/empty.rs", "after the pass").await;
    assert_eq!(pass.files_removed, 2, "{pass:?}");
    assert_eq!(fx.saved(), vec![row("a.rs", A), row("b.rs", B)]);
    let after = crate::service::index_identity::current(&fx.id.0).expect("identity");
    assert_ne!(after, before, "the generation did not change");
}

/// Why: a live delete can arrive before the first pass has tracked the file.
/// Red before the fix: the delete finds no tracker entry and returns.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_of_an_untracked_file_removes_it() {
    let mut fx = two_files().await;
    fx.restart().await;
    let path = fx.root.join("a.rs");
    // Still on disk: an untracked file is removed only when proven deleted.
    remove_live(&fx, &path).await;
    assert!(fx.durable_text("a.rs").contains("{ 1 }"), "on disk, kept");

    std::fs::remove_file(&path).expect("delete a.rs");
    remove_live(&fx, &path).await;
    assert_gone(&fx, "a.rs", "after the live delete").await;
    fx.restart().await;
    assert_gone(&fx, "a.rs", "after a restart").await;
    assert!(fx.durable_text("b.rs").contains("beta"), "b.rs stays");
}

/// Why: a start whose OS watch asks for no rescan left the offline delete in
/// place: every start off FSEvents, and a root with no watchable folder on it.
/// What: a root holding files only; nothing changes on disk after the start.
/// Red before the fix on every host.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_watch_start_applies_an_offline_delete_on_every_backend() {
    let mut fx = two_files().await;
    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    fx.restart().await;
    let _task = start_until_ready("watch loop", || {
        spawn_watch_loop(
            &fx.root,
            fx.id.clone(),
            Arc::clone(&fx.indexer),
            fx.tracker.clone(),
            Arc::new(crate::core::file_events::FileEventFeed::new()),
        )
    });
    let indexer = Arc::clone(&fx.indexer);
    let swept = await_watch_condition_within(
        Duration::from_secs(15),
        |_| {},
        move || {
            let indexer = Arc::clone(&indexer);
            async move {
                let idx = indexer.read().await;
                idx.chunk_ids_for_file("a.rs").await.is_empty()
            }
        },
    )
    .await;
    assert!(swept, "the start applied no offline delete");
    assert!(fx.durable_text("b.rs").contains("beta"), "b.rs stays");
}

/// Why: the control. An edit made while the daemon was down is found and an
/// unchanged file is not embedded again. Green before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_restart_finds_the_edit_and_embeds_no_unchanged_file() {
    let (mut fx, embedder, _store) = vector_fixture().await;
    fx.write("a.rs", A_EDITED);
    restart_with_vectors(&mut fx, &embedder).await;
    let pass = fx.rescan().await.expect("pass after the restart");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert_eq!(pass.files_unchanged, 1, "{pass:?}");
    assert!(fx.durable_text("a.rs").contains("{ 2 }"));
    assert!(finds(&fx, "alpha", "a.rs").await);

    restart_with_vectors(&mut fx, &embedder).await;
    embedder.calls.store(0, Ordering::SeqCst);
    let idle = fx.rescan().await.expect("pass over an unchanged tree");
    assert_eq!(idle.files_unchanged, 2, "{idle:?}");
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 0, "embedded again");
}

/// Why: an unmounted volume must never empty an index. Red before the fix:
/// tracked files are swept, and with none tracked no retry is asked for.
/// What: a whole index whose root is gone, with a full and with an empty
/// tracker; when the root is back, the pass is complete and removes nothing.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_absent_root_removes_nothing_and_is_retried() {
    for tracked in [true, false] {
        let mut fx = two_files().await;
        if !tracked {
            fx.restart().await;
        }
        let away = fx.root.with_file_name("unmounted");
        std::fs::rename(&fx.root, &away).expect("unmount");
        assert_keeps_all_and_retries(&fx, &format!("root absent, tracked={tracked}")).await;

        std::fs::rename(&away, &fx.root).expect("mount again");
        let back = fx.rescan().await.expect("pass over the returned root");
        assert_eq!(back.files_unchanged, 2, "{back:?}");
        assert_eq!(back.files_removed, 0, "{back:?}");
        assert!(back.is_complete(), "{back:?}");
    }
}

/// Why: an unmount can leave an empty directory at the mount point, which
/// looks like a root whose every file was deleted. The daemon's own
/// `.trusty-search` folder there changes nothing. Red before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_empty_mount_point_removes_nothing_and_is_retried() {
    for tracked in [true, false] {
        let mut fx = two_files().await;
        if !tracked {
            fx.restart().await;
        }
        std::fs::rename(&fx.root, fx.root.with_file_name("unmounted")).expect("unmount");
        std::fs::create_dir_all(fx.root.join(".trusty-search")).expect("bare mount point");
        assert_keeps_all_and_retries(&fx, &format!("empty root, tracked={tracked}")).await;
        if !tracked {
            remove_live(&fx, &fx.root.join("a.rs")).await;
            assert!(!fx.durable_text("a.rs").is_empty(), "the live delete too");
        }
    }
}

/// Why: a live delete event whose root is gone is an unmount, not a deletion.
/// What: tracked files, the production `Removed` step for both, one rescan
/// armed for them. Added with the fix: it calls the new step.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_of_an_unproven_file_defers_to_a_rescan() {
    let fx = two_files().await;
    std::fs::rename(&fx.root, fx.root.with_file_name("unmounted")).expect("unmount");
    let before = stored(&fx);
    // The armed timer then fires as soon as the test waits for it.
    tokio::time::pause();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let gate = RescanGate::new(tx);
    let watched = WatchedRoot::from_pair(&fx.root, &fx.root);
    for file in ["a.rs", "b.rs"] {
        crate::service::index_admission::apply_removed(
            &fx.id,
            &fx.root.join(file),
            &watched,
            &fx.indexer,
            &fx.tracker,
            &gate,
        )
        .await;
    }
    assert_eq!(stored(&fx), before, "an unproven delete removed rows");
    assert_eq!(rx.recv().await, Some(WatchEvent::Rescan));
    assert!(rx.try_recv().is_err(), "one rescan covers both");
}

/// Why: a folder the daemon may not read says nothing about its files. Mode
/// `000` refuses the stat; `300` answers `NotFound` but refuses the listing,
/// which is how a macOS privacy denial shows. Red before the fix. #14513:
/// the pass owes no retry; the folder is listed until it opens.
/// What: skipped for a user who bypasses permissions (root), whose reads
/// succeed; the link-loop test below covers an unproven answer there.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn an_unreadable_parent_folder_removes_nothing_and_ends_the_retries() {
    use std::os::unix::fs::PermissionsExt;
    let set = |dir: &Path, mode: u32| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    for mode in [0o000, 0o300] {
        let fx = two_files().await;
        let dir = fx.root.join("src");
        std::fs::create_dir(&dir).expect("mkdir");
        fx.write("src/x.rs", "fn x() {}\n");
        fx.rescan().await.expect("second pass");
        std::fs::remove_file(dir.join("x.rs")).expect("delete x.rs");
        set(&dir, mode);
        if std::fs::read_dir(&dir).is_ok() {
            eprintln!("skipped: this user bypasses directory permissions");
            return;
        }
        let before = stored(&fx);
        let pass = fx.rescan().await.expect("pass");
        set(&dir, 0o755);
        assert_eq!(stored(&fx), before, "mode {mode:o}: rows left: {pass:?}");
        assert_eq!(pass.files_removed, 0, "mode {mode:o}: {pass:?}");
        assert!(
            pass.is_complete(),
            "assertion: mode {mode:o}: a retry: {pass:?}"
        );
        assert_eq!(pass.files_unreadable, 1, "mode {mode:o}: {pass:?}");
        assert_eq!(fx.tracker.unreadable().count(), 1, "mode {mode:o}");

        let readable = fx.rescan().await.expect("pass over the readable folder");
        assert_eq!(readable.files_removed, 1, "mode {mode:o}: {readable:?}");
        assert_eq!(fx.tracker.unreadable().count(), 0, "mode {mode:o}");
    }
}

/// Why: a stat that fails with anything but `NotFound` proves nothing. Red
/// before the fix: `exists()` answers false for every error.
/// What: the folder becomes a link to itself, so the stat fails with `ELOOP`
/// for every user, root included.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_stat_error_other_than_not_found_removes_nothing_and_is_retried() {
    let fx = two_files().await;
    let dir = fx.root.join("src");
    std::fs::create_dir(&dir).expect("mkdir");
    fx.write("src/x.rs", "fn x() {}\n");
    fx.rescan().await.expect("second pass");
    std::fs::remove_dir_all(&dir).expect("remove src");
    std::os::unix::fs::symlink("src", &dir).expect("link loop");
    let kind = std::fs::symlink_metadata(dir.join("x.rs")).map_err(|e| e.kind());
    assert_ne!(
        kind.expect_err("the stat fails"),
        std::io::ErrorKind::NotFound,
        "precondition"
    );
    assert_keeps_all_and_retries(&fx, "stat error").await;
}

/// Why: a stored file the walk does not reach is not thereby deleted: one on
/// disk in a skipped folder, and one keyed to a root the index does not have.
/// Green before the fix, which never looked at an untracked file.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_untracked_file_outside_the_walk_is_kept() {
    let mut fx = two_files().await;
    std::fs::create_dir(fx.root.join("node_modules")).expect("mkdir");
    let others = ["node_modules/kept.rs", "@root9/kept.rs"];
    fx.write(others[0], "fn kept() {}\n");
    for file in others {
        let idx = fx.indexer.read().await;
        idx.index_file(file, "fn kept() {}\n").await.expect("push");
    }
    fx.restart().await;
    let pass = fx.rescan().await.expect("pass after the restart");
    assert_eq!(pass.files_removed, 0, "{pass:?}");
    assert!(pass.is_complete(), "{pass:?}");
    for file in others {
        assert!(fx.durable_text(file).contains("kept"), "{file} was removed");
    }
}

/// Run the watch loop's `Removed` step for `file` and require the rescan it
/// must arm when the removal fails.
async fn assert_failed_delete_arms_a_rescan(fx: &Fx, file: &str) {
    // The armed timer fires as soon as the test waits for it.
    tokio::time::pause();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let gate = RescanGate::new(tx);
    crate::service::index_admission::apply_removed(
        &fx.id,
        &fx.root.join(file),
        &WatchedRoot::from_pair(&fx.root, &fx.root),
        &fx.indexer,
        &fx.tracker,
        &gate,
    )
    .await;
    let armed = tokio::time::timeout(Duration::from_secs(60), rx.recv()).await;
    tokio::time::resume();
    assert_eq!(armed.ok().flatten(), Some(WatchEvent::Rescan), "no retry");
}

/// Why: a live delete redb refuses was only logged, so the file stayed until
/// some later rescan. Red before the fix round.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_whose_purge_fails_is_retried_by_a_rescan() {
    use crate::core::indexer::TEST_FAIL_CHUNK_DELETE;
    let fx = two_files().await;
    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    TEST_FAIL_CHUNK_DELETE
        .lock()
        .expect("seam")
        .push(fx.id.0.clone());
    let before = stored(&fx);
    assert_failed_delete_arms_a_rescan(&fx, "a.rs").await;
    assert_eq!(stored(&fx), before, "a refused delete changed rows");

    TEST_FAIL_CHUNK_DELETE
        .lock()
        .expect("seam")
        .retain(|id| *id != fx.id.0);
    let pass = fx.rescan().await.expect("the armed pass");
    assert_eq!(pass.files_removed, 1, "{pass:?}");
    assert_gone(&fx, "a.rs", "after the armed pass").await;
}

/// Why: an untracked file's delete reads the store first, and a failed read
/// was only logged. Red before the fix round.
/// What: a chunk row of the file that cannot be decoded fails the read.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_whose_store_read_fails_is_retried_by_a_rescan() {
    let mut fx = two_files().await;
    fx.restart().await;
    crate::core::corpus::test_support::write_unloadable_chunk_row(&fx.corpus, "a.rs:9:9")
        .expect("bad row");
    std::fs::remove_file(fx.root.join("a.rs")).expect("delete a.rs");
    assert_failed_delete_arms_a_rescan(&fx, "a.rs").await;
    assert!(!fx.durable_text("a.rs").is_empty(), "rows left unread");
}

/// Why: each failed pass started one more timer, and each timer's pass started
/// the next, so an unplugged root gained one endless chain per OS rescan. Red
/// before the fix round: three timers fire.
/// What: the loop's own steps for three failed passes, on a paused clock.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn repeated_failed_rescans_leave_exactly_one_retry_timer() {
    let fx = two_files().await;
    std::fs::rename(&fx.root, fx.root.with_file_name("unmounted")).expect("unmount");
    let pass = fx.rescan().await.expect("pass");
    tokio::time::pause();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let gate = RescanGate::new(tx);
    for failures in 0..3 {
        gate.disarm();
        let RescanFollowUp::Retry { attempt } = rescan_follow_up(Ok(&pass), failures) else {
            panic!("an absent root must be retried: {pass:?}");
        };
        gate.arm_retry(attempt);
    }
    assert!(!gate.request(), "a deferred event must join the timer");
    tokio::time::sleep(Duration::from_secs(600)).await;
    let mut fired = 0;
    while rx.try_recv().is_ok() {
        fired += 1;
    }
    assert_eq!(fired, 1, "retry timers left by three failed passes");
}

/// Why: a delete of a file the index does not hold changes nothing, but it
/// counted as a live write, and that stops a running incremental reindex.
/// Red before the fix round.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_live_delete_of_an_unknown_file_does_not_stop_a_reindex() {
    let mut fx = two_files().await;
    fx.restart().await;
    let before = fx.indexer.read().await.live_writes_finished();
    remove_live(&fx, &fx.root.join("target/never_indexed.rs")).await;
    let idx = fx.indexer.read().await;
    assert_eq!(idx.live_writes_finished(), before, "counted as a write");
    let staging = fx.root.with_file_name("staging.redb");
    crate::service::index_identity::mark_before_swap(&idx, &staging, before, false)
        .expect("the running reindex goes on to its swap");
}

/// Why: a stat under a parent that is now a regular file fails with
/// `NotADirectory`, and no file can exist there, so it is a deletion (owner
/// ruling). Red before the fix round: kept and retried for good.
/// What: once through the rescan, once through the live step.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_folder_replaced_by_a_file_proves_its_files_deleted() {
    for live in [false, true] {
        let fx = two_files().await;
        let dir = fx.root.join("src");
        std::fs::create_dir(&dir).expect("mkdir");
        fx.write("src/x.rs", "fn x() {}\n");
        fx.rescan().await.expect("second pass");
        std::fs::remove_dir_all(&dir).expect("remove src");
        std::fs::write(&dir, "a file now\n").expect("write src");
        if live {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
            crate::service::index_admission::apply_removed(
                &fx.id,
                &dir.join("x.rs"),
                &WatchedRoot::from_pair(&fx.root, &fx.root),
                &fx.indexer,
                &fx.tracker,
                &RescanGate::new(tx),
            )
            .await;
        } else {
            let pass = fx.rescan().await.expect("pass");
            assert_eq!(pass.files_removed, 1, "{pass:?}");
            assert!(pass.is_complete(), "{pass:?}");
        }
        assert_gone(&fx, "src/x.rs", &format!("live={live}")).await;
        assert!(fx.durable_text("a.rs").contains("{ 1 }"), "a.rs stays");
    }
}

/// Why: the accepted behaviour (owner ruling). A client can push content for a
/// path with no file on disk; nothing tells it from an offline delete, so the
/// first pass after a restart removes it, as a reindex does. The generation
/// tells the client. Green before the fix round.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_pushed_file_with_no_file_on_disk_is_removed_after_a_restart() {
    const PUSHED: &str = "pushed/note.rs";
    let mut fx = two_files().await;
    fx.indexer
        .read()
        .await
        .index_file(PUSHED, "fn pushed() {}\n")
        .await
        .expect("push");
    assert!(fx.durable_text(PUSHED).contains("pushed"), "precondition");
    let before = crate::service::index_identity::current(&fx.id.0).expect("identity");

    fx.restart().await;
    let pass = fx.rescan().await.expect("pass after the restart");
    assert_eq!(pass.files_removed, 1, "{pass:?}");
    assert_gone(&fx, PUSHED, "after the restart").await;
    let after = crate::service::index_identity::current(&fx.id.0).expect("identity");
    assert_ne!(after, before, "the generation did not change");
}

/// Why: the loops of a two-root index each had a timer. One is enough, because
/// every pass covers every root, and it must outlive the loop that armed it.
/// What: two gates on one index; both arm, the first loop stops, and the one
/// retry reaches the second. Added with the fix: it calls `for_index`.
/// Test: this test.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn one_retry_timer_serves_every_root_watch_of_an_index() {
    let files = IndexedFiles::new();
    let (tx_a, rx_a) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let (tx_b, mut rx_b) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let a = RescanGate::for_index(tx_a, &files);
    let b = RescanGate::for_index(tx_b, &files.clone());
    b.arm_retry(1);
    a.arm_retry(1);
    assert!(!b.request(), "the other loop's timer covers this one");
    drop((a, rx_a));
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(rx_b.try_recv().ok(), Some(WatchEvent::Rescan));
    assert!(rx_b.try_recv().is_err(), "a second timer fired");

    assert!(!b.request(), "the queued rescan is still outstanding");
    b.disarm();
    assert!(b.request(), "a new cause arms again");

    let (tx_c, rx_c) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let c = RescanGate::for_index(tx_c, &files);
    c.disarm();
    drop((c, rx_c));
    tokio::time::sleep(Duration::from_secs(600)).await;
    let handed = rx_b.try_recv().ok();
    assert_eq!(handed, Some(WatchEvent::Rescan), "a loop stopped mid-pass");
}

/// Why: every query starts a failed root again, and each failed start armed a
/// rescan of every root on the healthy loop. Red before the repair.
/// What: one live loop's gate on the index, then a start that fails because
/// its root is missing. `request` answers `true` only with nothing armed.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_root_start_leaves_no_rescan_outstanding() {
    let fx = two_files().await;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let healthy = RescanGate::for_index(tx, &fx.tracker);
    let started = spawn_watch_loop(
        &fx.root.with_file_name("not-mounted"),
        fx.id.clone(),
        Arc::clone(&fx.indexer),
        fx.tracker.clone(),
        Arc::new(crate::core::file_events::FileEventFeed::new()),
    );
    assert!(started.is_err(), "a missing root must fail to start");
    assert!(healthy.request(), "the failed start armed a rescan");
}

/// The pass the watch loop runs for a `Rescan`, on `fx`'s one root.
async fn registered_pass(fx: &Fx) -> Result<RescanStats, RescanError> {
    let roots = [WatchedRoot::from_pair(&fx.root, &fx.root)];
    reconcile_registered(&fx.id, &roots, &fx.indexer, &fx.tracker, None).await
}

/// Why: a pass beside a reindex writes to the live corpus during the carryover
/// copy, and that stops the reindex. Red before the repair: the pass writes.
/// What: the test holds the index's permit, as a reindex does. The pass must
/// change nothing and stay owed; with the permit free it applies the edit.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescan_yields_to_a_running_reindex_and_stays_owed() {
    let fx = two_files().await;
    fx.write("a.rs", A_EDITED);
    let permit = crate::service::reindex::index_semaphore(&fx.id)
        .try_acquire_owned()
        .expect("the permit is free");
    let pass = registered_pass(&fx).await;
    assert!(fx.durable_text("a.rs").contains("{ 1 }"), "wrote: {pass:?}");
    assert_eq!(
        rescan_follow_up(pass.as_ref(), 0),
        RescanFollowUp::Retry { attempt: 1 },
        "the pass must stay owed: {pass:?}"
    );

    drop(permit);
    let pass = registered_pass(&fx).await.expect("the owed pass");
    assert_eq!(pass.files_reindexed, 1, "{pass:?}");
    assert!(fx.durable_text("a.rs").contains("{ 2 }"));
}

/// Why: the other order. A reindex requested while a pass runs must wait for
/// it. Red before the repair: the running pass holds no permit.
/// What: the teardown lock parks the pass after it has started; the permit a
/// reindex takes first must then be held, and free once the pass is done.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_reindex_waits_for_a_running_rescan() {
    use crate::core::corpus::test_support::real_wait_until;
    use crate::service::reindex::{acquire_index_teardown_write, index_task_in_flight};
    let fx = two_files().await;
    fx.write("a.rs", A_EDITED);
    let parked = acquire_index_teardown_write(&fx.id).await;
    let mut pass = Box::pin(registered_pass(&fx));
    tokio::select! {
        done = &mut pass => panic!("the pass ran past the teardown lock: {done:?}"),
        held = real_wait_until(Duration::from_secs(5), || {
            std::future::ready(index_task_in_flight(&fx.id))
        }) => assert!(held, "a running pass does not hold the index's permit"),
    }
    drop(parked);
    let done = pass.await.expect("pass");
    assert_eq!(done.files_reindexed, 1, "{done:?}");
    assert!(!index_task_in_flight(&fx.id), "the permit was not released");
}

/// Why: a listing that stalls on a cloud or network folder kept the index's
/// permit, so a reindex of the index waited in a slot every index shares. Red
/// before the repair: the stuck pass holds the permit.
/// What: the walker reads a `.gitignore` that is a named pipe. The pipe opens
/// for writing only once the walker reads it, and the walker stays there until
/// the writer closes. Meanwhile the permit is free and no row has changed;
/// afterwards the pass applies the edit and the delete.
/// Test: this test.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_stalled_listing_holds_no_permit_and_changes_no_row() {
    use crate::core::corpus::test_support::real_wait_until;
    use crate::service::reindex::index_task_in_flight;
    use std::os::unix::fs::OpenOptionsExt;

    let fx = two_files().await;
    fx.write("a.rs", A_EDITED);
    std::fs::remove_file(fx.root.join("b.rs")).expect("delete b.rs");
    let before_b = fx.durable_text("b.rs");
    std::fs::create_dir(fx.root.join("stuck")).expect("mkdir");
    let pipe = fx.root.join("stuck/.gitignore");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo");

    let roots = [WatchedRoot::from_pair(&fx.root, &fx.root)];
    let (id, indexer, tracker) = (fx.id.clone(), Arc::clone(&fx.indexer), fx.tracker.clone());
    let pass =
        tokio::spawn(
            async move { reconcile_registered(&id, &roots, &indexer, &tracker, None).await },
        );
    let mut writer = None;
    let stuck = real_wait_until(Duration::from_secs(10), || {
        let mut open = std::fs::OpenOptions::new();
        open.write(true).custom_flags(nix::libc::O_NONBLOCK);
        writer = open.open(&pipe).ok();
        std::future::ready(writer.is_some())
    })
    .await;
    let held = index_task_in_flight(&fx.id);
    let (row_a, row_b) = (fx.durable_text("a.rs"), fx.durable_text("b.rs"));
    // Released before any assertion: a stuck walk would hang a failed test.
    std::fs::remove_file(&pipe).expect("remove the pipe");
    drop(writer);
    let done = pass.await.expect("join").expect("the released pass");

    assert!(stuck, "the walk never read the pipe");
    assert!(!held, "a stuck listing holds the index's permit");
    assert!(row_a.contains("{ 1 }"), "a.rs changed: {row_a}");
    assert!(!row_b.is_empty() && row_b == before_b, "b.rs changed");
    assert_eq!(
        (done.files_reindexed, done.files_removed),
        (1, 1),
        "{done:?}"
    );
    assert!(fx.durable_text("a.rs").contains("{ 2 }"));
    assert_gone(&fx, "b.rs", "after the listing was released").await;
}

/// Why: on a new index the start rescan ran beside the first reindex and
/// stopped it. With no stored rows there is no offline delete to apply. Red
/// before the repair on every host: the root holds files only, so the watch
/// loop asks for the rescan itself.
/// What: waits for the loop to apply a live save. A start rescan is queued
/// before any save, so its feed row would come first.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_watch_start_on_an_index_with_no_stored_rows_asks_for_no_rescan() {
    use crate::core::file_events::{FileEventFeed, FileEventKind};
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let feed = Arc::new(FileEventFeed::new());
    let _task = start_until_ready("watch loop", || {
        spawn_watch_loop(
            &fx.root,
            fx.id.clone(),
            Arc::clone(&fx.indexer),
            fx.tracker.clone(),
            Arc::clone(&feed),
        )
    });
    let saved = fx.root.join("live.rs");
    let saw_save = await_watch_condition_within(
        Duration::from_secs(30),
        |n| std::fs::write(&saved, format!("fn live_{n}() {{}}\n")).expect("save"),
        || {
            let feed = Arc::clone(&feed);
            async move {
                let (rows, _live) = feed.subscribe_with_replay().await;
                rows.iter().any(|row| row.kind == FileEventKind::Modified)
            }
        },
    )
    .await;
    assert!(saw_save, "the watch loop applied no live save");
    let (rows, _live) = feed.subscribe_with_replay().await;
    assert!(
        rows.iter().all(|row| row.kind != FileEventKind::Rescan),
        "a new index ran a rescan at the start: {rows:?}"
    );
}
