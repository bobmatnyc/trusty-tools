//! Tests for the #12271 embedder-identity check and full rebuild.
//!
//! Why: a same-dimension model change was invisible before #12271 — vector
//! recall served another model's vectors, and `palace_reembed` touched only
//! missing drawers.
//! What: block then rebuild, precision-only warning, absent stamp, a failed
//! rebuild, the forced re-embed, and the first-use check.
//! Test: this file IS the tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use trusty_common::embedder::MockEmbedder;
use uuid::Uuid;

use super::embedder::seed_shared_embedder_with_mock;
use super::handle::PalaceHandle;
use crate::engine::embed::Embedder;
use crate::engine::palace::{Drawer, PalaceId, RoomType};
use crate::engine::store::embedder_identity::{EmbedderIdentity, IdentityCheck, StampRead};
use crate::engine::store::vector::VectorStore;
use crate::engine::store::{kg::KnowledgeGraph, vector::UsearchStore};

const TEXT: &str = "the kettle is in the left cupboard";

/// A mock embedder that reports `id`; a different `model` reverses the
/// vector, so two models give two different vectors for one text.
struct IdEmbedder {
    id: EmbedderIdentity,
    fail: AtomicBool,
    calls: AtomicUsize,
    inner: MockEmbedder,
}

impl IdEmbedder {
    fn new(model: &str, int8: bool) -> Self {
        Self {
            id: EmbedderIdentity::new(model, 384, int8),
            fail: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            inner: MockEmbedder::new(384),
        }
    }
    fn failing(model: &str) -> Self {
        Self {
            fail: AtomicBool::new(true),
            ..Self::new(model, false)
        }
    }
    async fn vector(&self, text: &str) -> Vec<f32> {
        let mut v = self.embed_batch(&[text.to_string()]).await.expect("embed");
        v.pop().expect("one vector")
    }
}

#[async_trait]
impl Embedder for IdEmbedder {
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            anyhow::bail!("simulated embedder outage");
        }
        let mut out = self.inner.embed_batch(texts).await?;
        if self.id.model != "model-a" {
            out.iter_mut().for_each(|v| v.reverse());
        }
        Ok(out)
    }
    fn dimension(&self) -> usize {
        384
    }
    fn identity(&self) -> Option<EmbedderIdentity> {
        Some(self.id.clone())
    }
}

/// A handle on a temp dir with one drawer, embedded and stamped by `model-a`.
async fn stamped_handle(dir: &std::path::Path) -> (PalaceHandle, Uuid) {
    seed_shared_embedder_with_mock();
    let vs = UsearchStore::new(dir.join("idx.usearch"), 384).expect("vectors");
    let kg = KnowledgeGraph::open(&dir.join("kg.db")).expect("kg");
    // Unique per handle: the rebuild-embedder seam is keyed by palace id.
    let palace = PalaceId::new(format!("identity-12271-{}", Uuid::new_v4()));
    let mut handle = PalaceHandle::new(palace, String::new(), vs, kg);
    handle.data_dir = Some(dir.to_path_buf());
    let drawer = Drawer::new(Uuid::new_v4(), TEXT);
    let id = drawer.id;
    handle.add_drawer(drawer);
    let report = handle
        .rebuild_vectors(&IdEmbedder::new("model-a", false))
        .await
        .expect("initial build");
    assert_eq!(report.reembedded, 1);
    (handle, id)
}

/// The best vector hit's drawer and score for `query`.
async fn top(handle: &PalaceHandle, query: &[f32]) -> Option<(Uuid, f32)> {
    let hits = handle.vector_store.search(query, 3).await.expect("search");
    hits.first().map(|h| (h.drawer_id, h.score))
}

