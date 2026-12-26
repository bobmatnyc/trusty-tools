//! Unit tests for the `UsearchStore` / `VectorStore` surface.
//!
//! Why: split out of `vector.rs` for the same reason as
//! `hnsw_store/tests.rs` — the 500-SLOC production cap (#610) counts inline
//! test modules, and `vector.rs` reached 526 with the #5005 audit delegates
//! added. A child module keeps access to the module-private helpers the tests
//! already used.
//! What: everything that used to live in `#[cfg(test)] mod tests` inline.
//! Test: this file IS the tests.

use super::*;
use tempfile::tempdir;

fn unit_vec(dim: usize, seed: u32) -> Vec<f32> {
    let raw: Vec<f32> = (0..dim).map(|i| ((i as u32 + seed) as f32) + 1.0).collect();
    let norm: f32 = raw.iter().map(|x| x * x).sum::<f32>().sqrt();
    raw.into_iter().map(|x| x / norm).collect()
}

#[tokio::test]
async fn upsert_then_search_returns_same_vector_at_rank_0() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let id = Uuid::new_v4();
    let v = unit_vec(384, 0);

    store.upsert(id, v.clone()).await.unwrap();
    let hits = store.search(&v, 1).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].drawer_id, id);
    assert!(hits[0].score >= 0.99, "score was {}", hits[0].score);
}

#[tokio::test]
async fn remove_clears_vector() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let id = Uuid::new_v4();
    let v = unit_vec(384, 7);
    store.upsert(id, v.clone()).await.unwrap();
    store.remove(id).await.unwrap();

    let hits = store.search(&v, 5).await.unwrap();
    assert!(
        !hits.iter().any(|h| h.drawer_id == id),
        "removed id still present in results"
    );
}

#[tokio::test]
async fn persist_and_reload() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.usearch");
    let id = Uuid::new_v4();
    let v = unit_vec(384, 13);
    {
        let store = UsearchStore::new(path.clone(), 384).unwrap();
        store.upsert(id, v.clone()).await.unwrap();
    }
    let store2 = UsearchStore::new(path, 384).unwrap();
    let hits = store2.search(&v, 1).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].drawer_id, id);
    assert!(hits[0].score >= 0.99, "score was {}", hits[0].score);
}

/// Why: Issue #51 — `compact_orphans` must remove only the vectors
/// whose drawer UUIDs are absent from the supplied valid set, and must
/// persist the change so a subsequent reload doesn't resurrect the
/// orphans.
/// What: Insert three vectors, mark one as valid, run compaction,
/// then assert (a) total_checked counts all three, (b) two were
/// removed, and (c) reopening the store from disk shows only the
/// kept vector.
/// Test: This test itself is the verification.
#[tokio::test]
async fn compact_orphans_removes_only_missing_ids() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.usearch");
    let store = UsearchStore::new(path.clone(), 384).unwrap();

    let keep = Uuid::new_v4();
    let drop_a = Uuid::new_v4();
    let drop_b = Uuid::new_v4();
    store.upsert(keep, unit_vec(384, 1)).await.unwrap();
    store.upsert(drop_a, unit_vec(384, 2)).await.unwrap();
    store.upsert(drop_b, unit_vec(384, 3)).await.unwrap();

    let mut valid = HashSet::new();
    valid.insert(keep);
    let res = store.compact_orphans(&valid).unwrap();
    assert_eq!(res.total_checked, 3);
    assert_eq!(res.orphans_removed, 2);
    assert_eq!(res.index_size_before, 3);
    assert_eq!(res.index_size_after, 1);

    // Reopen from disk — the compacted state must survive.
    drop(store);
    let reopened = UsearchStore::new(path, 384).unwrap();
    let ids = reopened.all_ids();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], keep);
}

