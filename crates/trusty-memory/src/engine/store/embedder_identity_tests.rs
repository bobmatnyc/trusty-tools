//! Tests for the #12271 embedder stamp, identity check and precision census.
//!
//! Why: each behaviour here was absent before #12271 — no stamp was written,
//! no comparison existed, and no vector row carried a precision.
//! What: the comparison table, the stamp round trip through the vector redb,
//! the one-transaction replacement, and mixed-precision detection.
//! Test: this file IS the tests.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use super::embedder_identity::{EmbedderIdentity, IdentityCheck, StampRead};
use super::hnsw_store::op_budget::{OpBudgetError, op_budget_error};
use super::vector::{UsearchStore, VectorStore};

fn ident(model: &str, dim: usize, int8: bool) -> EmbedderIdentity {
    EmbedderIdentity::new(model, dim, int8)
}

/// A unit vector along axis `i`.
fn axis(i: usize) -> Vec<f32> {
    let mut v = vec![0.0; 384];
    v[i] = 1.0;
    v
}

#[test]
fn compare_covers_every_outcome() {
    let a = ident("m", 384, false);
    assert_eq!(
        IdentityCheck::compare(StampRead::Absent, Some(a.clone())),
        IdentityCheck::Unknown
    );
    assert_eq!(
        IdentityCheck::compare(StampRead::Unreadable("x".into()), Some(a.clone())),
        IdentityCheck::Unreadable("x".into())
    );
    assert_eq!(
        IdentityCheck::compare(StampRead::Stamped(a.clone()), None),
        IdentityCheck::ActiveUnknown(a.clone())
    );
    assert_eq!(
        IdentityCheck::compare(StampRead::Stamped(a.clone()), Some(a.clone())),
        IdentityCheck::Match(a.clone())
    );
    let b = ident("m", 384, true);
    assert!(matches!(
        IdentityCheck::compare(StampRead::Stamped(a), Some(b)),
        IdentityCheck::Mismatch { .. }
    ));
}

/// Owner ruling Dbj: model or dimension blocks; precision alone, absent,
/// unreadable and unknown-active never block.
#[test]
fn blocks_vectors_only_on_model_or_dimension() {
    let stored = ident("m", 384, false);
    let check = |active: EmbedderIdentity| {
        IdentityCheck::compare(StampRead::Stamped(stored.clone()), Some(active))
    };
    assert!(check(ident("other", 384, false)).blocks_vectors());
    assert!(check(ident("m", 768, false)).blocks_vectors());
    assert!(!check(ident("m", 384, true)).blocks_vectors());
    assert!(!check(stored.clone()).blocks_vectors());
    assert!(!IdentityCheck::Unknown.blocks_vectors());
    assert!(!IdentityCheck::Unreadable("x".into()).blocks_vectors());
    assert!(!IdentityCheck::ActiveUnknown(stored.clone()).blocks_vectors());
    for c in [check(ident("other", 384, false)), IdentityCheck::Unknown] {
        c.log_at_load("p");
    }
    assert_eq!(IdentityCheck::Unknown.status(), "unstamped");
}

/// The stamp a replacement writes is read back, and survives a reopen.
#[tokio::test]
async fn stamp_round_trips_through_the_vector_redb() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("idx.usearch");
    let stamp = ident("all-MiniLM-L6-v2", 384, true);
    {
        let store = UsearchStore::new(path.clone(), 384).expect("open");
        assert_eq!(store.read_stamp(), StampRead::Absent);
        let id = Uuid::new_v4().to_string();
        let live: HashSet<String> = [id.clone()].into();
        store
            .replace_all_vectors(vec![(id, vec![axis(0)])], live, Some(stamp.clone()))
            .await
            .expect("replace");
        assert_eq!(store.read_stamp(), StampRead::Stamped(stamp.clone()));
    }
    let reopened = UsearchStore::new(path, 384).expect("reopen");
    assert_eq!(reopened.read_stamp(), StampRead::Stamped(stamp));
}

/// One transaction replaces a drawer's rows, drops a drawer not in `live`,
/// and the rebuilt graph serves the new vectors only.
#[tokio::test]
async fn replace_all_rewrites_every_row_and_stamps() {
    let dir = tempfile::tempdir().expect("tmp");
    let store = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("open");
    let (kept, gone) = (Uuid::new_v4(), Uuid::new_v4());
    store.upsert(kept, axis(0)).await.expect("upsert kept");
    store.upsert(gone, axis(1)).await.expect("upsert gone");
    let live: HashSet<String> = [kept.to_string()].into();
    let rows = store
        .replace_all_vectors(
            vec![(kept.to_string(), vec![axis(2)])],
            live,
            Some(ident("m", 384, false)),
        )
        .await
        .expect("replace");
    assert_eq!(rows, 1);
    let hits = store.search(&axis(2), 5).await.expect("search");
    assert_eq!(hits.first().map(|h| h.drawer_id), Some(kept));
    assert!(hits.first().is_some_and(|h| h.score > 0.99));
    let old = store.search(&axis(1), 5).await.expect("search old");
    assert!(old.iter().all(|h| h.drawer_id != gone), "dropped drawer");
    let census = store.precision_census().expect("census");
    assert_eq!(census.counts.get("fp32"), Some(&1));
    assert_eq!(census.unrecorded, 0);
}

