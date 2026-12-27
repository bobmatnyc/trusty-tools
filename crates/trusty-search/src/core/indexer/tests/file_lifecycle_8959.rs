//! #8959 / #9179: a single-file write replaces the file's chunks, and file
//! writes and removals stop rebuilding the whole symbol graph per call.
//!
//! Why: `index_file` upserted by chunk id, and an id embeds the chunk's line
//! span or symbol name, so an edit that renamed a symbol left the old chunk
//! searchable beside the new one. Every `index_file` and `remove_file` also
//! ran a whole-corpus `rebuild_symbol_graph` (60 s and ~1.2 GB on a
//! 315K-chunk index).
//! What: the replace across corpus, BM25, HNSW, entities and the graph; the
//! deferred rebuild, counted; and the debounce predicate.
//! Test: `cargo test -p trusty-search -- file_lifecycle_8959`

use super::make_indexer;
use crate::core::indexer::graph_refresh::rebuild_due;
use crate::core::indexer::SearchQuery;
use crate::core::symbol_graph::SymbolMatch;

const PATH: &str = "src/zoo.rs";
const OLD: &str = "fn zebra_quokka_old() {\n    let marker = 1;\n}\n";
const NEW: &str = "fn walrus_pelican_new() {\n    let marker = 2;\n}\n";

/// Fails against origin/main (0e8496aee8) through behaviour: the old chunk
/// stays in the corpus, BM25, HNSW and the rebuilt graph, and a search for
/// its symbol returns it. Uses only APIs that exist on main.
#[tokio::test]
// #11445: reaches the index-identity file; see IDENTITY_REACHING.
#[serial_test::parallel]
async fn index_file_replaces_a_files_prior_chunks() {
    let idx = make_indexer().with_memory_words(); // #14194: reads BM25 itself.
    idx.index_file(PATH, OLD).await.expect("first write");
    let old_ids = idx.chunk_ids_for_file(PATH).await;
    assert!(!old_ids.is_empty(), "the fixture must land chunks");

    idx.index_file(PATH, NEW).await.expect("second write");
    let new_ids = idx.chunk_ids_for_file(PATH).await;
    assert!(
        new_ids.iter().any(|id| id.contains("walrus_pelican_new")),
        "the new content must land: {new_ids:?}"
    );
    assert!(
        old_ids.iter().all(|id| !new_ids.contains(id)),
        "the rewrite left the old chunk ids on the path ({old_ids:?} vs {new_ids:?})"
    );

    // Corpus: only the new content is held for the path.
    {
        let chunks = idx.chunks.read().await;
        for id in &old_ids {
            assert!(
                !chunks.contains_key(id),
                "old chunk {id} left in the corpus"
            );
        }
        assert!(
            chunks
                .values()
                .filter(|c| c.file == PATH)
                .all(|c| !c.content.contains("zebra_quokka_old")),
            "old content left in the corpus"
        );
    }
    // BM25: no document answers the old symbol.
    let bm25_hits = idx
        .bm25
        .read()
        .await
        .score_query_all("zebra_quokka_old", 10);
    assert!(
        bm25_hits.iter().all(|(id, _)| !old_ids.contains(id)),
        "old chunk still in BM25: {bm25_hits:?}"
    );
    // HNSW: the old vectors are gone.
    let store = idx.store.as_ref().expect("make_indexer wires a store");
    for id in &old_ids {
        assert!(!store.contains(id).await, "old vector {id} left in HNSW");
    }
    // Entities: the file's list names only the new symbol.
    let ents = format!("{:?}", idx.entities.read().await.get(PATH));
    assert!(
        !ents.contains("zebra_quokka_old"),
        "old entity left: {ents}"
    );

    // Search: no hit carries the old content.
    let q = SearchQuery {
        text: "zebra_quokka_old".to_string(),
        top_k: 10,
        expand_graph: false,
        compact: false,
        ..Default::default()
    };
    let results = idx.search(&q).await.expect("search");
    assert!(
        results
            .iter()
            .all(|c| !c.content.contains("zebra_quokka_old")),
        "a search returned the old content: {results:#?}"
    );

    // Symbol graph: a full rebuild over the corpus holds only the new symbol.
    idx.rebuild_symbol_graph_now().await;
    let graph = idx.symbol_graph().await;
    assert_eq!(
        graph.resolve_symbol("zebra_quokka_old"),
        SymbolMatch::NotFound
    );
    assert_ne!(
        graph.resolve_symbol("walrus_pelican_new"),
        SymbolMatch::NotFound
    );
}

