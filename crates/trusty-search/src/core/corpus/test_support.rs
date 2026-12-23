//! Corpus fault injectors for the fail-closed regression tests (#5357, #5505).
//!
//! Why: the #2178 root-move trust gate reads the corpus's last-indexed root,
//! and #5357 is about what that gate does when the READ fails. redb gives a
//! test no way to fail a read from outside — the database file lock means a
//! second handle cannot reach the open `Database` behind the store's back — so
//! the fault has to be planted through the store's own handle. Asserting the
//! gate on a hand-rolled `Err` value instead would prove the decision function
//! and leave the wiring from `IndexHandle::read_indexed_root` untested, which
//! is exactly where the `unwrap_or(None)` lived.
//!
//! The same reasoning covers the #5505 contributed-overlay arms: the merge's
//! only reachable failure is a stored row that will not deserialize, and only
//! the store's own handle can plant one.
//!
//! What: free functions taking `&CorpusStore`, reaching its `pub(super)` `db`
//! field. They live here rather than as methods so the production type carries
//! no test-only surface. The whole module is `#[cfg(test)]`, so none of it
//! exists in a shipped binary.
//!
//! Test: `service::reindex::root_hijack_tests`, `service::server::tests_5357`,
//! `core::symbol_graph::contrib_tests`, `service::server::tests_contrib_graph`
//! and `service::vector_gap::tests` are the only callers of the injectors; the
//! #12819 fixtures and real-time waiters serve `open_guard::tests_12819` and
//! `service::server::tests_12819`.

use anyhow::{Context, Result};

use super::contrib::KG_CONTRIB_TABLE;
use super::tables::{CHUNKS_TABLE, KG_NODES_TABLE, META_KEY_KG_GRAPH_FORMAT_VERSION};
use super::CorpusStore;
use crate::core::migration::{META_KEY_INDEXED_ROOT, META_TABLE};

/// Overwrite the KG format stamp with arbitrary bytes (#6171).
///
/// Why: the invalidation gate has to reject three shapes a real corpus can
/// present — no stamp at all (every pre-#6169 index), a stamp too short to
/// decode (a truncated or half-written `_meta` row), and a version from a newer
/// daemon. Only the store's own handle can plant them: redb's file lock means a
/// second `Database::open` on the same path cannot reach the live corpus.
/// What: upserts `_meta[kg_graph_format_version]` with `bytes` verbatim, or
/// removes the key when `bytes` is `None`. Leaves the `kg_*` rows untouched, so
/// the graph stays loadable-looking and only its stamp is wrong.
/// Test: `unstamped_graph_is_rejected_and_rebuilt`,
/// `short_format_stamp_is_rejected_and_rebuilt`,
/// `future_format_stamp_is_rejected_and_rebuilt`.
pub(crate) fn set_kg_format_stamp(store: &CorpusStore, bytes: Option<&[u8]>) -> Result<()> {
    let txn = store.db.begin_write().context("begin kg stamp txn")?;
    {
        let mut table = txn
            .open_table(META_TABLE)
            .map_err(|e| anyhow::anyhow!("open _meta table: {e}"))?;
        match bytes {
            Some(b) => {
                table
                    .insert(META_KEY_KG_GRAPH_FORMAT_VERSION, b)
                    .context("insert kg format stamp")?;
            }
            None => {
                table
                    .remove(META_KEY_KG_GRAPH_FORMAT_VERSION)
                    .context("remove kg format stamp")?;
            }
        }
    }
    txn.commit().context("commit kg stamp txn")?;
    Ok(())
}

/// Make every `_meta` read fail with a real redb error.
///
/// What: drops `_meta` and recreates a table of the same NAME with an
/// incompatible value type, so every later `open_table(META_TABLE)` returns
/// `TableError::TableTypeMismatch` — an on-disk schema fault, the shape a
/// damaged or half-migrated corpus produces.
/// Test: `reindex_refuses_when_the_corpus_indexed_root_read_fails`.
pub(crate) fn break_meta_table(store: &CorpusStore) -> Result<()> {
    const DECOY_META_TABLE: redb::TableDefinition<&str, u64> = redb::TableDefinition::new("_meta");
    let txn = store.db.begin_write().context("begin _meta break txn")?;
    txn.delete_table(META_TABLE)
        .map_err(|e| anyhow::anyhow!("drop _meta table: {e}"))?;
    {
        let mut decoy = txn
            .open_table(DECOY_META_TABLE)
            .map_err(|e| anyhow::anyhow!("create decoy _meta table: {e}"))?;
        decoy
            .insert(META_KEY_INDEXED_ROOT, 0u64)
            .context("seed decoy _meta row")?;
    }
    txn.commit().context("commit _meta break txn")?;
    Ok(())
}

