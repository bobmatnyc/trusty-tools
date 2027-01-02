//! Persist / load the per-index file-hash cache to/from redb (issue #662).
//!
//! Why: the in-process `file_hashes()` DashMap (see `super`) survives multiple
//! `POST /reindex` calls but NOT daemon restarts — cold-start re-embeds every
//! file even when nothing changed since the last committed reindex.  Mirroring
//! the map to the index's redb corpus file lets a restarted daemon load the
//! previous run's hashes and skip unchanged files immediately.
//!
//! Atomicity guarantee (#603 / #662): the hash table is written to the SAME
//! redb file as the chunk corpus.  When staging is active the writes land in
//! `index.redb.tmp`; the atomic rename on commit promotes hashes and chunks
//! together; a rollback discards them together.  Hashes therefore never get
//! out of sync with the committed chunks.
//!
//! What: two public helpers — `load_into_cache` (warm the DashMap from redb
//! at reindex start) and `persist_batch` (write the batch's new hashes to redb
//! after a successful commit).  Both are no-ops when the index has no durable
//! corpus (BM25-only / test indexes).
//!
//! Test: see `tests` submodule below; integration coverage lives in
//! `super::tests`.

use std::path::PathBuf;
use std::sync::Arc;

use dashmap::DashMap;

use crate::core::registry::IndexHandle;

/// Replace `map` with the file hashes persisted in redb, before the batch loop
/// starts (issue #662).
///
/// Why: called once per reindex run on the process-wide per-index DashMap.
/// #13888: an entry the attached corpus does not hold may name chunks that a
/// rollback discarded, and it would make this run skip the file, so nothing
/// from an earlier run is merged in.
/// What: grabs a read lock on the indexer, clones the corpus Arc, then runs
/// `load_file_hashes` on a blocking worker and replaces the map's contents.
/// With no durable corpus the map is left alone: it is the only record.
/// Returns the number of hashes actually loaded from redb so callers can
/// surface it in SSE events for operator observability (issue #840 Part 2).
/// An error is logged at `warn`, empties the map and returns 0 — a miss just
/// causes a re-embed, a stale hit loses the file.
/// Test: `load_into_cache_populates_map` and
/// `a_failed_hash_read_empties_the_cache` below,
/// `loading_the_cache_drops_a_hash_the_corpus_does_not_hold`.
pub(super) async fn load_into_cache(
    handle: &IndexHandle,
    map: &Arc<DashMap<PathBuf, String>>,
) -> usize {
    let corpus = {
        let indexer = handle.indexer.read().await;
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        // BM25-only / no durable corpus — nothing to load.
        return 0;
    };
    let loaded = tokio::task::spawn_blocking(move || corpus.load_file_hashes()).await;
    fill_cache(map, loaded)
}

/// What `load_file_hashes` answered on its blocking worker.
type LoadedHashes = Result<anyhow::Result<Vec<(String, String)>>, tokio::task::JoinError>;

/// Put the outcome of the hash load into `map`; returns the number loaded.
///
/// Why: the read error and the panicked worker must both empty the map
/// (#13888); apart from the load, a test can hand in either one.
/// Test: `a_failed_hash_read_empties_the_cache`,
/// `a_panicked_hash_load_empties_the_cache`.
fn fill_cache(map: &Arc<DashMap<PathBuf, String>>, loaded: LoadedHashes) -> usize {
    match loaded {
        Ok(Ok(entries)) => {
            let count = entries.len();
            super::checkpoint::seed_hash_cache_from_staging(map, &entries);
            if count > 0 {
                tracing::info!(
                    "reindex: loaded {} persisted file hashes from redb (warm skip-cache)",
                    count
                );
            }
            count
        }
        Ok(Err(e)) => {
            map.clear();
            tracing::warn!("reindex: could not load persisted file hashes ({e}) — cold start");
            0
        }
        Err(e) => {
            map.clear();
            tracing::warn!("reindex: file-hash load task panicked ({e}) — cold start");
            0
        }
    }
}