/// AC2: a same-dimension model change blocks vector recall and schedules a
/// rebuild; the rebuild writes the new stamp and clears the block.
#[tokio::test]
async fn a_same_dimension_model_change_blocks_then_rebuilds() {
    let dir = tempfile::tempdir().expect("tmp");
    let (handle, id) = stamped_handle(dir.path()).await;
    let b = IdEmbedder::new("model-b", false);
    let (check, spawned) = handle.check_embedder_identity(b.identity());
    assert!(check.blocks_vectors(), "{check:?}");
    assert!(spawned, "a blocked writable palace schedules a rebuild");
    assert!(handle.vector_store.identity_blocked());
    assert_eq!(top(&handle, &b.vector(TEXT).await).await, None, "blocked");

    let report = handle.rebuild_vectors(&b).await.expect("rebuild");
    assert_eq!(report.stamp, b.identity());
    assert!(!handle.vector_store.identity_blocked());
    assert_eq!(
        handle.vector_store.read_stamp(),
        StampRead::Stamped(b.id.clone())
    );
    let (hit, score) = top(&handle, &b.vector(TEXT).await).await.expect("hit");
    assert_eq!(hit, id);
    assert!(score > 0.99, "served the rebuilt vector: {score}");
}

/// Owner ruling Dbj: a precision-only change warns and does not block.
#[tokio::test]
async fn a_precision_only_change_warns_and_does_not_block() {
    let dir = tempfile::tempdir().expect("tmp");
    let (handle, id) = stamped_handle(dir.path()).await;
    let int8 = IdEmbedder::new("model-a", true);
    let (check, spawned) = handle.check_embedder_identity(int8.identity());
    assert!(matches!(check, IdentityCheck::Mismatch { .. }), "{check:?}");
    assert!(!check.blocks_vectors());
    assert!(!spawned);
    assert!(!handle.vector_store.identity_blocked());
    assert_eq!(
        top(&handle, &int8.vector(TEXT).await).await.map(|t| t.0),
        Some(id)
    );
}

/// A palace with vectors and no stamp is not blocked.
#[tokio::test]
async fn an_absent_stamp_does_not_block() {
    seed_shared_embedder_with_mock();
    let dir = tempfile::tempdir().expect("tmp");
    let vs = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("vectors");
    let kg = KnowledgeGraph::open(&dir.path().join("kg.db")).expect("kg");
    let handle = PalaceHandle::new(PalaceId::new("unstamped"), String::new(), vs, kg);
    let a = IdEmbedder::new("model-a", false);
    let id = Uuid::new_v4();
    handle
        .vector_store
        .upsert(id, a.vector(TEXT).await)
        .await
        .expect("upsert");
    let (check, spawned) = handle.check_embedder_identity(a.identity());
    assert_eq!(check, IdentityCheck::Unknown);
    assert!(!spawned && !handle.vector_store.identity_blocked());
    assert_eq!(
        top(&handle, &a.vector(TEXT).await).await.map(|t| t.0),
        Some(id)
    );
}

/// Fail closed: a rebuild whose embedder fails leaves the block, the old
/// stamp and the old vectors.
#[tokio::test]
async fn a_failed_rebuild_keeps_the_block_and_the_old_vectors() {
    let dir = tempfile::tempdir().expect("tmp");
    let (handle, id) = stamped_handle(dir.path()).await;
    let a = IdEmbedder::new("model-a", false);
    let _ = handle.check_embedder_identity(Some(EmbedderIdentity::new("model-b", 384, false)));
    assert!(handle.vector_store.identity_blocked());
    let err = handle
        .rebuild_vectors(&IdEmbedder::failing("model-b"))
        .await
        .expect_err("the embedder fails");
    assert!(
        format!("{err:#}").contains("no vector was replaced"),
        "{err:#}"
    );
    assert!(handle.vector_store.identity_blocked(), "block stays");
    assert_eq!(
        handle.vector_store.read_stamp(),
        StampRead::Stamped(a.id.clone())
    );
    // Back on model-a the old vector is served unchanged.
    let _ = handle.check_embedder_identity(a.identity());
    let (hit, score) = top(&handle, &a.vector(TEXT).await).await.expect("hit");
    assert_eq!(hit, id);
    assert!(score > 0.99, "old vector intact: {score}");
}

/// AC2: a forced re-embed replaces vectors that were not missing.
#[tokio::test]
async fn forced_reembed_replaces_vectors_that_were_not_missing() {
    let dir = tempfile::tempdir().expect("tmp");
    let (handle, id) = stamped_handle(dir.path()).await;
    assert!(
        handle.embed_health().missing_vector_ids.is_empty(),
        "nothing missing"
    );
    let a = IdEmbedder::new("model-a", false);
    let b = IdEmbedder::new("model-b", false);
    let report = handle.rebuild_vectors(&b).await.expect("forced");
    assert_eq!((report.reembedded, report.rows), (1, 1));
    let (_, score_b) = top(&handle, &b.vector(TEXT).await).await.expect("b hit");
    assert!(score_b > 0.99);
    let old = top(&handle, &a.vector(TEXT).await).await;
    assert!(
        old.is_none_or(|(h, s)| h != id || s < 0.99),
        "old vector gone: {old:?}"
    );
}