/// Fails against origin/main through behaviour: blank content left the old
/// chunk in place, because the commit only ran when chunks were produced.
/// A JSON path, because blank JSON parses into zero chunks; a blank `.rs`
/// file still gets the AST chunker's whole-file fallback chunk.
#[tokio::test]
#[serial_test::parallel]
async fn index_file_with_blank_content_drops_the_files_old_chunks() {
    const JSON: &str = "config/zoo.json";
    let idx = make_indexer();
    idx.index_file(JSON, "{\"zebra_quokka_old\": 1}\n")
        .await
        .expect("first write");
    assert!(!idx.chunk_ids_for_file(JSON).await.is_empty());

    idx.index_file(JSON, "\n").await.expect("blank write");
    assert!(
        idx.chunk_ids_for_file(JSON).await.is_empty(),
        "a file rewritten blank keeps no chunks"
    );
}

/// #8959 / #9179: one `index_file` and one `remove_file` on a three-file
/// index run no full rebuild; one flush then runs exactly one and leaves the
/// graph matching the corpus. Fails with `rebuild_symbol_graph` restored in
/// either write path: the counter moves before the flush.
#[tokio::test]
#[serial_test::parallel]
async fn index_file_and_remove_file_defer_the_symbol_graph_rebuild() {
    let idx = make_indexer();
    let files = vec![
        (
            "src/a.rs".to_string(),
            "fn alpha() { beta(); }\n".to_string(),
        ),
        ("src/b.rs".to_string(), "fn beta() {}\n".to_string()),
        ("src/c.rs".to_string(), "fn gamma() {}\n".to_string()),
    ];
    idx.index_files_batch(&files).await.expect("seed batch");
    let seeded = idx.symbol_graph_full_rebuilds();
    assert!(
        !idx.symbol_graph_is_stale(),
        "a batch commit rebuilds in place"
    );

    // Removing a path the index never held leaves nothing to rebuild.
    assert_eq!(idx.remove_file("src/never.rs").await.expect("no-op"), 0);
    assert!(
        !idx.symbol_graph_is_stale(),
        "a no-op removal marks nothing"
    );

    idx.index_file("src/a.rs", "fn omega() { gamma(); }\n")
        .await
        .expect("index_file");
    let removed = idx.remove_file("src/b.rs").await.expect("remove_file");
    assert!(removed > 0, "precondition: src/b.rs had chunks");
    assert_eq!(
        idx.symbol_graph_full_rebuilds(),
        seeded,
        "a single-file write or removal must not run a whole-corpus rebuild"
    );
    assert!(idx.symbol_graph_is_stale());

    assert!(
        idx.flush_symbol_graph().await,
        "the pending writes are flushed"
    );
    assert_eq!(
        idx.symbol_graph_full_rebuilds(),
        seeded + 1,
        "one rebuild per burst"
    );
    assert!(!idx.flush_symbol_graph().await, "nothing left to flush");
    assert_eq!(idx.symbol_graph_full_rebuilds(), seeded + 1);

    // Names share no substring: `resolve_symbol` falls back to substring match.
    let graph = idx.snapshot_symbol_graph().await;
    assert_eq!(graph.resolve_symbol("alpha"), SymbolMatch::NotFound);
    assert_eq!(graph.resolve_symbol("beta"), SymbolMatch::NotFound);
    assert_ne!(graph.resolve_symbol("omega"), SymbolMatch::NotFound);
    assert_ne!(graph.resolve_symbol("gamma"), SymbolMatch::NotFound);
}

/// The debounce rule: fresh never fires; stale fires after the quiet window
/// or, under a continuous write stream, after the max wait.
#[test]
#[serial_test::parallel]
fn rebuild_due_waits_for_quiet_or_max_wait() {
    // (stale_since, last_write, now, quiet, max_wait, due)
    let cases = [
        (0, 0, 10_000, 0, 0, false),                   // fresh
        (1_000, 1_000, 1_500, 2_000, 60_000, false),   // inside the quiet window
        (1_000, 1_000, 3_000, 2_000, 60_000, true),    // quiet window elapsed
        (1_000, 60_500, 61_000, 2_000, 60_000, true),  // writes never stop: max wait
        (1_000, 60_500, 60_900, 2_000, 60_000, false), // neither bound reached
    ];
    for (stale, last, now, quiet, max, due) in cases {
        assert_eq!(
            rebuild_due(stale, last, now, quiet, max),
            due,
            "stale={stale} last={last} now={now} quiet={quiet} max={max}"
        );
    }
}

