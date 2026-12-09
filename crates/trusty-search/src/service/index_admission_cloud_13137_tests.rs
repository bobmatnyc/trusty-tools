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
    mark_dataless_for_test(&cloud);

    let walk = crate::service::walker::walk_source_files(&root);
    assert_eq!(walk.files, vec![root.join("local.rs")]);
    assert_eq!(walk.cloud_only, 1);
}

#[tokio::test]
async fn read_refuses_a_cloud_only_file_without_opening_it() {
    let (_dir, root) = canonical_tempdir();
    let fifo = root.join("cloud.txt");
    mkfifo(&fifo);
    mark_dataless_for_test(&fifo);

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
    mark_dataless_for_test(&fifo);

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

    mark_dataless_for_test(&file);
    assert_eq!(
        super::admits(&handle, &file),
        super::Admission::Undetermined
    );
}