/// Persist `new_hashes` to the current corpus store (staging or live) after a
/// successful batch commit (issue #662).
///
/// Why: called from `apply_successful_commit` so every successfully committed
/// batch's hashes are durably recorded.  When staging is active (#603) the
/// writes land in `index.redb.tmp` alongside the batch's chunks; the atomic
/// rename at the end of the reindex promotes both together.  This is the
/// critical atomicity guarantee: hashes are never persisted for a batch that
/// didn't commit its chunks.
/// What: borrows the current corpus store from the indexer (read lock, then
/// clone the Arc), converts `new_hashes` to `(&str, &str)` slices, and calls
/// `upsert_file_hashes` on a blocking worker.  Errors are logged at `warn`
/// and silently ignored — the cache is optional; a miss just causes a re-embed
/// next restart.  Applies eviction before writing to mirror the in-process
/// `shrink_hashes_if_needed` call that already ran in `apply_successful_commit`.
/// Test: `persist_batch_writes_to_store` below.
pub(super) async fn persist_batch(
    handle: &IndexHandle,
    new_hashes: &[(PathBuf, String)],
    max_entries: usize,
    current_map_len: usize,
) {
    if new_hashes.is_empty() {
        return;
    }
    // Skip persistence when the map is over-cap — the in-process eviction
    // already fired; the redb table will catch up on the next full persist.
    // (The in-process `shrink_hashes_if_needed` is called BEFORE this function
    // so `current_map_len` already reflects the post-eviction size.)
    if current_map_len > max_entries {
        tracing::debug!(
            "reindex: skipping hash persistence — cache over cap ({} > {})",
            current_map_len,
            max_entries
        );
        return;
    }
    let corpus = {
        let indexer = handle.indexer.read().await;
        indexer.corpus_store()
    };
    let Some(corpus) = corpus else {
        return;
    };
    // Build owned pairs for the blocking closure.
    let pairs: Vec<(String, String)> = new_hashes
        .iter()
        .map(|(p, h)| {
            let rel = p.to_string_lossy().into_owned();
            (rel, h.clone())
        })
        .collect();
    let result = tokio::task::spawn_blocking(move || {
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(p, h)| (p.as_str(), h.as_str()))
            .collect();
        corpus.upsert_file_hashes(&refs)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            tracing::warn!("reindex: could not persist file hashes to redb ({e})");
        }
        Err(e) => {
            tracing::warn!("reindex: file-hash persist task panicked ({e})");
        }
    }
}

/// Whether this index's hash keys survive a root move (#1073).
///
/// Why: colocated keys are root-relative (#402) and stay valid after a move.
/// The answer came from probing `<root>/.trusty-search/`, so a
/// `colocated: false` index whose root holds that directory kept a cache it
/// should have cleared. #8147 registers such indexes, so the answer follows
/// the registry layout, as every write path does since #8438.
/// What: `true` iff the indexer carries [`StorageLayout::Colocated`]. Callers
/// must not already hold an indexer guard.
/// Test: `hash_keys_follow_the_registry_layout_not_the_repo_dir`,
/// `root_move_clears_the_hash_table_of_a_data_dir_index_over_a_repo_dir`.
///
/// [`StorageLayout::Colocated`]: crate::service::storage_layout::StorageLayout::Colocated
pub(super) async fn keys_survive_root_move(handle: &IndexHandle) -> bool {
    crate::service::storage_layout::layout_of(handle).await
        == crate::service::storage_layout::StorageLayout::Colocated
}