/// Why: Search results must round-trip the full UUID (not a truncated
/// or zero-padded form), so dedup across L1/L2 doesn't silently fail.
/// What: Upsert a vector under a fresh `Uuid::new_v4`, search for it,
/// and assert the returned `drawer_id` matches the input bit-for-bit.
/// Test: This test itself is the verification.
#[tokio::test]
async fn upsert_then_l1_l2_no_duplicate() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let id = Uuid::new_v4();
    let v = unit_vec(384, 42);

    store.upsert(id, v.clone()).await.unwrap();
    let hits = store.search(&v, 1).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].drawer_id, id,
        "search must return the full original UUID"
    );
}

/// Why: `reset` must wipe the index so the next search returns
/// nothing — the dream cycle relies on this to safely rebuild from
/// drawers.
/// What: Insert two vectors, reset, then search; expect an empty
/// result.
/// Test: This test itself is the verification.
#[tokio::test]
async fn reset_clears_index() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    store
        .upsert(Uuid::new_v4(), unit_vec(384, 1))
        .await
        .unwrap();
    store
        .upsert(Uuid::new_v4(), unit_vec(384, 2))
        .await
        .unwrap();
    assert!(store.index_size() >= 2);

    store.reset().unwrap();
    assert_eq!(store.index_size(), 0);

    let hits = store.search(&unit_vec(384, 1), 5).await.unwrap();
    assert!(hits.is_empty(), "search after reset should be empty");
}

/// Why (#6376): `index_size` degrades every read failure to `0`, so a
/// health/metrics caller that uses it cannot tell a broken index apart from
/// an empty one. `try_index_size` exists to hand that caller the raw error.
/// What: Seeds one vector and confirms both methods agree on `1`, then
/// deletes the `VECTORS` table out from under the open store so every later
/// `HnswStore::len` read fails with redb's `TableDoesNotExist`. Asserts
/// `try_index_size` surfaces that error while `index_size` still reports
/// `0` — the confusion the new method removes.
/// Test: this test.
#[tokio::test]
async fn try_index_size_surfaces_a_read_error_where_index_size_reports_zero() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    store
        .upsert(Uuid::new_v4(), unit_vec(384, 3))
        .await
        .unwrap();
    assert_eq!(store.try_index_size().unwrap(), 1);
    assert_eq!(store.index_size(), 1);

    // Break the read at its source: drop the table `HnswStore::len` opens.
    // The store keeps its handle to the same `Database`, so the next read
    // fails rather than observing an empty index.
    {
        let wtx = store.db_state.db.begin_write().unwrap();
        assert!(
            wtx.delete_table(crate::engine::store::kg_store::VECTORS)
                .unwrap(),
            "VECTORS table should have existed before this test deleted it"
        );
        wtx.commit().unwrap();
    }

    let err = store
        .try_index_size()
        .expect_err("a failed table read must surface as Err, never as a count");
    assert_eq!(
        store.index_size(),
        0,
        "index_size keeps degrading the same failure to 0 — the reason \
         try_index_size exists (error was: {err:#})"
    );
}

// -- Issue #59 / #1152: cross-process lock + snapshot fallback -------------
// `UsearchStore::new` uses `OpenIntent::ReadOnlyClient` so that when another
// process holds the redb exclusive lock, we fall back to a read-only snapshot
// (issue #59 behaviour). Writes against that snapshot are rejected via
// `READ_ONLY_ERROR_MSG`. The issue #1152 guard is enforced at the daemon
// level (`single_instance_check` in main.rs), not at the storage layer.