/// #9179: the real debounce constants on paused tokio time. A write every
/// second never leaves a 2 s quiet window, so only the 60 s cap fires the
/// rebuild; after it, a quiet burst rebuilds 2 s after its last write.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn continuous_writes_still_rebuild_at_the_max_wait_cap() {
    use std::time::Duration;

    use crate::core::indexer::graph_refresh::{GRAPH_REFRESH_MAX_WAIT, GRAPH_REFRESH_QUIET};

    let idx = make_indexer();
    let base = idx.symbol_graph_full_rebuilds();
    let tick = Duration::from_secs(1);

    // Write stream: one deferred write, then one ticker pass, each second.
    let mut fired_at = None;
    for second in 1..=GRAPH_REFRESH_MAX_WAIT.as_secs() + 5 {
        idx.mark_symbol_graph_stale();
        tokio::time::advance(tick).await;
        if idx
            .refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
            .await
        {
            fired_at = Some(second);
            break;
        }
    }
    assert_eq!(
        fired_at,
        Some(GRAPH_REFRESH_MAX_WAIT.as_secs()),
        "a continuous write stream must rebuild exactly at the max-wait cap"
    );
    assert_eq!(idx.symbol_graph_full_rebuilds(), base + 1);
    assert!(!idx.symbol_graph_is_stale());

    // Quiet burst: due only once 2 s pass with no write.
    idx.mark_symbol_graph_stale();
    tokio::time::advance(tick).await;
    assert!(
        !idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
            .await,
        "inside the quiet window"
    );
    tokio::time::advance(tick).await;
    assert!(
        idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
            .await,
        "the quiet window elapsed"
    );
    assert_eq!(idx.symbol_graph_full_rebuilds(), base + 2);
}

// ---------------------------------------------------------------------------
// Code-critic round on #8959 / #9179: durability, fail-closed delete, and the
// same-path write race.
// ---------------------------------------------------------------------------

/// A corpus-backed indexer under a test-unique id, so the id-keyed fault seam
/// never reaches a concurrently running test.
fn corpus_indexer(id: &str, redb: &std::path::Path) -> crate::core::indexer::CodeIndexer {
    let mut idx = crate::core::indexer::CodeIndexer::new(id, "/tmp/lifecycle-8959");
    let store = crate::core::corpus::CorpusStore::open(redb).expect("open corpus store");
    idx.set_corpus_store(std::sync::Arc::new(store));
    idx
}

/// Arms the failed-redb-delete seam for one index id; disarms on drop.
struct FailChunkDelete(String);

impl FailChunkDelete {
    fn arm(id: &str) -> Self {
        crate::core::indexer::TEST_FAIL_CHUNK_DELETE
            .lock()
            .expect("seam lock")
            .push(id.to_string());
        Self(id.to_string())
    }
}

impl Drop for FailChunkDelete {
    fn drop(&mut self) {
        if let Ok(mut f) = crate::core::indexer::TEST_FAIL_CHUNK_DELETE.lock() {
            f.retain(|id| *id != self.0);
        }
    }
}

/// #8959 finding 1: a write's deferred rebuild survives a restart inside the
/// debounce window. Fails at 35ccee8252: the stale mark lived only in memory,
/// so the reopened index booted the old persisted graph as current and never
/// rebuilt it.
#[tokio::test]
#[serial_test::parallel]
async fn a_deferred_rebuild_survives_a_reopen() {
    const ID: &str = "lifecycle-8959-reopen";
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    {
        let idx = corpus_indexer(ID, &redb);
        idx.index_files_batch(&[
            ("src/zoo.rs".to_string(), OLD.to_string()),
            (
                "src/keep.rs".to_string(),
                "fn heron_keep() {}\n".to_string(),
            ),
        ])
        .await
        .expect("seed batch persists the graph");
        idx.index_file("src/zoo.rs", NEW).await.expect("rewrite");
        assert!(idx.symbol_graph_is_stale(), "the rebuild is deferred");
        // Dropped with the rebuild still pending: no flush, no ticker.
        idx.close().await;
    }

    let idx = corpus_indexer(ID, &redb);
    idx.load_chunks_from_redb().await.expect("warm boot");
    assert!(
        idx.symbol_graph_is_stale(),
        "the reopened index must schedule the rebuild the old process owed"
    );
    assert!(
        idx.refresh_symbol_graph_if_due(std::time::Duration::ZERO, std::time::Duration::MAX)
            .await,
        "the scheduled rebuild runs on the first due tick"
    );
    let graph = idx.snapshot_symbol_graph().await;
    assert_eq!(
        graph.resolve_symbol("zebra_quokka_old"),
        SymbolMatch::NotFound,
        "the rewritten-away symbol is gone after the scheduled rebuild"
    );
    assert_ne!(
        graph.resolve_symbol("walrus_pelican_new"),
        SymbolMatch::NotFound
    );
    idx.close().await;

    // The rebuild persisted its graph and cleared the durable mark.
    let idx = corpus_indexer(ID, &redb);
    idx.load_chunks_from_redb().await.expect("second warm boot");
    assert!(!idx.symbol_graph_is_stale(), "a rebuilt graph boots fresh");
}

