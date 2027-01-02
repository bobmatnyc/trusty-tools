//! Root-level tests for the hydrate phase (#13170): the opt-in gate, the
//! walk after download, resume after the phase deadline, the eviction record
//! and the skip report.
//!
//! Why: the unit tests in `hydrate_13170_tests.rs` prove the phase's bounds;
//! these prove the walk around it downloads only for an opted-in root and
//! indexes what it downloaded.
//! What: `mark_dataless_for_test` makes a file cloud-only; a fake fetch clears
//! the mark the way a real download clears `SF_DATALESS`.
//! Test: this file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{RwLock, Semaphore};

use super::hydrate::{FetchFn, FreeSpaceFn, HydrateLimits};
use super::hydrate_root::{load_record, select, set_test_hooks, update_record, HydrateRecord};
use super::walk_bound::{prepare_walk, walk_and_budget, BoundedError};
use crate::core::cloud_file::{mark_dataless_for_test, unmark_for_test};
use crate::core::registry::{IndexHandle, IndexId, ReasonTally};
use crate::core::CodeIndexer;

fn handle_for(root: &Path) -> Arc<IndexHandle> {
    let leaf = root.file_name().map(|n| n.to_string_lossy().into_owned());
    let id = format!("hydrate-13170-{}", leaf.unwrap_or_default());
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(&id, root)));
    Arc::new(IndexHandle::bare(
        IndexId::new(&id),
        indexer,
        root.to_path_buf(),
    ))
}

/// One reindex's walk: the pre-permit phase, then the walk.
async fn walk_root(
    handle: &Arc<IndexHandle>,
) -> Result<
    (
        crate::service::index_admission::RootsWalk,
        Result<(), String>,
    ),
    BoundedError,
> {
    let prepared = prepare_walk(handle).await;
    walk_and_budget(Arc::clone(handle), prepared).await
}

fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    (dir, root)
}

/// A fetch that "downloads" by clearing the dataless mark, counting calls.
fn unmarking_fetch(calls: &Arc<AtomicUsize>) -> FetchFn {
    let calls = Arc::clone(calls);
    Arc::new(move |path: &Path| {
        calls.fetch_add(1, Ordering::SeqCst);
        unmark_for_test(path);
        Ok(0)
    })
}

fn plenty() -> FreeSpaceFn {
    Arc::new(|_: &Path| Ok(u64::MAX / 2))
}

fn limits(phase: Duration) -> HydrateLimits {
    HydrateLimits {
        slots: Arc::new(Semaphore::new(8)),
        per_file: Duration::from_secs(5),
        phase,
        disk_floor: 0,
        in_flight: Default::default(),
        cancel: None,
    }
}

async fn skips(handle: &IndexHandle) -> std::collections::BTreeMap<String, ReasonTally> {
    handle
        .walk_diagnostics
        .read()
        .await
        .skipped_by_reason
        .clone()
}

/// Without the opt-in nothing is downloaded and the #13137 report stands.
#[tokio::test]
#[serial_test::parallel]
async fn non_opted_root_downloads_nothing() {
    let (_dir, root) = canonical_tempdir();
    std::fs::write(root.join("local.rs"), "fn local() {}").expect("write");
    let cloud = root.join("cloud.md");
    std::fs::write(&cloud, "# remote notes").expect("write");
    let _mark = mark_dataless_for_test(&cloud);
    let calls = Arc::new(AtomicUsize::new(0));
    set_test_hooks(
        &root,
        (
            unmarking_fetch(&calls),
            plenty(),
            limits(Duration::from_secs(60)),
        ),
    );

    let handle = handle_for(&root);
    let (walk, verdict) = walk_root(&handle).await.ok().expect("walk");
    assert_eq!(verdict, Ok(()));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a non-opted root downloaded"
    );
    assert_eq!(walk.files, vec![root.join("local.rs")]);
    let report = skips(&handle).await;
    assert_eq!(
        report.get("cloud_only"),
        Some(&ReasonTally {
            files: 1,
            bytes: 14
        })
    );
}