/// Why (issue #59 / #1152): `UsearchStore::new` uses
/// `OpenIntent::ReadOnlyClient` — when a cross-process lock conflict occurs
/// (another daemon holds the file), the caller gets a read-only snapshot
/// handle rather than an error. Writes are rejected via `READ_ONLY_ERROR_MSG`
/// so silent divergence is impossible.
/// What: Seeds the vector file, drops the store so the cache expires, holds
/// the redb file lock with a raw handle, then asserts the second
/// `UsearchStore::new` SUCCEEDS in snapshot (read-only) mode.
/// Test: this test.
#[tokio::test]
async fn vector_open_on_locked_file_returns_snapshot_handle() {
    let dir = tempdir().unwrap();
    let logical = dir.path().join("test.usearch");

    // Populate and drop so the cache entry expires.
    {
        let primary = UsearchStore::new(logical.clone(), 384).unwrap();
        primary
            .upsert(Uuid::new_v4(), unit_vec(384, 1))
            .await
            .unwrap();
    }

    // Hold the redb file lock with a raw `Database::create`.
    let redb_path = redb_path_for(&logical);
    let _live = redb::Database::create(&redb_path).expect("lock vector redb");

    // ReadOnlyClient open must succeed via snapshot fallback.
    let result = UsearchStore::new(logical.clone(), 384);
    assert!(
        result.is_ok(),
        "ReadOnlyClient open on locked vector redb must succeed via snapshot fallback"
    );
    let snap = result.expect("should be Ok");
    assert!(
        snap.is_read_only(),
        "snapshot store must report is_read_only()"
    );
}

/// Why (issue #1487): the HTTP daemon opens the vector store with
/// `OpenIntent::Writer`. When a second live instance already holds the
/// redb write lock, the Writer open MUST fail loud (after the bounded
/// handoff window) and MUST NOT return a read-only snapshot handle —
/// otherwise every `upsert`/`remove` would be silently rejected for the
/// daemon's lifetime (the original bug).
/// What: Seeds the vector file, drops the store so the cache expires,
/// holds the redb file lock with a raw handle, then calls
/// `UsearchStore::new_with_intent(.., Writer)`. The call must return `Err`
/// naming the lock conflict — never an `Ok` snapshot handle.
/// Test: this test.
#[tokio::test]
async fn writer_intent_open_fails_loud_on_locked_vector_file() {
    let dir = tempdir().unwrap();
    let logical = dir.path().join("test.usearch");

    // Populate and drop so the cache entry expires.
    {
        let primary = UsearchStore::new(logical.clone(), 384).unwrap();
        primary
            .upsert(Uuid::new_v4(), unit_vec(384, 1))
            .await
            .unwrap();
    }

    // Hold the redb file lock with a raw `Database::create`.
    let redb_path = redb_path_for(&logical);
    let _live = redb::Database::create(&redb_path).expect("lock vector redb");

    // Writer open must fail loud, never snapshot.
    let result = UsearchStore::new_with_intent(logical.clone(), 384, OpenIntent::Writer);
    // Match rather than `unwrap_err()` so we don't require UsearchStore: Debug.
    let err = match result {
        Ok(_) => panic!(
            "Writer open on a locked vector redb must fail loud, not return a snapshot handle"
        ),
        Err(e) => e,
    };
    // Use the alternate `{:#}` form so the full anyhow context chain
    // (the `open_or_get_cached_db` wrapper + the root lock message) is
    // rendered, not just the outermost context line.
    let msg = format!("{err:#}");
    assert!(
        msg.contains("still locked") || msg.contains("write access"),
        "Writer error must name the lock conflict; got: {msg}"
    );
}