/// #8959: `purge_file_committed`, the no-rebuild removal the watcher rescan and the git
/// reconcile pass call per file, stamps the durable mark before it removes
/// anything. Fails with the stamp removed from `purge_file_with`: the reopened
/// index booted the old persisted graph as current and served the purged
/// file's symbol.
#[tokio::test]
#[serial_test::parallel]
async fn a_purge_without_its_rebuild_is_rebuilt_after_a_reopen() {
    const ID: &str = "lifecycle-8959-purge-reopen";
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    {
        let idx = corpus_indexer(ID, &redb);
        idx.index_files_batch(&[
            (PATH.to_string(), OLD.to_string()),
            (
                "src/keep.rs".to_string(),
                "fn heron_keep() {}\n".to_string(),
            ),
        ])
        .await
        .expect("seed batch persists the graph");
        let id = crate::core::registry::IndexId::new(ID);
        let (removed, _) = idx.purge_file_committed(&id, PATH).await.expect("purge");
        assert!(removed > 0, "the fixture must purge chunks");
        // Dropped before the caller's per-pass rebuild: a crash in the pass.
        idx.close().await;
    }

    let idx = corpus_indexer(ID, &redb);
    idx.load_chunks_from_redb().await.expect("warm boot");
    assert!(
        idx.symbol_graph_is_stale(),
        "the reopened index must schedule the rebuild the purge owed"
    );
    assert!(
        idx.refresh_symbol_graph_if_due(std::time::Duration::ZERO, std::time::Duration::MAX)
            .await
    );
    let graph = idx.snapshot_symbol_graph().await;
    assert_eq!(
        graph.resolve_symbol("zebra_quokka_old"),
        SymbolMatch::NotFound,
        "the purged file's symbol is gone after the scheduled rebuild"
    );
    assert_ne!(graph.resolve_symbol("heron_keep"), SymbolMatch::NotFound);
}

/// #8959 finding 2, error arm: a failed redb delete of the superseded ids
/// fails the write before the commit and leaves the old chunks in place, and
/// a retry then succeeds. Fails at 35ccee8252: the failure was only logged,
/// so the write answered `Ok`.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_superseded_delete_fails_the_write_and_stays_retryable() {
    const ID: &str = "lifecycle-8959-delete-err";
    let dir = tempfile::tempdir().expect("tempdir");
    let idx = corpus_indexer(ID, &dir.path().join("index.redb"));
    idx.index_file(PATH, OLD).await.expect("first write");
    let mut old_ids = idx.chunk_ids_for_file(PATH).await;
    old_ids.sort();
    assert!(!old_ids.is_empty());

    let fault = FailChunkDelete::arm(ID);
    let err = idx.index_file(PATH, NEW).await;
    assert!(
        err.is_err(),
        "a failed redb delete must fail the write, not answer Ok"
    );
    let mut held = idx.chunk_ids_for_file(PATH).await;
    held.sort();
    assert_eq!(
        held, old_ids,
        "a failed write commits nothing and keeps the old ids for a retry"
    );

    drop(fault);
    idx.index_file(PATH, NEW).await.expect("retry");
    let ids = idx.chunk_ids_for_file(PATH).await;
    assert!(ids.iter().all(|id| !old_ids.contains(id)), "{ids:?}");
    assert!(
        ids.iter().any(|id| id.contains("walrus_pelican_new")),
        "{ids:?}"
    );
}

