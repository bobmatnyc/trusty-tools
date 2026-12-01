//! Tests for the #12271 embedder stamp, identity check and precision census.
//!
//! Why: each behaviour here was absent before #12271 — no stamp was written,
//! no comparison existed, and no vector row carried a precision.
//! What: the comparison table, the stamp round trip through the vector redb,
//! the one-transaction replacement, and mixed-precision detection.
//! Test: this file IS the tests.

use std::collections::HashSet;

use uuid::Uuid;

use super::embedder_identity::{EmbedderIdentity, IdentityCheck, StampRead};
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