/// Why (issue #59): `upsert` and `remove` on a snapshot handle must
/// return an error that includes the read-only sentinel text so callers
/// see actionable guidance. This tests the storage-layer write guard
/// independently of the daemon-level `single_instance_check`.
/// What: Seeds a vector file, drops the store so the cache expires,
/// holds the lock, opens a snapshot handle, then asserts both write
/// methods Err with the expected message, and `upsert_chunks` with the
/// typed `HnswStoreError::ReadOnly` (#9278 M2).
/// Test: this test — `vector_writes_rejected_on_snapshot`.
#[tokio::test]
async fn vector_writes_rejected_on_snapshot() {
    let dir = tempdir().unwrap();
    let logical = dir.path().join("test.usearch");

    // Populate and drop so the cache entry expires.
    {
        let primary = UsearchStore::new(logical.clone(), 384).unwrap();
        primary
            .upsert(Uuid::new_v4(), unit_vec(384, 1))
            .await
            .unwrap();
    }

    // Hold the lock so the next open takes the snapshot path.
    let redb_path = redb_path_for(&logical);
    let _live = redb::Database::create(&redb_path).expect("lock vector redb");

    let snap = UsearchStore::new(logical.clone(), 384).expect("snapshot open must succeed");
    assert!(snap.is_read_only());

    // upsert must fail with read-only guidance.
    let err = snap
        .upsert(Uuid::new_v4(), unit_vec(384, 99))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("read-only"),
        "upsert on snapshot must mention read-only, got: {msg}"
    );

    // remove must fail with read-only guidance.
    let err = snap.remove(Uuid::new_v4()).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("read-only"),
        "remove on snapshot must mention read-only, got: {msg}"
    );

    // #9278 M2 (#9910): the typed chunk write refuses with `ReadOnly`, and its
    // text is the canonical constant.
    let err = snap
        .upsert_chunks(Uuid::new_v4(), vec![unit_vec(384, 98)])
        .await
        .expect_err("a snapshot refuses a chunk write");
    assert!(matches!(err, HnswStoreError::ReadOnly), "{err:?}");
    assert_eq!(err.to_string(), READ_ONLY_ERROR_MSG);
}

/// Why (issue #59): reads must succeed on a snapshot handle — the
/// snapshot is a point-in-time copy of the live file and must be
/// searchable.
/// What: Seeds one vector, drops, acquires lock, opens snapshot,
/// searches, and asserts the seeded id is returned at rank 0.
/// Test: this test — `vector_remove_rejected_on_snapshot` (search
/// path — the symmetric read-succeeds counterpart).
#[tokio::test]
async fn vector_remove_rejected_on_snapshot() {
    let dir = tempdir().unwrap();
    let logical = dir.path().join("test.usearch");
    let id = Uuid::new_v4();
    let v = unit_vec(384, 5);

    // Seed then drop so cache expires.
    {
        let primary = UsearchStore::new(logical.clone(), 384).unwrap();
        primary.upsert(id, v.clone()).await.unwrap();
    }

    // Hold the lock.
    let redb_path = redb_path_for(&logical);
    let _live = redb::Database::create(&redb_path).expect("lock vector redb");

    let snap = UsearchStore::new(logical.clone(), 384).expect("snapshot open must succeed");
    assert!(snap.is_read_only());

    // Search (read) must succeed and return the seeded vector.
    let hits = snap.search(&v, 1).await.unwrap();
    assert_eq!(
        hits.len(),
        1,
        "search on snapshot must return seeded vector"
    );
    assert_eq!(hits[0].drawer_id, id);

    // remove must be rejected.
    let err = snap.remove(id).await.unwrap_err();
    assert!(
        err.to_string().contains("read-only"),
        "remove on snapshot must be rejected"
    );
}