/// An opted-in root downloads its cloud-only documents within the budget and
/// the walk then admits them; the rest is reported by reason in the status shape.
#[tokio::test]
#[serial_test::parallel]
async fn opted_root_downloads_and_indexes() {
    let (_dir, root) = canonical_tempdir();
    let small = root.join("a-notes.md");
    let big = root.join("b-big.md");
    std::fs::write(&small, "# small").expect("write");
    std::fs::write(&big, "x".repeat(400)).expect("write");
    std::fs::write(root.join("photo.png"), "not indexed").expect("write");
    let (_m1, _m2) = (mark_dataless_for_test(&small), mark_dataless_for_test(&big));
    crate::allowlist::test_fixtures::approve_with_download(&root, 100);
    let calls = Arc::new(AtomicUsize::new(0));
    set_test_hooks(
        &root,
        (
            unmarking_fetch(&calls),
            plenty(),
            limits(Duration::from_secs(60)),
        ),
    );

    let handle = handle_for(&root);
    let (walk, verdict) = walk_root(&handle).await.ok().expect("walk");
    assert_eq!(verdict, Ok(()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        walk.files,
        vec![small.clone()],
        "the downloaded file is admitted"
    );
    let report = skips(&handle).await;
    assert_eq!(
        report.get("budget"),
        Some(&ReasonTally {
            files: 1,
            bytes: 400
        })
    );
    assert_eq!(
        report.get("unsupported_extension"),
        Some(&ReasonTally { files: 1, bytes: 0 })
    );
    assert!(!report.contains_key("cloud_only"), "{report:?}");
    let shape = serde_json::json!(report);
    assert_eq!(
        shape["budget"],
        serde_json::json!({"files": 1, "bytes": 400})
    );
}

/// A phase that ran out of time leaves the files `not_yet_downloaded`; the
/// next reindex downloads them.
#[tokio::test]
#[serial_test::parallel]
async fn phase_deadline_resumes_on_the_next_reindex() {
    let (_dir, root) = canonical_tempdir();
    let doc = root.join("later.md");
    std::fs::write(&doc, "# later").expect("write");
    let _mark = mark_dataless_for_test(&doc);
    crate::allowlist::test_fixtures::approve_with_download(&root, 1 << 20);
    let calls = Arc::new(AtomicUsize::new(0));
    let handle = handle_for(&root);

    set_test_hooks(
        &root,
        (unmarking_fetch(&calls), plenty(), limits(Duration::ZERO)),
    );
    let (walk, _) = walk_root(&handle).await.ok().expect("walk");
    assert!(walk.files.is_empty());
    let report = skips(&handle).await;
    assert_eq!(report.get("not_yet_downloaded").map(|t| t.files), Some(1));

    set_test_hooks(
        &root,
        (
            unmarking_fetch(&calls),
            plenty(),
            limits(Duration::from_secs(60)),
        ),
    );
    let (walk, _) = walk_root(&handle).await.ok().expect("walk");
    assert_eq!(walk.files, vec![doc.clone()]);
    assert!(!skips(&handle).await.contains_key("not_yet_downloaded"));
}

/// An indexed file the provider evicted is not a candidate while its (mtime,
/// size) matches the record; once it changes, or if it was never indexed, it is.
#[test]
#[serial_test::parallel]
fn unchanged_evicted_file_is_not_downloaded_again() {
    let (dir, root) = canonical_tempdir();
    let doc = root.join("doc.md");
    std::fs::write(&doc, "# v1").expect("write");
    let handle = handle_for(&root);
    let record_path = dir.path().join("cloud_hydrate.json");

    // Indexed while local: the record stamps it.
    let local = crate::service::walker::walk_source_files_with_options(
        &root,
        &crate::service::index_admission::walk_options(&handle),
    );
    update_record(&handle, &record_path, &HydrateRecord::default(), &local);
    let record = load_record(&record_path);

    // Evicted: dataless, same mtime and size.
    let _mark = mark_dataless_for_test(&doc);
    let cloud = vec![(doc.clone(), 4u64)];
    let indexed: std::collections::HashSet<String> = ["doc.md".to_string()].into();
    let (cands, _) = select(&handle, &cloud, &indexed, &record);
    assert!(cands.is_empty(), "an unchanged evicted file was selected");

    // Never indexed: a candidate.
    let (cands, _) = select(&handle, &cloud, &Default::default(), &record);
    assert_eq!(cands.len(), 1);

    // Changed remotely (new size): a candidate again.
    std::fs::write(&doc, "# version two").expect("write");
    let (cands, _) = select(&handle, &cloud, &indexed, &record);
    assert_eq!(cands.len(), 1, "a changed evicted file was not selected");
}

/// The budget covers the root's local files too: a second reindex of an
/// unchanged folder downloads nothing and stays within the budget, and an
/// indexed file the provider evicts still counts, so eviction frees no room.
#[tokio::test]
#[serial_test::parallel]
async fn second_unchanged_reindex_downloads_nothing() {
    let (_dir, root) = canonical_tempdir();
    // The corpus lives outside the root, so the walk never sees it; the
    // hydrate record is written next to it.
    let (_corpus_dir, corpus) = canonical_tempdir();
    // 30 bytes each: "# notes " + 21 letters + newline.
    let body = |c: &str| format!("# notes {}\n", c.repeat(21));
    std::fs::write(root.join("local.md"), "l".repeat(60)).expect("write");
    let (a, b) = (root.join("a.md"), root.join("b.md"));
    std::fs::write(&a, body("a")).expect("write");
    std::fs::write(&b, body("b")).expect("write");
    let (_ma, _mb) = (mark_dataless_for_test(&a), mark_dataless_for_test(&b));
    crate::allowlist::test_fixtures::approve_with_download(&root, 100);
    let calls = Arc::new(AtomicUsize::new(0));
    set_test_hooks(
        &root,
        (
            unmarking_fetch(&calls),
            plenty(),
            limits(Duration::from_secs(60)),
        ),
    );
    let id = format!("hydrate-13170-evict-{}", std::process::id());
    let mut indexer = CodeIndexer::new(&id, &root);
    indexer.set_corpus_store(Arc::new(
        crate::core::corpus::CorpusStore::open(&corpus.join("index.redb")).expect("open corpus"),
    ));
    let handle = Arc::new(IndexHandle::bare(
        IndexId::new(&id),
        Arc::new(RwLock::new(indexer)),
        root.clone(),
    ));

    for run in 1..=2 {
        let (_, verdict) = walk_root(&handle).await.ok().expect("walk");
        assert_eq!(verdict, Ok(()), "run {run} went over the budget");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "run {run} downloads");
    }
    assert_eq!(skips(&handle).await.get("budget").map(|t| t.files), Some(1));

    // a.md is indexed, then the provider evicts it unchanged.
    handle
        .indexer
        .read()
        .await
        .index_files_batch(&[("a.md".to_string(), body("a"))])
        .await
        .expect("index a.md");
    let _evicted = mark_dataless_for_test(&a);
    let (_, verdict) = walk_root(&handle).await.ok().expect("walk");
    assert_eq!(verdict, Ok(()), "run 3 went over the budget");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the eviction freed budget for b.md"
    );
    assert_eq!(skips(&handle).await.get("budget").map(|t| t.files), Some(1));
}