/// #8959 finding 2, durable arm: a rewrite retried after a failed delete
/// leaves no old id in redb, so a reopen loads only the new chunks. Fails at
/// 35ccee8252: the failed write dropped the old ids from memory only, the
/// retry found nothing to remove, and the reopen loaded them back.
#[tokio::test]
#[serial_test::parallel]
async fn a_rewrite_after_a_failed_delete_leaves_no_old_ids_after_reopen() {
    const ID: &str = "lifecycle-8959-delete-reopen";
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    let old_ids = {
        let idx = corpus_indexer(ID, &redb);
        idx.index_file(PATH, OLD).await.expect("first write");
        let old_ids = idx.chunk_ids_for_file(PATH).await;
        {
            let _fault = FailChunkDelete::arm(ID);
            let _ = idx.index_file(PATH, NEW).await;
        }
        idx.index_file(PATH, NEW).await.expect("retry");
        idx.close().await;
        old_ids
    };

    let idx = corpus_indexer(ID, &redb);
    idx.load_chunks_from_redb().await.expect("warm boot");
    let ids = idx.chunk_ids_for_file(PATH).await;
    assert!(
        ids.iter().all(|id| !old_ids.contains(id)),
        "old ids came back from redb after a reopen: {ids:?}"
    );
    assert!(
        ids.iter().any(|id| id.contains("walrus_pelican_new")),
        "{ids:?}"
    );
}

/// Write `first`, fail one `removal` write on an injected redb delete, retry it
/// clean, reopen the corpus; returns the first write's ids and the ids the
/// reopened corpus holds for `path`. Asserts the failed write is an `Err`
/// that left memory unchanged, and that the retry emptied the path.
async fn fail_then_retry_removal(
    id: &str,
    path: &str,
    first: &str,
    removal: &str,
) -> (Vec<String>, Vec<crate::core::chunker::RawChunk>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let redb = dir.path().join("index.redb");
    let old_ids = {
        let idx = corpus_indexer(id, &redb);
        idx.index_file(path, first).await.expect("first write");
        let mut old_ids = idx.chunk_ids_for_file(path).await;
        old_ids.sort();
        assert!(!old_ids.is_empty(), "the fixture must land chunks");
        {
            let _fault = FailChunkDelete::arm(id);
            assert!(
                idx.index_file(path, removal).await.is_err(),
                "a failed redb delete must fail the write, not answer Ok"
            );
        }
        let mut held = idx.chunk_ids_for_file(path).await;
        held.sort();
        assert_eq!(held, old_ids, "a failed removal keeps the ids for a retry");
        idx.index_file(path, removal).await.expect("retry");
        assert!(idx.chunk_ids_for_file(path).await.is_empty());
        idx.close().await;
        old_ids
    };
    let idx = corpus_indexer(id, &redb);
    idx.load_chunks_from_redb().await.expect("warm boot");
    let held: Vec<_> = idx
        .chunks
        .read()
        .await
        .values()
        .filter(|c| c.file == path)
        .cloned()
        .collect();
    (old_ids, held)
}

/// #8959, `index_file`'s tombstone arm: a failed redb delete fails the write
/// and a retry removes the ids for good. Fails with the arm on the warn-only
/// removal: the write answered `Ok` and the reopen loaded the old ids back.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_tombstone_delete_fails_the_write_and_leaves_no_old_ids_after_reopen() {
    const TOMBSTONE: &str = "---\nsource_id: zoo-8959\nsource_status: deleted\n---\n";
    let (old_ids, held) =
        fail_then_retry_removal("lifecycle-8959-tombstone-err", PATH, OLD, TOMBSTONE).await;
    assert!(
        held.iter().all(|c| !old_ids.contains(&c.id)),
        "old ids came back from redb after a reopen: {held:?}"
    );
}

/// #8959, `index_file`'s sops arm: a failed redb delete fails the write
/// instead of answering `SopsEncrypted`, and a retry removes the plaintext
/// for good. Fails with the arm on the warn-only purge: the write answered
/// `Ok` and the reopen loaded the plaintext chunks back.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_sops_purge_fails_the_write_and_leaves_no_plaintext_after_reopen() {
    let (old_ids, held) = fail_then_retry_removal(
        "lifecycle-8959-sops-err",
        "config/secrets.yaml",
        "db_password: hunter2\nhost: db.internal\n",
        &crate::core::sops::sample_sops_yaml(),
    )
    .await;
    assert!(
        held.iter()
            .all(|c| !old_ids.contains(&c.id) && !c.content.contains("hunter2")),
        "plaintext chunks came back from redb after a reopen: {held:?}"
    );
}