/// A palace opened before the embedder was ready is checked by its first recall.
#[tokio::test]
async fn the_first_recall_checks_a_palace_opened_before_the_embedder() {
    let dir = tempfile::tempdir().expect("tmp");
    drop(stamped_handle(dir.path()).await);
    // A fresh store on the same file has run no check yet.
    let vs = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("vectors");
    let kg = KnowledgeGraph::open(&dir.path().join("kg.db")).expect("kg");
    let handle = PalaceHandle::new(PalaceId::new("first-use"), String::new(), vs, kg);
    assert!(!handle.vector_store.identity_gate().is_checked());
    let b = IdEmbedder::new("model-b", false);
    let _ = super::layers::recall(&handle, &b, "kettle", 3)
        .await
        .expect("recall");
    assert!(handle.vector_store.identity_gate().is_checked());
    assert!(handle.vector_store.identity_blocked());
}

/// AC1: a palace checked against an identity-bearing embedder is stamped by
/// its first remember, in the same write transaction.
#[tokio::test]
async fn the_first_remember_into_a_fresh_palace_stamps_it() {
    seed_shared_embedder_with_mock();
    let dir = tempfile::tempdir().expect("tmp");
    let (_palace, handle) = super::tests::open_disk_palace(dir.path(), "fresh-12271");
    let a = IdEmbedder::new("model-a", false);
    let (check, _) = handle.check_embedder_identity(a.identity());
    assert_eq!(check, IdentityCheck::Unknown);
    assert_eq!(handle.vector_store.read_stamp(), StampRead::Absent);
    handle
        .remember(TEXT.into(), RoomType::General, vec![], 0.5)
        .await
        .expect("remember");
    assert_eq!(
        handle.vector_store.read_stamp(),
        StampRead::Stamped(a.id.clone())
    );
}

/// AC1: a palace opened before the embedder was ready, whose first vector
/// write goes through the deferred embed lane, is stamped by that write and
/// its rows record their precision.
#[tokio::test]
async fn the_first_deferred_embed_into_a_fresh_palace_stamps_it() {
    let dir = tempfile::tempdir().expect("tmp");
    let vs = UsearchStore::new(dir.path().join("idx.usearch"), 384).expect("vectors");
    let kg = KnowledgeGraph::open(&dir.path().join("kg.db")).expect("kg");
    let mut handle = PalaceHandle::new(PalaceId::new("deferred-12271"), String::new(), vs, kg);
    handle.data_dir = Some(dir.path().to_path_buf());
    let drawer = Drawer::new(Uuid::new_v4(), TEXT);
    let id = drawer.id;
    handle.add_drawer(drawer);
    assert!(!handle.vector_store.identity_gate().is_checked());
    let a = IdEmbedder::new("model-a", false);
    let stamp = a.id.clone();
    let embedder: Arc<dyn Embedder + Send + Sync> = Arc::new(a);
    super::deferred_embed::embed_store_or_record(
        &handle.deferred_embed_ctx(),
        &embedder,
        id,
        TEXT,
        &super::deferred_embed::RetryPolicy::instant(1),
    )
    .await;
    assert_eq!(
        handle.vector_store.read_stamp(),
        StampRead::Stamped(stamp.clone())
    );
    let census = handle.vector_store.precision_census().expect("census");
    assert_eq!(
        census.counts.keys().collect::<Vec<_>>(),
        vec![&stamp.precision],
        "every row records the active precision"
    );
    assert_eq!(census.unrecorded, 0);
}