/// #8314: a palace reopen must not wait on a stuck vector write.
///
/// Why: the daemon reopens a palace on a READ (`open_palace` after an LRU or
/// idle eviction), and the reopen shares the cached `Database` with the live
/// handle. Before the fix `HnswStore::open_with_mode` ran two write
/// transactions on every open, so a write transaction that never finished
/// parked the reopen — and the read behind it — forever.
/// What: holds an uncommitted vector write on the live handle's database, then
/// reopens the same store on another thread and searches it. The reopen must
/// finish inside a bound and return the last COMMITTED vector; the held
/// write's row must stay invisible, and aborting it must leave nothing behind.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_behind_a_stuck_vector_write_still_reads() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("test.usearch");
    let committed = Uuid::new_v4();
    let v = unit_vec(384, 21);
    let live = UsearchStore::new_with_intent(path.clone(), 384, OpenIntent::Writer).unwrap();
    live.upsert(committed, v.clone()).await.unwrap();

    // The stuck writer: an open write transaction holding an uncommitted row.
    let db = live.db_state.db.clone();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let stuck = std::thread::spawn(move || {
        let wtx = db.begin_write().unwrap();
        {
            let mut keys = wtx.open_table(VECTOR_KEYS_FOR_TEST).unwrap();
            keys.insert("uncommitted-drawer", 9_999_u64).unwrap();
        }
        held_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        drop(wtx); // abort: never committed
    });
    held_rx.recv().unwrap();

    let reopen_path = path.clone();
    let query = v.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = UsearchStore::new_with_intent(reopen_path, 384, OpenIntent::Writer)
            .and_then(|s| Ok(s.inner.search(&query, 5)?));
        let _ = done_tx.send(outcome);
    });
    let outcome = done_rx.recv_timeout(std::time::Duration::from_secs(5));
    release_tx.send(()).unwrap();
    stuck.join().unwrap();

    let hits = outcome
        .expect("reopen blocked behind the stuck vector write (#8314)")
        .expect("reopen and search succeed");
    let want = committed.to_string();
    assert_eq!(hits.first().map(|h| h.0.as_str()), Some(want.as_str()));
    assert!(hits.iter().all(|h| h.0 != "uncommitted-drawer"));
    let keys = live.inner.all_keys().unwrap();
    assert!(
        !keys.iter().any(|k| k == "uncommitted-drawer"),
        "an aborted write left a row behind"
    );
}

/// #9278 T3b-1 (M1): a vector open of an incompatible redb file returns
/// `HnswStoreError::Other`, and the retry classifier still sees the refusal.
/// Test: itself.
#[test]
fn hnsw_other_boxing_an_incompatible_format_file_is_seen_by_is_incompatible_format_refusal() {
    use crate::engine::store::concurrent_open::is_incompatible_format_refusal;
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("x.usearch.redb"), [0xABu8; 4096]).unwrap();
    let err = UsearchStore::new(dir.path().join("x.usearch"), 384)
        .err()
        .expect("an incompatible vector file is refused");
    assert!(matches!(err, HnswStoreError::Other(_)), "{err:?}");
    let err = anyhow::Error::from(err).context("open vector store");
    assert!(is_incompatible_format_refusal(&err), "{err:#}");
}

/// #9278 T3b-1 (M1, #9914 MEDIUM): both classifiers find a refusal boxed in
/// any wrapper's `Other`, a root `KgError::Palace` with no context included,
/// and one wrapper inside another; a plain error is neither.
/// Test: itself.
#[test]
fn a_refusal_boxed_in_any_wrapper_other_is_seen_by_both_classifiers() {
    use crate::engine::share::ShareError;
    use crate::engine::store::concurrent_open::is_incompatible_format_refusal;
    use crate::engine::store::kg::{KgError, KnowledgeGraph};
    use crate::engine::store::palace_format::is_format_refusal;
    use crate::engine::store::palace_store::PalaceStoreError;
    let too_new = || PalaceStoreError::FormatTooNew {
        palace: "p".into(),
        found: 3,
        supported: 2,
    };
    let kg_palace = || anyhow::Error::from(KgError::Palace(too_new()));
    let dir = tempdir().unwrap();
    let bad = dir.path().join("bad.redb");
    std::fs::write(&bad, [0xABu8; 4096]).unwrap();
    let refused = || anyhow::Error::from(KnowledgeGraph::open(&bad).err().expect("refused"));

    let hnsw = HnswStoreError::from_internal(kg_palace());
    assert!(matches!(hnsw, HnswStoreError::Other(_)), "{hnsw:?}");
    assert!(is_format_refusal(&anyhow::Error::from(hnsw)));
    // The #9914 MEDIUM: a root, context-free `KgError::Palace` in `ShareError::Other`.
    let share = ShareError::from_internal(kg_palace());
    assert!(matches!(share, ShareError::Other(_)), "{share:?}");
    assert!(is_format_refusal(&anyhow::Error::from(share)));
    let kg = KgError::from_internal(anyhow::Error::from(HnswStoreError::Palace(too_new())));
    assert!(matches!(kg, KgError::Other(_)), "{kg:?}");
    assert!(is_format_refusal(&anyhow::Error::from(kg)));
    let nested = anyhow::Error::from(HnswStoreError::from_internal(kg_palace())).context("write");
    let share = ShareError::from_internal(nested);
    assert!(
        matches!(share, ShareError::Hnsw(HnswStoreError::Other(_))),
        "{share:?}"
    );
    assert!(is_format_refusal(&anyhow::Error::from(share)));

    let hnsw = HnswStoreError::from_internal(refused());
    assert!(is_incompatible_format_refusal(&anyhow::Error::from(hnsw)));
    let share = ShareError::from_internal(anyhow::Error::from(HnswStoreError::from_internal(
        refused(),
    )));
    assert!(is_incompatible_format_refusal(&anyhow::Error::from(share)));

    let plain = anyhow::Error::from(HnswStoreError::from_internal(anyhow::anyhow!("boom")));
    assert!(!is_format_refusal(&plain) && !is_incompatible_format_refusal(&plain));
}