/// An embedder that blocks every batch on a gate the test opens one permit at
/// a time, and counts the batches that reached it.
struct GatedEmbedder {
    gate: tokio::sync::Semaphore,
    started: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl crate::core::embed::Embedder for GatedEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        unimplemented!("index_file embeds through embed_batch")
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.gate.acquire().await?.forget();
        Ok(texts.iter().map(|_| vec![0.5f32; 8]).collect())
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// Wait, bounded, until `n` embed batches have reached the gate.
async fn wait_started(embedder: &GatedEmbedder, n: usize) {
    for _ in 0..500 {
        if embedder.started.load(std::sync::atomic::Ordering::SeqCst) >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("embed batch {n} never reached the gate");
}

/// #8959 finding 4: two writes to one path that overlap at the embed await
/// end with only the later version's ids. Fails at 35ccee8252: both writes
/// snapshotted the first version's ids, so the earlier writer's chunks were
/// never superseded and both versions stayed indexed.
#[tokio::test]
#[serial_test::parallel]
async fn concurrent_writes_to_one_path_keep_only_the_last_version() {
    use std::sync::Arc;

    const V_A: &str = "fn osprey_first() {\n    let marker = 3;\n}\n";
    const V_B: &str = "fn ibis_second() {\n    let marker = 4;\n}\n";
    let embedder = Arc::new(GatedEmbedder {
        gate: tokio::sync::Semaphore::new(0),
        started: std::sync::atomic::AtomicUsize::new(0),
    });
    let dyn_embedder: Arc<dyn crate::core::embed::Embedder> = embedder.clone();
    let store: Arc<dyn crate::core::store::VectorStore> =
        Arc::new(crate::core::store::UsearchStore::new(8).expect("usearch new"));
    let idx = Arc::new(
        crate::core::indexer::CodeIndexer::new("lifecycle-8959-race", "/tmp/lifecycle-8959")
            .with_components(dyn_embedder, store),
    );

    embedder.gate.add_permits(1);
    idx.index_file(PATH, OLD).await.expect("seed write");

    let a = tokio::spawn({
        let idx = Arc::clone(&idx);
        async move { idx.index_file(PATH, V_A).await }
    });
    wait_started(&embedder, 2).await; // A holds its snapshot, parked at the embed.
    let b = tokio::spawn({
        let idx = Arc::clone(&idx);
        async move { idx.index_file(PATH, V_B).await }
    });
    // B runs until it blocks: on the path lock, or (racy code) at the embed
    // with a snapshot taken before A committed.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    embedder.gate.add_permits(1);
    a.await.expect("join A").expect("write A");
    embedder.gate.add_permits(1);
    b.await.expect("join B").expect("write B");

    let ids = idx.chunk_ids_for_file(PATH).await;
    assert!(
        ids.iter().any(|id| id.contains("ibis_second")),
        "the last write landed: {ids:?}"
    );
    assert!(
        ids.iter()
            .all(|id| !id.contains("osprey_first") && !id.contains("zebra_quokka_old")),
        "an earlier version's chunks stayed on the path: {ids:?}"
    );
}

/// `path`'s chunk ids in memory and its rows in redb, both sorted.
async fn ids_and_rows(
    idx: &crate::core::indexer::CodeIndexer,
    path: &str,
) -> (Vec<String>, Vec<String>) {
    let mut ids = idx.chunk_ids_for_file(path).await;
    ids.sort();
    let corpus = idx.corpus_store().expect("corpus");
    let mut rows: Vec<String> = corpus
        .load_all_chunks()
        .expect("rows")
        .into_iter()
        .filter(|c| c.file == path)
        .map(|c| c.id)
        .collect();
    rows.sort();
    (ids, rows)
}

/// #9212: `remove_file` defaults to fail-closed. Why: it deleted warn-only,
/// so a refused redb delete answered `Ok` with the chunks gone from memory
/// and still in redb, which the next boot loaded back. What: under the redb
/// delete fault, `remove_file` is an `Err` with memory and rows unchanged;
/// the explicit `WarnOnly` control shows the old split; a clean retry
/// removes both. Fails against d6529ca1f5: `remove_file` answered `Ok`.
#[tokio::test]
#[serial_test::parallel]
async fn remove_file_fails_closed_on_a_refused_redb_delete() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = "remove-file-fail-closed-9212";
    let idx = corpus_indexer(id, &dir.path().join("index.redb"));
    idx.index_file(PATH, OLD).await.expect("seed");
    let before = ids_and_rows(&idx, PATH).await;
    assert!(!before.0.is_empty() && !before.1.is_empty(), "setup");

    {
        let _fault = FailChunkDelete::arm(id);
        assert!(
            idx.remove_file(PATH).await.is_err(),
            "a refused delete is an Err"
        );
        assert_eq!(ids_and_rows(&idx, PATH).await, before, "state changed");

        // Control: the explicit warn-only mode answers Ok and splits memory
        // from redb — the behaviour `remove_file` had before #9212.
        idx.remove_file_with(PATH, crate::core::indexer::RedbChunkDelete::WarnOnly)
            .await
            .expect("warn-only answers Ok");
        let (ids, rows) = ids_and_rows(&idx, PATH).await;
        assert!(ids.is_empty(), "warn-only drops memory");
        assert_eq!(rows, before.1, "warn-only leaves the redb rows");
    }

    idx.index_file(PATH, OLD).await.expect("re-seed");
    assert!(idx.remove_file(PATH).await.expect("clean remove") > 0);
    let (ids, rows) = ids_and_rows(&idx, PATH).await;
    assert!(
        ids.is_empty() && rows.is_empty(),
        "the clean remove left {ids:?} {rows:?}"
    );
}

// ---------------------------------------------------------------------------
// #10159: a quiet rebuild must not fire while a write is still embedding.
// ---------------------------------------------------------------------------

/// An indexer over `embedder` and an 8-dim vector store.
fn indexer_with(
    id: &str,
    embedder: std::sync::Arc<dyn crate::core::embed::Embedder>,
) -> std::sync::Arc<crate::core::indexer::CodeIndexer> {
    let store: std::sync::Arc<dyn crate::core::store::VectorStore> =
        std::sync::Arc::new(crate::core::store::UsearchStore::new(8).expect("usearch new"));
    std::sync::Arc::new(
        crate::core::indexer::CodeIndexer::new(id, "/tmp/lifecycle-10159")
            .with_components(embedder, store),
    )
}

/// #10159: a write parked in its embed phase holds back the quiet rebuild.
/// Fails at f1a833c75f: the guard was taken only after the embed, so the
/// seed write's quiet window looked elapsed and the ticker rebuilt mid-write.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_quiet_rebuild_waits_while_a_write_is_embedding() {
    use std::sync::Arc;

