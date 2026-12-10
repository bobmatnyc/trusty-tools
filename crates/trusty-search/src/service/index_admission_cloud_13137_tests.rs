//! Cloud-only (dataless) files are skipped without being opened (#13137).
//!
//! Why: opening a cloud-only file makes the provider download it. The walk,
//! plain-text reads, live admission and the tombstone probe must all decide
//! from metadata alone.
//! What: `mark_dataless_for_test` marks a file. A FIFO with no writer stands
//! in for a file whose open would hang, so any open shows up as a hang that
//! the test turns into a failure.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use crate::core::cloud_file::mark_dataless_for_test;
use crate::core::registry::{IndexHandle, IndexId};
use crate::core::CodeIndexer;

fn mkfifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("no NUL");
    // SAFETY: NUL-terminated path in a private temp dir; creates the node.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
}

/// Release a reader blocked opening `path`, if any. Never blocks.
fn release_fifo(path: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path);
}

/// Run `f` on its own thread; `None` when it did not finish in time (it opened
/// the FIFO and blocked). Releases the FIFO either way.
fn finishes<T: Send + 'static>(fifo: &Path, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    let got = rx.recv_timeout(Duration::from_secs(2)).ok();
    release_fifo(fifo);
    let _ = worker.join();
    got
}

fn handle_for(root: &Path) -> IndexHandle {
    let indexer = Arc::new(RwLock::new(CodeIndexer::new("cloud-13137", root)));
    IndexHandle::bare(IndexId::new("cloud-13137"), indexer, root.to_path_buf())
}

fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    (dir, root)
}

#[test]
fn walk_leaves_a_cloud_only_file_out_and_counts_it() {
    let (_dir, root) = canonical_tempdir();
    std::fs::write(root.join("local.rs"), "fn local() {}").expect("write");
    let cloud = root.join("cloud.rs");
    std::fs::write(&cloud, "fn cloud() {}").expect("write");
    let _mark = mark_dataless_for_test(&cloud);

    let walk = crate::service::walker::walk_source_files(&root);
    assert_eq!(walk.files, vec![root.join("local.rs")]);
    assert_eq!(walk.cloud_only, vec![(cloud.clone(), 13)]);
}

#[tokio::test]
async fn read_refuses_a_cloud_only_file_without_opening_it() {
    let (_dir, root) = canonical_tempdir();
    let fifo = root.join("cloud.txt");
    mkfifo(&fifo);
    let _mark = mark_dataless_for_test(&fifo);

    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        crate::core::extract::read_text_within(&fifo, Duration::from_secs(2)),
    )
    .await;
    release_fifo(&fifo);
    let err = outcome.expect("bounded").expect_err("refused");
    assert!(err.to_string().contains("cloud-only"), "{err}");
}

#[test]
fn admission_and_tombstone_probe_never_open_a_cloud_only_file() {
    let (_dir, root) = canonical_tempdir();
    let fifo = root.join("note.md");
    mkfifo(&fifo);
    let _mark = mark_dataless_for_test(&fifo);

    let probe = fifo.clone();
    let tomb = finishes(&fifo, move || super::tombstone_file(&probe));
    assert_eq!(tomb, Some(false), "the tombstone probe opened the file");

    let handle = handle_for(&root);
    let probe = fifo.clone();
    let verdict = finishes(&fifo, move || super::admits(&handle, &probe));
    assert!(verdict.is_some(), "admission opened the file");
}

/// An indexed file that turns cloud-only keeps its chunks: admission answers
/// `Undetermined`, which prune and the watcher never turn into a removal.
#[test]
fn evicted_file_is_undetermined_so_its_chunks_are_kept() {
    let (_dir, root) = canonical_tempdir();
    let file = root.join("kept.rs");
    std::fs::write(&file, "fn kept() {}").expect("write");
    let handle = handle_for(&root);
    assert_eq!(super::admits(&handle, &file), super::Admission::Included);

    let _mark = mark_dataless_for_test(&file);
    assert_eq!(
        super::admits(&handle, &file),
        super::Admission::Undetermined
    );
}

/// With every read slot held by a stalled read, an edit in another index whose
/// read times out is deferred to a rescan, not dropped.
#[tokio::test]
async fn edit_whose_read_times_out_is_deferred_to_rescan_not_dropped() {
    use crate::core::bounded_io::{run_with_slot, with_test_read_bounds, BoundedError};
    use crate::core::registry::IndexRegistry;
    use crate::service::watch_rescan::RescanGate;
    use tokio::sync::Semaphore;

    let (_dir, root) = canonical_tempdir();
    let file = root.join("edited.rs");
    std::fs::write(&file, "fn edited() {}").expect("write");
    let id = IndexId::new("edited-13137");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new("edited-13137", &root)));
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(id.clone(), indexer.clone(), root.clone()));
    let files = crate::service::IndexedFiles::new();
    let watched = crate::service::watch_roots::WatchedRoot::from_pair(&root, &root);

    // A stalled read from some other index holds the only slot.
    let slots = Arc::new(Semaphore::new(1));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let stalled = run_with_slot(
        &slots,
        move || {
            let _ = release_rx.recv();
        },
        Duration::from_millis(50),
    )
    .await;
    assert!(matches!(stalled, Err(BoundedError::TimedOut(_))));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = RescanGate::new(tx);
    with_test_read_bounds(
        Arc::clone(&slots),
        Duration::from_millis(200),
        super::apply_modified(
            &registry,
            &id,
            &file,
            &watched,
            &indexer,
            &files,
            Some(&gate),
        ),
    )
    .await;
    let _ = release_tx.send(());

    assert!(
        !gate.request(),
        "the edit whose read timed out armed no rescan, so it was dropped"
    );
    assert!(files.take(Path::new("edited.rs")).await.is_none());
}

/// A save of a file that can never be read (here: not UTF-8) is skipped with a
/// warning and arms no rescan, so it cannot cause a rescan on every save.
#[tokio::test]
async fn non_utf8_save_does_not_arm_a_rescan() {
    use crate::core::registry::IndexRegistry;
    use crate::service::watch_rescan::RescanGate;

    let (_dir, root) = canonical_tempdir();
    let file = root.join("latin1.txt");
    std::fs::write(&file, b"caf\xe9 au lait\n").expect("write");
    let id = IndexId::new("latin1-13137");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new("latin1-13137", &root)));
    let registry = IndexRegistry::new();
    let handle = registry.register(IndexHandle::bare(id.clone(), indexer.clone(), root.clone()));
    assert_eq!(super::admits(&handle, &file), super::Admission::Included);
    let files = crate::service::IndexedFiles::new();
    let watched = crate::service::watch_roots::WatchedRoot::from_pair(&root, &root);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let gate = RescanGate::new(tx);
    super::apply_modified(
        &registry,
        &id,
        &file,
        &watched,
        &indexer,
        &files,
        Some(&gate),
    )
    .await;

    assert!(
        gate.request(),
        "a permanent read failure armed the rescan gate"
    );
}