use crate::engine::store::kg_store::VECTOR_KEYS as VECTOR_KEYS_FOR_TEST;

// #9275: `{uuid}#n` chunk rows read as one drawer.
#[path = "chunk_tests.rs"]
mod chunk_tests;

/// Why (#14232): an exact match is scored by its true similarity, and "no
/// vector" is an answer of its own.
#[tokio::test]
async fn similarity_by_id_matches_search_and_leaves_out_a_drawer_without_a_vector() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let query = unit_vec(384, 0);
    let (whole, split, bare) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut far = vec![0.0; 384];
    far[0] = 1.0;
    store.upsert(whole, unit_vec(384, 90)).await.unwrap();
    // The best of a split drawer's rows counts, wherever it sits.
    store
        .upsert_chunks(split, vec![far, unit_vec(384, 40)])
        .await
        .unwrap();

    let by_id = store
        .similarities(&query, &[whole, split, bare])
        .await
        .unwrap();
    let hits = store.search(&query, 10).await.unwrap();
    assert_eq!(hits.len(), 2);
    for hit in hits {
        let own = by_id[&hit.drawer_id];
        assert!(
            (own - hit.score).abs() < 1e-5,
            "{own} against {}",
            hit.score
        );
    }
    assert!(!by_id.contains_key(&bare));
}

/// Why (#14232): a query the store cannot compare is a failure, not a zero.
#[tokio::test]
async fn similarity_by_id_refuses_a_query_of_another_dimension() {
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let id = Uuid::new_v4();
    store.upsert(id, unit_vec(384, 1)).await.unwrap();
    assert!(store.similarities(&[1.0, 0.0], &[id]).await.is_err());
}

/// Why (#14232): vectors of another model give meaningless similarities, so
/// the lookup must fail rather than report them or report "no vector".
#[tokio::test]
async fn similarity_by_id_is_an_error_while_the_identity_is_blocked() {
    use crate::engine::store::embedder_identity::{EmbedderIdentity, IdentityCheck};
    let dir = tempdir().unwrap();
    let store = UsearchStore::new(dir.path().join("test.usearch"), 384).unwrap();
    let id = Uuid::new_v4();
    store.upsert(id, unit_vec(384, 1)).await.unwrap();
    store.identity_gate().record(
        IdentityCheck::Mismatch {
            stored: EmbedderIdentity::new("model-a", 384, false),
            active: EmbedderIdentity::new("model-b", 384, false),
        },
        None,
    );
    assert!(store.similarities(&unit_vec(384, 1), &[id]).await.is_err());
}
