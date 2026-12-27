//! #14484: a snapshot that cannot be opened must not cost the process its
//! descriptor 0.
//!
//! Why: usearch 2.25.2 closes descriptor 0 when `Index::view(path)` fails.
//! What: descriptor 0 belongs to the whole process, so each case runs alone in
//! a child of this test program, with a file of its own as stdin.
//! Test: this file IS the test; one function per `view` call site.

use std::fs::File;
use std::future::Future;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::task::Poll;

use super::types::VectorStore;
use super::usearch_store::UsearchStore;

const DIM: usize = 4;
const VECTOR: [f32; DIM] = [1.0, 0.0, 0.0, 0.0];

/// Names the case to a child; absent in the parent.
const CASE_ENV: &str = "TRUSTY_SEARCH_TEST_FD0_CASE_14484";

/// The case to run in a child. In the parent: runs `test` once per case in a
/// child, asserts that every child passed, and returns `None`.
fn case_in_child(test: &str, cases: &[&str]) -> Option<String> {
    if let Ok(case) = std::env::var(CASE_ENV) {
        return Some(case);
    }
    let (_crate, module) = module_path!().split_once("::").expect("module path");
    let dir = tempfile::tempdir().expect("tempdir");
    let stdin = dir.path().join("stdin");
    std::fs::write(&stdin, "stdin").expect("write stdin");
    let name = format!("{module}::{test}");
    let mut failed = String::new();
    for case in cases {
        let out = Command::new(std::env::current_exe().expect("test program"))
            .args([name.as_str(), "--exact", "--nocapture"])
            .env(CASE_ENV, case)
            .stdin(File::open(&stdin).expect("open stdin"))
            .output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        // "1 passed": a wrong test name would run nothing and exit 0.
        if !out.status.success() || !stdout.contains("1 passed") {
            let stderr = String::from_utf8_lossy(&out.stderr);
            failed += &format!("case {case}: {}\n{stdout}\n{stderr}\n", out.status);
        }
    }
    assert!(failed.is_empty(), "{failed}");
    None
}

/// Device and inode of descriptor 0, or `None` when it is closed.
fn descriptor_0() -> Option<(u64, u64)> {
    let copy = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
    let meta = File::from(copy).metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Make the snapshot at `path` impossible to open or map.
/// Returns false when it still opens, as an unreadable file does for root.
fn spoil(path: &Path, case: &str) -> bool {
    if case == "unreadable" {
        let mode = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(path, mode).expect("chmod");
        return File::open(path).is_err();
    }
    std::fs::remove_file(path).expect("remove the snapshot");
    match case {
        "missing" => {}
        "empty" => std::fs::write(path, b"").expect("write an empty file"),
        "directory" => std::fs::create_dir(path).expect("create a directory"),
        other => panic!("unknown case {other}"),
    }
    true
}

/// Site `try_demote_to_view`. The graph check is new behaviour: before the
/// fix usearch emptied the graph on this path (#14338).
#[tokio::test]
async fn a_failed_demotion_keeps_descriptor_0() {
    let cases = ["missing", "empty", "directory", "unreadable"];
    let Some(case) = case_in_child("a_failed_demotion_keeps_descriptor_0", &cases) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = UsearchStore::new(DIM).expect("store");
    store.upsert("a", VECTOR.to_vec()).await.expect("upsert");
    store.save(&path).await.expect("save");
    if !spoil(&path, &case) {
        return;
    }

    let before = descriptor_0().expect("the child has a stdin");
    let demoted = store.try_demote_to_view().await.expect("demote");
    assert_eq!(descriptor_0(), Some(before), "descriptor 0 changed");

    assert!(!demoted);
    assert!(!store.is_view.load(Ordering::Acquire));
    assert!(!store.dirty.load(Ordering::Acquire));
    assert_eq!(store.hnsw_path.read().await.as_deref(), Some(&*path));
    let hits = store.search(&VECTOR, 1).await.expect("search");
    assert_eq!(hits.len(), 1, "the graph stays in memory");
}

/// Site `load_from`. A missing file never got as far as `view` here. The
/// snapshot holds no vectors, because the #2922 size floor already refuses an
/// empty file for one that does.
#[tokio::test]
async fn a_failed_load_keeps_descriptor_0() {
    let cases = ["empty", "directory", "unreadable"];
    let Some(case) = case_in_child("a_failed_load_keeps_descriptor_0", &cases) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let store = UsearchStore::new(DIM).expect("store");
    store.save(&path).await.expect("save");
    if !spoil(&path, &case) {
        return;
    }

    let before = descriptor_0().expect("the child has a stdin");
    let loaded = UsearchStore::load_from(&path).await.expect("load");
    assert_eq!(descriptor_0(), Some(before), "descriptor 0 changed");
    assert!(loaded.is_none());
}

/// Site `adopt_on_disk_snapshot`, which first loads the same file into a probe
/// store. A read guard on the graph stops the adoption between the two opens;
/// the snapshot is spoiled there.
#[tokio::test]
async fn a_failed_adoption_keeps_descriptor_0() {
    let cases = ["missing", "empty", "directory", "unreadable"];
    let Some(case) = case_in_child("a_failed_adoption_keeps_descriptor_0", &cases) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hnsw.usearch");
    let saved = UsearchStore::new(DIM).expect("store");
    saved.upsert("a", VECTOR.to_vec()).await.expect("upsert");
    saved.save(&path).await.expect("save");
    drop(saved);

    let store = UsearchStore::new(DIM).expect("store");
    let graph = store.index.read().await;
    let mut adoption = Box::pin(store.adopt_on_disk_snapshot(&path));
    let first = std::future::poll_fn(|cx| Poll::Ready(adoption.as_mut().poll(cx))).await;
    assert!(first.is_pending(), "the adoption must wait for the graph");
    if !spoil(&path, &case) {
        return;
    }

    let before = descriptor_0().expect("the child has a stdin");
    drop(graph);
    let adopted = adoption.await.expect("adopt");
    assert_eq!(descriptor_0(), Some(before), "descriptor 0 changed");

    assert!(!adopted);
    assert!(!store.is_view.load(Ordering::Acquire));
    assert!(store.id_to_key.read().await.is_empty());
    assert!(store.hnsw_path.read().await.is_none());
}