/// Corrupt the stored `indexed_root` VALUE while leaving the table's schema
/// intact.
///
/// Why: distinct from [`break_meta_table`], and the narrower of the two. The
/// table opens, the key is present, and only the bytes are damaged — the arm
/// `read_indexed_root_sync` used to answer `Ok(None)` for, which reads back as
/// "this index has no prior root" and skips the gate outright.
/// What: overwrites `_meta[indexed_root]` with a byte sequence that is not
/// valid UTF-8.
/// Test: `reindex_refuses_when_the_indexed_root_value_is_corrupt`.
pub(crate) fn corrupt_indexed_root_value(store: &CorpusStore) -> Result<()> {
    let txn = store
        .db
        .begin_write()
        .context("begin indexed_root corrupt txn")?;
    {
        let mut table = txn
            .open_table(META_TABLE)
            .map_err(|e| anyhow::anyhow!("open _meta table: {e}"))?;
        // Lone continuation bytes — invalid as UTF-8 under any decoder.
        table
            .insert(META_KEY_INDEXED_ROOT, [0xffu8, 0xfe, 0x80].as_slice())
            .context("insert corrupt indexed_root bytes")?;
    }
    txn.commit().context("commit indexed_root corrupt txn")?;
    Ok(())
}

/// Make every derived-KG write fail with a real redb error (#5505).
///
/// What: the [`break_meta_table`] trick applied to `kg_nodes` — the table is
/// recreated with an incompatible value type, so `save_kg_graph`'s
/// `open_table` returns `TableError::TableTypeMismatch` and
/// `SymbolGraph::save_to_corpus` fails while every OTHER table still works.
/// Test: `contrib_persist_failure_still_merges`.
pub(crate) fn break_kg_nodes_table(store: &CorpusStore) -> Result<()> {
    const DECOY_KG_NODES_TABLE: redb::TableDefinition<&str, u64> =
        redb::TableDefinition::new("kg_nodes");
    let txn = store.db.begin_write().context("begin kg_nodes break txn")?;
    txn.delete_table(KG_NODES_TABLE)
        .map_err(|e| anyhow::anyhow!("drop kg_nodes table: {e}"))?;
    {
        let mut decoy = txn
            .open_table(DECOY_KG_NODES_TABLE)
            .map_err(|e| anyhow::anyhow!("create decoy kg_nodes table: {e}"))?;
        decoy.insert("decoy", 0u64).context("seed decoy kg row")?;
    }
    txn.commit().context("commit kg_nodes break txn")?;
    Ok(())
}

/// Plant a `kg_contrib` row whose value is not a serializable `ContribGraph`,
/// so `load_contrib_graphs` fails for the whole index (#5505).
///
/// Why: the contributed-overlay merge only has one realistic failure mode a
/// test can reach — a stored row that will not deserialize. Writing it through
/// the store's own `db` handle is the only way in: redb's file lock means a
/// second `Database::open` on the same path cannot reach the live corpus.
/// What: inserts non-JSON bytes under `producer`. The row is left in place, so
/// a later `save_contrib_graph` for a DIFFERENT producer still succeeds while
/// every load keeps failing — which is exactly the #5505 shape (the ingest is
/// durable, the merge is not).
/// Test: `ingest_reports_503_when_the_contributed_overlay_cannot_be_merged`.
pub(crate) fn corrupt_contrib_row(store: &CorpusStore, producer: &str) -> Result<()> {
    let txn = store
        .db
        .begin_write()
        .context("begin contrib corrupt txn")?;
    {
        let mut table = txn
            .open_table(KG_CONTRIB_TABLE)
            .map_err(|e| anyhow::anyhow!("open kg_contrib table: {e}"))?;
        table
            .insert(producer, b"{ this is not a contrib graph".as_slice())
            .context("insert corrupt contrib row")?;
    }
    txn.commit().context("commit contrib corrupt txn")?;
    Ok(())
}

/// Make every `chunks` read fail with a real redb error (#8884).
///
/// What: the [`break_meta_table`] trick applied to `chunks`, so
/// `list_chunk_ids` and `chunk_count` return `TableError::TableTypeMismatch`
/// while every other table still works.
/// Test: `an_unreadable_corpus_does_not_let_a_pass_settle_ready`.
pub(crate) fn break_chunks_table(store: &CorpusStore) -> Result<()> {
    const DECOY_CHUNKS_TABLE: redb::TableDefinition<&str, u64> =
        redb::TableDefinition::new("chunks");
    let txn = store.db.begin_write().context("begin chunks break txn")?;
    txn.delete_table(CHUNKS_TABLE)
        .map_err(|e| anyhow::anyhow!("drop chunks table: {e}"))?;
    {
        let mut decoy = txn
            .open_table(DECOY_CHUNKS_TABLE)
            .map_err(|e| anyhow::anyhow!("create decoy chunks table: {e}"))?;
        decoy
            .insert("decoy", 0u64)
            .context("seed decoy chunk row")?;
    }
    txn.commit().context("commit chunks break txn")?;
    Ok(())
}