/// The opt-in names one exact root: a dataless file in one of the index's
/// additional roots is never fetched and stays reported as `cloud_only`.
#[tokio::test]
#[serial_test::parallel]
async fn additional_root_file_is_not_downloaded() {
    let (_dir, root) = canonical_tempdir();
    let (_extra_dir, extra) = canonical_tempdir();
    std::fs::write(root.join("local.md"), "# here").expect("write");
    let remote = extra.join("remote.md");
    std::fs::write(&remote, "# elsewhere").expect("write");
    let _mark = mark_dataless_for_test(&remote);
    crate::allowlist::test_fixtures::approve_with_download(&root, 1 << 20);
    let calls = Arc::new(AtomicUsize::new(0));
    set_test_hooks(
        &root,
        (
            unmarking_fetch(&calls),
            plenty(),
            limits(Duration::from_secs(60)),
        ),
    );
    let id = format!("hydrate-13170-extra-{}", std::process::id());
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(&id, &root)));
    let mut bare = IndexHandle::bare(IndexId::new(&id), indexer, root.clone());
    bare.additional_roots = vec![extra.clone()];
    let handle = Arc::new(bare);

    let (walk, verdict) = walk_root(&handle).await.ok().expect("walk");
    assert_eq!(verdict, Ok(()));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "an additional root downloaded"
    );
    assert_eq!(walk.files, vec![root.join("local.md")]);
    assert_eq!(
        skips(&handle).await.get("cloud_only").map(|t| t.files),
        Some(1)
    );
}

/// A stalled hydrate phase holds no reindex permit: while one index's
/// background reindex waits on a download, another background reindex (here,
/// a direct acquire of the same one-permit semaphore) gets the permit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn stalled_phase_holds_no_reindex_permit() {
    let (_dir, root) = canonical_tempdir();
    let doc = root.join("slow.md");
    std::fs::write(&doc, "# slow").expect("write");
    let _mark = mark_dataless_for_test(&doc);
    crate::allowlist::test_fixtures::approve_with_download(&root, 1 << 20);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let stall: FetchFn = Arc::new(move |path: &Path| {
        let _ = entered_tx.send(());
        let _ = release_rx
            .lock()
            .map(|rx| rx.recv_timeout(Duration::from_secs(30)));
        unmark_for_test(path);
        Ok(0)
    });
    let mut lim = limits(Duration::from_secs(120));
    lim.per_file = Duration::from_secs(60);
    set_test_hooks(&root, (stall, plenty(), lim));
    let handle = handle_for(&root);

    // Pairs with run_reindex's decrement, as orchestrator::spawn_reindex does.
    super::BACKGROUND_QUEUE_DEPTH.fetch_add(1, Ordering::Relaxed);
    let claim = super::try_claim_reindex(&handle.id, "test", false).expect("unclaimed index");
    let run = tokio::spawn(super::runner::run_reindex(
        Arc::clone(&handle),
        Arc::new(super::ReindexProgress::new()),
        false,
        None,
        None,
        None,
        false,
        None,
        claim,
    ));
    let entered =
        tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(20))).await;
    assert!(matches!(entered, Ok(Ok(()))), "the download never started");

    let permit = tokio::time::timeout(
        Duration::from_secs(20),
        super::semaphore::background_reindex_semaphore().acquire(),
    )
    .await;
    let _ = release_tx.send(());
    assert!(
        permit.is_ok(),
        "the stalled hydrate phase held the background reindex permit"
    );
    drop(permit);
    let _ = tokio::time::timeout(Duration::from_secs(60), run).await;
}