/// Clear the persisted file-hash table from the current corpus store (issue #662).
///
/// Why: called when `force=true` or a root move is detected.  The in-process
/// DashMap is cleared by the caller; this mirrors that clear to redb so a
/// subsequent daemon restart doesn't reload stale hashes that were intentionally
/// invalidated.
/// What: grabs the corpus store and calls `clear_file_hashes` on a blocking
/// worker.  Errors are logged at `warn` and ignored (same reasoning as
/// `persist_batch`).
/// #10738: this is the reset point of a force run or a legacy root move, so
/// it also raises the index generation before any batch is written.
/// Test: `clear_persisted_hashes_empties_store` below;
/// `generation_changes_when_a_force_reindex_resets_the_index`.
pub(super) async fn clear_persisted(handle: &IndexHandle) {
    let corpus = {
        let indexer = handle.indexer.read().await;
        indexer.corpus_store()
    };
    // #10738: a reset can drop chunks without a per-path remove; the pending
    // marker in the corpus makes a restart retry a bump that failed.
    crate::service::index_identity::bump_with_pending(
        &handle.id.0,
        corpus.as_deref(),
        "reindex_reset",
    );
    let Some(corpus) = corpus else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || corpus.clear_file_hashes()).await;
    match result {
        Ok(Ok(())) => {
            tracing::debug!("reindex: cleared persisted file hashes from redb");
        }
        Ok(Err(e)) => {
            tracing::warn!("reindex: could not clear persisted file hashes ({e})");
        }
        Err(e) => {
            tracing::warn!("reindex: file-hash clear task panicked ({e})");
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::corpus::CorpusStore;
    use crate::core::indexer::test_engines::corpus_let_go;
    use crate::core::indexer::CodeIndexer;
    use crate::core::registry::{IndexHandle, IndexId, IndexStages};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    /// Build a minimal `IndexHandle` backed by a real redb corpus so the
    /// persist/load helpers have something to write to.
    ///
    /// Why: unit tests need a handle with a durable corpus without spinning up
    /// a full daemon or embedder.
    fn make_handle_with_corpus(dir: &tempfile::TempDir) -> IndexHandle {
        let root = dir.path().to_path_buf();
        let db_path = root.join("index.redb");
        let corpus = Arc::new(CorpusStore::open(&db_path).expect("open test corpus"));
        // #14194: the id names the word files, so each test has its own.
        let id = crate::core::indexer::test_engines::id_in("hash-cache-test", &root);
        let mut indexer = CodeIndexer::new(id.clone(), root.clone());
        indexer.set_corpus_store(corpus);
        IndexHandle {
            additional_roots: Vec::new(),
            id: IndexId::new(id),
            indexer: Arc::new(RwLock::new(indexer)),
            root_path: root,
            include_paths: vec![],
            exclude_globs: vec![],
            extensions: vec![],
            extra_extensions: vec![],
            domain_terms: vec![],
            include_docs: false,
            respect_gitignore: true,
            follow_links: true,
            extra_skip_dirs: crate::service::walker::default_extra_skip_dirs(),
            data_file_max_bytes: crate::service::walker::DEFAULT_DATA_FILE_MAX_BYTES,
            path_filter: vec![],
            context_embedding: Arc::new(RwLock::new(None)),
            context_summary: Arc::new(RwLock::new(None)),
            indexed_head_sha: Arc::new(RwLock::new(None)),
            last_indexed_at: Arc::new(RwLock::new(None)),
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            serve_only: false,
            defer_embed: true,
            stages: Arc::new(RwLock::new(IndexStages::default())),
            search_pressure: Arc::new(tokio::sync::Notify::new()),
            walk_diagnostics: Arc::new(RwLock::new(
                crate::core::registry::WalkDiagnostics::default(),
            )),
            embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
            file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
            size_caps: Default::default(),
        }
    }

    /// Why: `load_into_cache` must populate the in-process map from the redb
    /// store written by a previous run.
    /// Test: this test.
    #[tokio::test]
    // #11445: reaches the index-identity file; see IDENTITY_REACHING.
    #[serial_test::parallel]
    async fn load_into_cache_populates_map() {
        let dir = tempfile::tempdir().unwrap();
        let handle = make_handle_with_corpus(&dir);

        // Pre-populate the redb store directly.
        {
            let indexer = handle.indexer.read().await;
            let corpus = indexer.corpus_store().unwrap();
            corpus
                .upsert_file_hashes(&[("src/a.rs", "aaa"), ("src/b.rs", "bbb")])
                .unwrap();
        }

        // Load into a fresh map; count must equal the number of entries written.
        let map: Arc<DashMap<PathBuf, String>> = Arc::new(DashMap::new());
        let count = load_into_cache(&handle, &map).await;

        assert_eq!(
            count, 2,
            "load_into_cache must return the number of hashes loaded"
        );
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get(&PathBuf::from("src/a.rs"))
                .map(|v| v.clone())
                .unwrap(),
            "aaa"
        );
        assert_eq!(
            map.get(&PathBuf::from("src/b.rs"))
                .map(|v| v.clone())
                .unwrap(),
            "bbb"
        );
    }

    /// Why: #13888, a hash left in the cache by an earlier run makes this run
    /// skip a file whose chunks may be gone, so an unreadable table must not
    /// keep it.
    /// What: replace the `file_hashes` table with one of another value type, so
    /// redb refuses the read; seed the cache, load, and assert it is empty.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn a_failed_hash_read_empties_the_cache() {
        const HASHES: redb::TableDefinition<&str, &[u8]> =
            redb::TableDefinition::new("file_hashes");
        const DECOY: redb::TableDefinition<&str, u64> = redb::TableDefinition::new("file_hashes");
        let dir = tempfile::tempdir().unwrap();
        let handle = make_handle_with_corpus(&dir);
        let corpus = handle.indexer.read().await.corpus_store().unwrap();
        corpus.upsert_file_hashes(&[("src/a.rs", "aaa")]).unwrap();
        let txn = corpus.db().begin_write().unwrap();
        txn.delete_table(HASHES).unwrap();
        txn.open_table(DECOY).unwrap();
        txn.commit().unwrap();
        assert!(corpus.load_file_hashes().is_err(), "test setup");

        let map: Arc<DashMap<PathBuf, String>> = Arc::new(DashMap::new());
        map.insert(PathBuf::from("ghost.rs"), "stale".into());
        assert_eq!(load_into_cache(&handle, &map).await, 0);
        assert!(map.is_empty(), "the stale hash is gone: {map:?}");
    }

    /// Why: as above, for a load whose blocking worker panicked.
    /// What: hand `fill_cache` the `JoinError` of a real panicked worker over a
    /// seeded cache, and assert the cache is empty.
    /// Test: this test.
    #[tokio::test]
    // #11445: untagged tests are refused in a file that reaches the identity.
    #[serial_test::parallel]
    async fn a_panicked_hash_load_empties_the_cache() {
        let load =
            || -> anyhow::Result<Vec<(String, String)>> { panic!("simulated load panic (#13888)") };
        let loaded = tokio::task::spawn_blocking(load).await;
        assert!(loaded.is_err(), "test setup");

        let map: Arc<DashMap<PathBuf, String>> = Arc::new(DashMap::new());
        map.insert(PathBuf::from("ghost.rs"), "stale".into());
        assert_eq!(fill_cache(&map, loaded), 0);
        assert!(map.is_empty(), "the stale hash is gone: {map:?}");
    }

    /// Why: `persist_batch` must write new hashes to the corpus store so
    /// `load_file_hashes` can retrieve them on the next run.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn persist_batch_writes_to_store() {
        let dir = tempfile::tempdir().unwrap();
        let handle = make_handle_with_corpus(&dir);

        let new_hashes = vec![
            (PathBuf::from("src/a.rs"), "aaa".to_string()),
            (PathBuf::from("src/b.rs"), "bbb".to_string()),
        ];
        // 2 entries, cap = 200_000, map_len = 2 → well within cap.
        persist_batch(&handle, &new_hashes, 200_000, 2).await;

        // Read back from redb.
        let corpus = handle.indexer.read().await.corpus_store().unwrap();
        let mut loaded = corpus.load_file_hashes().unwrap();
        loaded.sort_by(|x, y| x.0.cmp(&y.0));
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0], ("src/a.rs".to_string(), "aaa".to_string()));
    }

    /// Why: `clear_persisted` must empty the redb hash table so a restarted
    /// daemon doesn't reload stale hashes after a force reindex.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn clear_persisted_hashes_empties_store() {
        let dir = tempfile::tempdir().unwrap();
        let handle = make_handle_with_corpus(&dir);

        // Write some hashes.
        {
            let indexer = handle.indexer.read().await;
            let corpus = indexer.corpus_store().unwrap();
            corpus.upsert_file_hashes(&[("src/a.rs", "aaa")]).unwrap();
        }

        // Clear them.
        clear_persisted(&handle).await;

        // Table must be empty.
        let corpus = handle.indexer.read().await.corpus_store().unwrap();
        assert!(corpus.load_file_hashes().unwrap().is_empty());
    }

    /// Why: `persist_batch` must be a no-op when the map is over-cap so we
    /// don't write unbounded data to redb.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn persist_batch_skips_when_over_cap() {
        let dir = tempfile::tempdir().unwrap();
        let handle = make_handle_with_corpus(&dir);

        let new_hashes = vec![(PathBuf::from("src/a.rs"), "aaa".to_string())];
        // max_entries = 5, current_map_len = 6 → over cap, must skip.
        persist_batch(&handle, &new_hashes, 5, 6).await;

        let corpus = handle.indexer.read().await.corpus_store().unwrap();
        assert!(
            corpus.load_file_hashes().unwrap().is_empty(),
            "over-cap persist must not write anything"
        );
    }

    /// Why: `load_into_cache` on an index with no corpus must be a silent no-op,
    /// not a panic.
    /// Test: this test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn load_into_cache_no_corpus_is_noop() {
        let indexer = CodeIndexer::new("no-corpus", "/tmp/no-corpus");
        let handle = IndexHandle::bare(
            IndexId::new("no-corpus"),
            Arc::new(RwLock::new(indexer)),
            PathBuf::from("/tmp/no-corpus"),
        );
        let map: Arc<DashMap<PathBuf, String>> = Arc::new(DashMap::new());
        // Must not panic; must return 0 with no corpus.
        let count = load_into_cache(&handle, &map).await;
        assert_eq!(count, 0);
        assert!(map.is_empty());
    }

    // ── Issue #840 regression ─────────────────────────────────────────────────

    /// Why: guards the post-restart warm-skip regression (#840).  Before the
    /// fix, `build_indexer_from_entry` failed to open the redb corpus on
    /// warm-boot, so `load_into_cache` returned 0 and every post-restart
    /// reindex cold-started (Skipped 0).
    ///
    /// This test simulates the full cycle:
    ///   1. Build indexer + persist file hashes to redb.
    ///   2. Drop the corpus handle (release redb file lock — simulates daemon
    ///      shutdown / `Drop` at the end of the previous process).
    ///   3. Reopen the corpus via a new `CorpusStore::open` call (warm-boot).
    ///   4. Load hashes into a fresh map and assert count > 0.
    ///
    /// What: uses `CorpusStore::open` directly rather than going through
    /// `build_indexer_from_entry` so the test stays focused on the hash-cache
    /// layer.  The companion test
    /// `colocated_create_handler_path_survives_simulated_reload` in
    /// `persistence_loader.rs` exercises the full `build_indexer_from_entry`
    /// warm-boot path.
    ///
    /// Test: this IS the test.
    #[tokio::test]
    #[serial_test::parallel]
    async fn warm_boot_hash_load_after_simulated_restart() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("index.redb");

        // --- Phase 1: first daemon lifetime — persist hashes ---
        {
            let handle = make_handle_with_corpus(&dir);
            let new_hashes = vec![
                (PathBuf::from("src/a.rs"), "aaa111".to_string()),
                (PathBuf::from("src/b.rs"), "bbb222".to_string()),
                (PathBuf::from("src/c.rs"), "ccc333".to_string()),
            ];
            // Persist the hashes as if a reindex committed them.
            persist_batch(&handle, &new_hashes, 200_000, 3).await;
            let lane = handle.indexer.read().await.lexical_lane().cloned();
            drop(handle); // and its corpus Arc
            corpus_let_go(lane).await; // redb file lock released
        }

        // --- Phase 2: simulated restart — reopen corpus (warm-boot path) ---
        let corpus = CorpusStore::open(&db_path).expect("#840: reopen must succeed after drop");
        let mut indexer = CodeIndexer::new("840-test", dir.path());
        indexer.set_corpus_store(Arc::new(corpus));
        let handle = IndexHandle {
            additional_roots: Vec::new(),
            id: IndexId::new("840-test"),
            indexer: Arc::new(RwLock::new(indexer)),
            root_path: dir.path().to_path_buf(),
            include_paths: vec![],
            exclude_globs: vec![],
            extensions: vec![],
            extra_extensions: vec![],
            domain_terms: vec![],
            include_docs: false,
            respect_gitignore: true,
            follow_links: true,
            extra_skip_dirs: crate::service::walker::default_extra_skip_dirs(),
            data_file_max_bytes: crate::service::walker::DEFAULT_DATA_FILE_MAX_BYTES,
            path_filter: vec![],
            context_embedding: Arc::new(RwLock::new(None)),
            context_summary: Arc::new(RwLock::new(None)),
            indexed_head_sha: Arc::new(RwLock::new(None)),
            last_indexed_at: Arc::new(RwLock::new(None)),
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            serve_only: false,
            defer_embed: true,
            stages: Arc::new(RwLock::new(IndexStages::default())),
            search_pressure: Arc::new(tokio::sync::Notify::new()),
            walk_diagnostics: Arc::new(RwLock::new(
                crate::core::registry::WalkDiagnostics::default(),
            )),
            embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
            file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
            size_caps: Default::default(),
        };

        // Load hashes into a fresh map — this is what `spawn_reindex` does.
        let map: Arc<DashMap<PathBuf, String>> = Arc::new(DashMap::new());
        let count = load_into_cache(&handle, &map).await;

        // Post-restart the map must be primed so unchanged files are skipped.
        assert_eq!(
            count, 3,
            "#840: warm-boot must load all 3 persisted hashes; got {count}"
        );
        assert_eq!(
            map.get(&PathBuf::from("src/a.rs")).as_deref().cloned(),
            Some("aaa111".to_string()),
            "#840: hash for src/a.rs must match what was persisted"
        );
    }
}