/// AC3: rows written under two precisions are reported as mixed.
#[tokio::test]
async fn mixed_precision_is_reported() {
    let dir = tempfile::tempdir().expect("tmp");
    let store = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("open");
    let gate = store.identity_gate();
    gate.record(IdentityCheck::Unknown, Some(&ident("m", 384, true)));
    store
        .upsert_chunks(Uuid::new_v4(), vec![axis(0)])
        .await
        .expect("int8 row");
    gate.record(IdentityCheck::Unknown, Some(&ident("m", 384, false)));
    store
        .upsert_chunks(Uuid::new_v4(), vec![axis(1)])
        .await
        .expect("fp32 row");
    let census = store.precision_census().expect("census");
    assert!(census.is_mixed(), "{census:?}");
    assert_eq!(census.summary(), "fp32 1, int8 1");
    // A row with no known precision is counted, not guessed.
    gate.record(IdentityCheck::Unknown, None);
    store
        .upsert_chunks(Uuid::new_v4(), vec![axis(2)])
        .await
        .expect("unrecorded row");
    assert_eq!(store.precision_census().expect("census").unrecorded, 1);
}

/// Design default 5: a legacy palace whose vectors carry no stamp stays
/// unstamped when a write lands; their provenance is unknown.
#[tokio::test]
async fn a_write_into_an_unstamped_palace_with_vectors_does_not_stamp() {
    let dir = tempfile::tempdir().expect("tmp");
    let store = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("open");
    store
        .upsert(Uuid::new_v4(), axis(0))
        .await
        .expect("legacy row");
    store
        .identity_gate()
        .record(IdentityCheck::Unknown, Some(&ident("m", 384, false)));
    store
        .upsert(Uuid::new_v4(), axis(1))
        .await
        .expect("new row");
    assert_eq!(store.read_stamp(), StampRead::Absent);
}

/// The watcher's budget in the #12398 test: it abandons the rebuild here.
const WATCHER_BUDGET: Duration = Duration::from_millis(300);
/// The abandoned task's own gate wait in the #12398 test; far past the
/// watcher's, so the task is still waiting when the test frees the gate.
const TASK_GATE_WAIT: Duration = Duration::from_secs(60);
/// Bound on every wait in the #12398 test that would hang on a regression.
const WATCHDOG: Duration = Duration::from_secs(30);

/// #12398: a rebuild the watcher abandoned while it waited on the insert gate
/// commits nothing when it takes the gate later: rows and stamp stay old.
///
/// The interleaving is fixed, not timed: the watcher's budget is read on the
/// first poll, the task's longer gate wait only after `go`, and the test frees
/// the gate only after the caller has the watcher's verdict.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // #12398: the parked gate is the point
async fn an_abandoned_rebuild_that_later_takes_the_gate_commits_nothing() {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("idx.usearch");
    let store = UsearchStore::new(path.clone(), 384).expect("open");
    let (id, old) = (Uuid::new_v4(), ident("old", 384, false));
    let live: HashSet<String> = [id.to_string()].into();
    store
        .replace_all_vectors(
            vec![(id.to_string(), vec![axis(0)])],
            live.clone(),
            Some(old.clone()),
        )
        .await
        .expect("seed");
    let hnsw = store.hnsw_arc_for_test();
    let idle_refs = Arc::strong_count(&hnsw);
    hnsw.op_breaker().set_budget_for_test(WATCHER_BUDGET);
    let (go, wait_go) = std::sync::mpsc::channel::<()>();
    let worker = hnsw.clone();
    let err = {
        let _parked = hnsw.park_insert_gate_for_test();
        let call = hnsw.run_bounded_progress("rebuild", move |progress| {
            wait_go.recv().expect("go");
            let groups = vec![(id.to_string(), vec![axis(1)])];
            let new = ident("new", 384, false);
            Ok(worker.replace_all(&groups, &live, Some(&new), &progress)?)
        });
        tokio::pin!(call);
        assert!(
            futures::poll!(&mut call).is_pending(),
            "the watcher is armed"
        );
        hnsw.op_breaker().set_budget_for_test(TASK_GATE_WAIT);
        go.send(()).expect("send go");
        tokio::time::timeout(WATCHDOG, call)
            .await
            .expect("the watcher answers at its budget")
            .expect_err("the gate is parked past the watcher's budget")
    };
    assert!(
        matches!(
            op_budget_error(&*err),
            Some(OpBudgetError::BudgetExceeded { .. })
        ),
        "{err:#}"
    );
    for _ in 0..WATCHDOG.as_millis() / 10 {
        if Arc::strong_count(&hnsw) <= idle_refs {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        Arc::strong_count(&hnsw),
        idle_refs,
        "the abandoned task returned"
    );
    assert_eq!(
        store.read_stamp(),
        StampRead::Stamped(old.clone()),
        "stamp unchanged"
    );
    drop((hnsw, store));
    let reopened = UsearchStore::new(path, 384).expect("reopen");
    assert_eq!(reopened.read_stamp(), StampRead::Stamped(old));
    let hits = reopened.search(&axis(0), 3).await.expect("search");
    let best = hits.first().expect("old row served");
    assert_eq!(best.drawer_id, id);
    assert!(best.score > 0.99, "old vector intact: {}", best.score);
}