    use crate::core::indexer::graph_refresh::{GRAPH_REFRESH_MAX_WAIT, GRAPH_REFRESH_QUIET};

    let embedder = Arc::new(GatedEmbedder {
        gate: tokio::sync::Semaphore::new(0),
        started: std::sync::atomic::AtomicUsize::new(0),
    });
    let idx = indexer_with("lifecycle-10159-gate", embedder.clone());

    embedder.gate.add_permits(1);
    idx.index_file(PATH, OLD).await.expect("seed write");
    assert!(idx.symbol_graph_is_stale(), "the seed write is deferred");
    tokio::time::advance(GRAPH_REFRESH_QUIET + std::time::Duration::from_secs(1)).await;

    let second = tokio::spawn({
        let idx = Arc::clone(&idx);
        async move { idx.index_file("src/second.rs", NEW).await }
    });
    wait_started(&embedder, 2).await; // the second write is parked at its embed
    assert!(
        !idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
            .await,
        "a write still embedding must hold back the quiet rebuild"
    );

    embedder.gate.add_permits(1);
    second.await.expect("join").expect("second write");
    tokio::time::advance(GRAPH_REFRESH_QUIET).await;
    assert!(
        idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
            .await,
        "the quiet window after the last write elapsed"
    );
    assert!(!idx.symbol_graph_is_stale());
}

/// An embedder whose every batch takes `delay` of tokio time.
struct SlowEmbedder {
    delay: std::time::Duration,
}