/// Plant a `chunks` row under `id` whose value is not a chunk (#12064).
///
/// Why: a deferred-embed pass plans every corpus key, so a row it can name
/// but not load is the one way left to leave an owed chunk unembedded.
/// What: inserts `id` with a non-JSON value; `list_chunk_ids` reports it and
/// `get_chunks` skips it.
/// Test: `a_deferred_pass_that_leaves_chunks_unembedded_is_not_ready`.
pub(crate) fn write_unloadable_chunk_row(store: &CorpusStore, id: &str) -> Result<()> {
    let txn = store.db.begin_write().context("begin unloadable row txn")?;
    {
        let mut table = txn.open_table(CHUNKS_TABLE).context("open chunks")?;
        table
            .insert(id, b"not a chunk".as_slice())
            .context("insert unloadable row")?;
    }
    txn.commit().context("commit unloadable row txn")?;
    Ok(())
}

/// Leave at `target` the bytes a SIGTERM stop leaves for a corpus it could not
/// close: committed `chunks`, a write transaction still open, no `Drop` (#12819).
///
/// Why: a stop that exits with a corpus still referenced writes no allocator
/// state, so the next open runs redb's repair. A copy taken while the store is
/// open, mid-write, is that file without killing a process.
/// What: opens a store beside `target`, upserts `chunks`, begins a write
/// transaction, copies the file to `target`, then drops everything. Fails
/// unless a read-only open of `target` refuses it, which proves it needs repair.
/// Test: `unclean_stop_corpus_reopens_through_its_repair_without_timing_out`,
/// `repairing_open_registers_the_index_once_it_finishes`.
pub(crate) fn write_unclean_corpus(
    target: &std::path::Path,
    chunks: &[crate::core::chunker::RawChunk],
) -> Result<()> {
    let source = target.with_extension("unclean-source.redb");
    let store = CorpusStore::open(&source)?;
    store.upsert_chunks(chunks)?;
    let open_write = store
        .db
        .begin_write()
        .context("begin the in-flight write")?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).context("create target parent")?;
    }
    std::fs::copy(&source, target).context("copy the open corpus")?;
    drop(open_write);
    drop(store);
    std::fs::remove_file(&source).context("remove the source corpus")?;
    match redb::Builder::new().open_read_only(target) {
        Ok(_) => anyhow::bail!(
            "{} opened read-only: it does not need repair",
            target.display()
        ),
        Err(_) => Ok(()),
    }
}

/// Real-time pause for a paused-clock test (#12819). It runs on the blocking
/// pool, so it yields the runtime thread and the paused clock does not move.
pub(crate) async fn real_pause(ms: u64) {
    tokio::task::spawn_blocking(move || std::thread::sleep(std::time::Duration::from_millis(ms)))
        .await
        .expect("join");
}

/// Wait in real time, up to `bound`, until `cond` holds; `false` if it never
/// did (#12819). The bound only fails a hung implementation.
pub(crate) async fn real_wait_until<F, Fut>(bound: std::time::Duration, mut cond: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let by = std::time::Instant::now() + bound;
    while !cond().await {
        if std::time::Instant::now() >= by {
            return false;
        }
        real_pause(5).await;
    }
    true
}

/// Wait in real time, up to `bound`, for `task` to finish; `None` if it has
/// not (#12819).
pub(crate) async fn finished_within<T>(
    task: tokio::task::JoinHandle<T>,
    bound: std::time::Duration,
) -> Option<tokio::task::JoinHandle<T>> {
    real_wait_until(bound, || std::future::ready(task.is_finished()))
        .await
        .then_some(task)
}

/// One small Rust chunk with id `id`, for corpus fixtures (#12819).
pub(crate) fn sample_chunk(id: &str) -> crate::core::chunker::RawChunk {
    crate::core::chunker::RawChunk {
        id: id.to_string(),
        file: "src/lib.rs".to_string(),
        start_line: 1,
        end_line: 1,
        content: "fn unclean_stop_marker() {}".to_string(),
        function_name: None,
        language: Some("rust".to_string()),
        chunk_type: crate::core::chunker::ChunkType::Code,
        calls: Vec::new(),
        inherits_from: Vec::new(),
        chunk_depth: 0,
        parent_chunk_id: None,
        child_chunk_ids: Vec::new(),
        nlp_keywords: Vec::new(),
        nlp_code_refs: Vec::new(),
        virtual_terms: Vec::new(),
    }
}