/// #9487: a rebuild behind a parked insert gate fails within the op budget,
/// keeps the block, the old stamp and the old rows, and frees the rebuild
/// permit for another palace.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // #12271: holding the parked insert gate is the point
async fn a_rebuild_behind_a_parked_insert_gate_fails_within_the_budget() {
    use crate::engine::store::hnsw_store::op_budget::op_budget_error;
    let (dir_a, dir_b) = (
        tempfile::tempdir().expect("a"),
        tempfile::tempdir().expect("b"),
    );
    let (wedged, id) = stamped_handle(dir_a.path()).await;
    let (other, _) = stamped_handle(dir_b.path()).await;
    let (a, b) = (
        IdEmbedder::new("model-a", false),
        IdEmbedder::new("model-b", false),
    );
    let _ = wedged.vector_store.check_identity("wedged", b.identity());
    assert!(wedged.vector_store.identity_blocked());
    let store = wedged.vector_store.clone();
    store
        .op_breaker()
        .set_budget_for_test(std::time::Duration::from_millis(300));
    let outcome = {
        let _parked = store.hnsw_for_test().park_insert_gate_for_test();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            wedged.rebuild_vectors(&b),
        )
        .await
    };
    let err = outcome
        .expect("the rebuild must fail at the op budget, not hang")
        .expect_err("the insert gate is parked");
    assert!(op_budget_error(&*err).is_some(), "{err:#}");
    assert!(wedged.vector_store.identity_blocked(), "block stays");
    assert_eq!(
        wedged.vector_store.read_stamp(),
        StampRead::Stamped(a.id.clone())
    );
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        other.rebuild_vectors(&b),
    )
    .await
    .expect("the permit was released")
    .expect("another palace rebuilds");
    assert_eq!(report.stamp, b.identity());
    drop((wedged, store));
    let reopened = UsearchStore::new(dir_a.path().join("idx.usearch"), 384).expect("reopen");
    let hits = reopened
        .search(&a.vector(TEXT).await, 3)
        .await
        .expect("search");
    let best = hits.first().expect("old row served");
    assert_eq!(best.drawer_id, id);
    assert!(best.score > 0.99, "old vector intact: {}", best.score);
}

/// Wait, bounded, until no background identity rebuild runs on `handle`.
async fn settle(handle: &PalaceHandle) {
    for _ in 0..1500 {
        if !handle.identity_rebuild_running() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the background rebuild did not finish within 30 s");
}

/// A failed background rebuild is retried by a recall once its backoff has
/// passed, and not before; the retry, run by an embedder that reports an
/// identity, clears the block and serves the rebuilt vectors.
#[tokio::test]
async fn a_recall_after_the_backoff_retries_a_failed_rebuild() {
    let dir = tempfile::tempdir().expect("tmp");
    let (handle, id) = stamped_handle(dir.path()).await;
    let rebuilder = Arc::new(IdEmbedder::failing("model-b"));
    super::identity_rebuild::set_rebuild_embedder_for_test(&handle.id, rebuilder.clone());
    let b = IdEmbedder::new("model-b", false);
    let (_, spawned) = handle.check_embedder_identity(b.identity());
    assert!(spawned, "the block schedules a rebuild");
    settle(&handle).await;
    assert_eq!(
        rebuilder.calls.load(Ordering::SeqCst),
        1,
        "one drawer embedded"
    );
    assert!(
        handle.vector_store.identity_blocked(),
        "the failure keeps the block"
    );

    // Inside the backoff a recall schedules nothing.
    super::layers::recall(&handle, &b, "kettle", 3)
        .await
        .expect("recall");
    settle(&handle).await;
    assert_eq!(rebuilder.calls.load(Ordering::SeqCst), 1, "no retry yet");

    rebuilder.fail.store(false, Ordering::SeqCst);
    handle
        .vector_store
        .identity_gate()
        .expire_rebuild_backoff_for_test();
    super::layers::recall(&handle, &b, "kettle", 3)
        .await
        .expect("recall");
    settle(&handle).await;
    assert_eq!(
        rebuilder.calls.load(Ordering::SeqCst),
        2,
        "the recall retried"
    );
    assert!(
        !handle.vector_store.identity_blocked(),
        "the retry cleared the block"
    );
    assert_eq!(
        handle.vector_store.read_stamp(),
        StampRead::Stamped(b.id.clone())
    );
    let (hit, score) = top(&handle, &b.vector(TEXT).await).await.expect("hit");
    assert_eq!(hit, id);
    assert!(score > 0.99, "served the rebuilt vector: {score}");
}