#[async_trait::async_trait]
impl crate::core::embed::Embedder for SlowEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        unimplemented!("index_file embeds through embed_batch")
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        tokio::time::sleep(self.delay).await;
        Ok(texts.iter().map(|_| vec![0.5f32; 8]).collect())
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// #10159: 40 serial writes, each embedding for 3 s, under a 1 s ticker.
/// Only the max-wait cap may rebuild during the burst; the quiet window then
/// rebuilds exactly once. Fails at f1a833c75f: every embed outlasted the 2 s
/// quiet window, so the ticker rebuilt about once per write.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_serial_burst_of_slow_writes_rebuilds_at_most_once_per_max_wait() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use crate::core::indexer::graph_refresh::{GRAPH_REFRESH_MAX_WAIT, GRAPH_REFRESH_QUIET};

    const WRITES: usize = 40;
    let tick = Duration::from_secs(1);
    let idx = indexer_with(
        "lifecycle-10159-burst",
        Arc::new(SlowEmbedder {
            delay: Duration::from_secs(3),
        }),
    );
    let base = idx.symbol_graph_full_rebuilds();

    let stop = Arc::new(AtomicBool::new(false));
    let ticker = tokio::spawn({
        let idx = Arc::clone(&idx);
        let stop = Arc::clone(&stop);
        async move {
            let mut interval = tokio::time::interval(tick);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            while !stop.load(Ordering::SeqCst) {
                interval.tick().await;
                idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
                    .await;
            }
        }
    });

    let started = tokio::time::Instant::now();
    for i in 0..WRITES {
        let content = format!("fn burst_{i}() {{\n    let marker = {i};\n}}\n");
        idx.index_file(&format!("src/burst_{i}.rs"), &content)
            .await
            .expect("burst write");
    }
    let burst = started.elapsed();
    let during = idx.symbol_graph_full_rebuilds() - base;
    let bound = burst.as_secs().div_ceil(GRAPH_REFRESH_MAX_WAIT.as_secs()) + 1;
    assert!(
        during <= bound,
        "{during} rebuilds during a {}s burst; at most {bound} allowed",
        burst.as_secs()
    );
    // #10159: a 120 s burst outlasts two max-wait periods, so the max-wait
    // rule must still force at least one rebuild; suppressing all fails here.
    assert!(
        during >= 1,
        "0 rebuilds during a {}s burst; the {}s max-wait rule must force at least one",
        burst.as_secs(),
        GRAPH_REFRESH_MAX_WAIT.as_secs()
    );

    tokio::time::sleep(GRAPH_REFRESH_QUIET + tick * 2).await;
    assert_eq!(
        idx.symbol_graph_full_rebuilds() - base,
        during + 1,
        "the quiet window after the burst rebuilds exactly once"
    );
    tokio::time::sleep(GRAPH_REFRESH_QUIET * 3).await;
    assert_eq!(idx.symbol_graph_full_rebuilds() - base, during + 1);
    assert!(!idx.symbol_graph_is_stale());

    stop.store(true, Ordering::SeqCst);
    ticker.await.expect("ticker");
}

/// An embedder whose every batch fails, by error or by panic.
struct FailingEmbedder {
    panic: bool,
}

#[async_trait::async_trait]
impl crate::core::embed::Embedder for FailingEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        unimplemented!("index_file embeds through embed_batch")
    }
    async fn embed_batch(&self, _texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        if self.panic {
            panic!("injected embed panic (#10159)");
        }
        anyhow::bail!("injected embed failure (#10159)")
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// #10159: a write that errors or panics in its embed releases its hold on
/// the quiet rebuild. Fails with the active-write guard's decrement removed:
/// the count stays above zero and the quiet rebuild never fires again.
#[tokio::test(start_paused = true)]
#[serial_test::parallel]
async fn a_failed_or_panicked_write_does_not_hold_back_the_quiet_rebuild() {
    use std::sync::Arc;

    use crate::core::indexer::graph_refresh::{GRAPH_REFRESH_MAX_WAIT, GRAPH_REFRESH_QUIET};

    for panic in [false, true] {
        let idx = indexer_with("lifecycle-10159-fail", Arc::new(FailingEmbedder { panic }));
        idx.mark_symbol_graph_stale();
        let write = tokio::spawn({
            let idx = Arc::clone(&idx);
            async move { idx.index_file(PATH, OLD).await }
        })
        .await;
        assert!(
            !matches!(write, Ok(Ok(_))),
            "panic={panic}: the write must fail"
        );
        tokio::time::advance(GRAPH_REFRESH_QUIET).await;
        assert!(
            idx.refresh_symbol_graph_if_due(GRAPH_REFRESH_QUIET, GRAPH_REFRESH_MAX_WAIT)
                .await,
            "panic={panic}: the failed write must not block the quiet rebuild"
        );
    }
}

/// #10159: a `skip_kg` write never counts as active, since it never marks
/// the graph; every other write does.
#[test]
#[serial_test::parallel]
fn a_skip_kg_write_is_not_counted_active() {
    let mut idx = crate::core::indexer::CodeIndexer::new("lifecycle-10159-skip", "/tmp/l-10159");
    assert!(
        idx.begin_active_write().is_some(),
        "a KG index counts the write"
    );
    idx.set_skip_kg(true);
    assert!(idx.begin_active_write().is_none(), "skip_kg counts nothing");
}
