//! #13905: does removed text come back after a normal stop and a reopen?
//!
//! Why: `commit_parsed_batch` keeps a chunk in memory when redb refuses its
//! row, and the shutdown flush upserts the whole chunk map. A removal that
//! lists a file from redb rows may miss that chunk. Found by reading only.
//! What: one test per removal route. Each runs four scenarios: an edit that
//! moves the function (new chunk id) and one in place (same id), each first as
//! a control with redb accepting, then with redb refusing the edited file.
//! The stop is the daemon's own flush and corpus close; the reopen reads the
//! files from disk. Only a panic that starts with `FAULT124` is the fault.
//! Any other failure is setup or control and proves nothing.
//! Test: `cargo test -p trusty-search --lib -- deleted_text_124_tests`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use redb::ReadableTable as _;

use super::tests_8499::{clean_repo, create_req, mock_state};
use super::tests_components::IsolatedDataDir;
use super::{
    patch_index_config_report, remove_file_report, remove_files_report, PatchIndexConfigRequest,
    RemoveFileRequest, RemoveFilesRequest, SearchAppState,
};
use crate::core::corpus::CorpusStore;
use crate::core::embed::MockEmbedder;
use crate::core::indexer::{CodeIndexer, SearchQuery, SearchStage};
use crate::core::registry::{IndexHandle, IndexId, StageStatus};
use crate::core::store::{UsearchStore, VectorStore};
use crate::service::indexed_files::IndexedFiles;
use crate::service::reindex::{
    index_task_in_flight, spawn_reindex_awaitable, ReindexProgress, ReindexStatus,
};
use crate::service::shutdown_budget::ShutdownBudget;
use crate::service::shutdown_close::close_corpora_on_shutdown;
use crate::service::shutdown_flush::flush_all_indexes_on_shutdown;
use crate::service::storage_layout::{handle_file, HNSW_FILE, REDB_FILE};
use crate::service::watch_loop::{handle_modified_in_root, handle_removed_in_root};
use crate::service::watch_roots::WatchedRoot;

const TARGET: &str = "src/target.rs";
const KEPT: &str = "src/kept.rs";
const WITNESS: &str = "src/witness.rs";
/// The first text of [`TARGET`], the changed one, and the text that stays.
const OLD_WORD: &str = "vanishedquokka";
const NEW_WORD: &str = "hiddenwombat";
const KEPT_WORD: &str = "stayingcassowary";
/// Refused too, and never removed: the stop must write it, or it did not flush.
const WITNESS_WORD: &str = "flushedibis";

const ENTITIES: redb::TableDefinition<'static, &str, &[u8]> =
    redb::TableDefinition::new("entities");
const DECOY: redb::TableDefinition<'static, &str, u64> = redb::TableDefinition::new("entities");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    RemoveFiles,
    LiveUntracked,
    LiveTracked,
    ExcludePurge,
    ReindexPrune,
    ForcedReindex,
    RescanSweep,
    RemoveFile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    /// The function moves down, so its chunk id changes.
    Moved,
    /// Same name and span, so the chunk id stays.
    InPlace,
}

fn source(name: &str, word: &str) -> String {
    format!("pub fn {name}() -> &'static str {{ \"{word}\" }}\n")
}

/// Make every `upsert_batch` fail inside redb with a real error, and return the
/// entity rows for [`accept_writes`]. Chunk deletes and hash writes still work.
///
/// Why: the decoy has the entities table's name and another value type, so the
/// batch transaction aborts after its chunk inserts.
fn refuse_writes(corpus: &CorpusStore) -> Vec<(String, Vec<u8>)> {
    let txn = corpus.db().begin_write().expect("begin refuse");
    let mut rows = Vec::new();
    {
        let table = txn.open_table(ENTITIES).expect("open entities");
        for row in table.iter().expect("iterate entities") {
            let (key, value) = row.expect("entity row");
            rows.push((key.value().to_string(), value.value().to_vec()));
        }
    }
    txn.delete_table(ENTITIES).expect("drop entities");
    txn.open_table(DECOY).expect("create decoy");
    txn.commit().expect("commit refuse");
    rows
}

/// Undo [`refuse_writes`] with every entity row back in place.
fn accept_writes(corpus: &CorpusStore, rows: &[(String, Vec<u8>)]) {
    let txn = corpus.db().begin_write().expect("begin accept");
    txn.delete_table(DECOY).expect("drop decoy");
    {
        let mut table = txn.open_table(ENTITIES).expect("restore entities");
        for (key, value) in rows {
            table
                .insert(key.as_str(), value.as_slice())
                .expect("restore entity row");
        }
    }
    txn.commit().expect("commit accept");
}

/// The text of every chunk row redb holds for `file`.
fn stored_text(corpus: &CorpusStore, file: &str) -> String {
    let rows = corpus.load_all_chunks().expect("chunk rows");
    rows.into_iter()
        .filter(|c| c.file == file)
        .map(|c| c.content)
        .collect()
}

/// Wait until no embed pass or reindex holds the index (#10635).
async fn settle(handle: &IndexHandle) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let semantic = handle.stages.read().await.semantic.status;
        let embedding = matches!(semantic, StageStatus::Pending | StageStatus::InProgress);
        if !embedding && !index_task_in_flight(&handle.id) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "setup: the index never went idle: {semantic:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn reindex(handle: &Arc<IndexHandle>, force: bool) {
    let run = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(Arc::clone(handle), Arc::clone(&run), force)
        .await
        .expect("reindex task");
    assert_eq!(run.status.load(), ReindexStatus::Complete, "setup: reindex");
    settle(handle).await;
}

/// One live index over a small repo.
struct Fx {
    _data: IsolatedDataDir,
    _dir: tempfile::TempDir,
    root: PathBuf,
    state: Arc<SearchAppState>,
    handle: Arc<IndexHandle>,
    watched: WatchedRoot,
    tracker: IndexedFiles,
}

impl Fx {
    async fn new(id: &str) -> Self {
        let data = IsolatedDataDir::new();
        let state = mock_state().await;
        let (dir, root) = clean_repo("deleted-124-", None);
        std::fs::write(root.join(TARGET), source("target_body", OLD_WORD)).expect("target");
        std::fs::write(root.join(KEPT), source("kept_body", KEPT_WORD)).expect("kept");
        let mut req = create_req(id, root.clone());
        req.exclude_globs = Some(vec!["nothing/**".into()]);
        let (status, body) = super::test_support::create_answer(&state, req).await;
        assert_eq!(status, axum::http::StatusCode::OK, "setup: {body}");
        // The tests deliver the events; a real watcher would race them.
        state.watcher_manager.stop_all().await;
        let handle = state.registry.get(&IndexId::new(id)).expect("handle");
        reindex(&handle, false).await;
        let watched = WatchedRoot::from_pair(&root, &root);
        Self {
            _data: data,
            _dir: dir,
            root,
            state,
            handle,
            watched,
            tracker: IndexedFiles::new(),
        }
    }

    async fn corpus(&self) -> Arc<CorpusStore> {
        let idx = self.handle.indexer.read().await;
        idx.corpus_store().expect("setup: no durable corpus")
    }

    /// Save `text` as `file` and index it, as the watcher or `index-file` does.
    async fn save(&self, file: &str, text: &str, tracked: bool) {
        let path = self.root.join(file);
        std::fs::write(&path, text).expect("write source");
        if tracked {
            let caps = crate::service::size_caps::FileSizeCaps::default();
            let (id, idx) = (&self.handle.id, &self.handle.indexer);
            let _ =
                handle_modified_in_root(&path, id, &self.watched, idx, &self.tracker, caps).await;
        } else {
            // A refused write may answer Ok or Err; `change` checks the stores.
            let _ = self
                .handle
                .indexer
                .read()
                .await
                .index_file(file, text)
                .await;
        }
    }

    /// Change [`TARGET`], with redb refusing its row when `refused`.
    async fn change(&self, route: Route, edit: Edit, refused: bool) {
        let corpus = self.corpus().await;
        assert!(
            stored_text(&corpus, TARGET).contains(OLD_WORD),
            "setup: the first text is not in redb"
        );
        let mut text = source("target_body", NEW_WORD);
        if edit == Edit::Moved {
            text.insert_str(0, "\n\n\n");
        }
        let entities = refused.then(|| refuse_writes(&corpus));
        self.save(WITNESS, &source("witness_body", WITNESS_WORD), false)
            .await;
        self.save(TARGET, &text, route == Route::LiveTracked).await;
        if let Some(entities) = &entities {
            accept_writes(&corpus, entities);
        }

        let stored = stored_text(&corpus, TARGET);
        assert_eq!(stored.contains(NEW_WORD), !refused, "setup: new row");
        assert_eq!(
            stored.contains(OLD_WORD),
            refused && edit == Edit::InPlace,
            "setup: old row after {edit:?}"
        );
        assert_eq!(
            stored_text(&corpus, WITNESS).contains(WITNESS_WORD),
            !refused,
            "setup: witness row"
        );
        let resident = self.handle.indexer.read().await.raw_chunks_snapshot().await;
        let resident = resident.expect("resident chunks");
        for word in [NEW_WORD, WITNESS_WORD] {
            assert!(
                resident.iter().any(|c| c.content.contains(word)),
                "setup: memory does not hold {word}"
            );
        }
        let tracked = self.tracker.paths().await.contains(&PathBuf::from(TARGET));
        assert_eq!(tracked, route == Route::LiveTracked, "setup: tracker");
    }

    /// Remove [`TARGET`] by `route`; every route must report success.
    async fn remove(&self, route: Route) {
        let path = self.root.join(TARGET);
        let id = self.handle.id.0.as_str();
        // These three act on the index while the file is still on disk.
        let on_disk = matches!(
            route,
            Route::RemoveFiles | Route::RemoveFile | Route::ExcludePurge
        );
        if !on_disk {
            std::fs::remove_file(&path).expect("delete target");
        }
        match route {
            Route::RemoveFiles => {
                let req = RemoveFilesRequest {
                    path_prefix: None,
                    paths: Some(vec![TARGET.into()]),
                    dry_run: false,
                };
                let done = remove_files_report(&self.state, id, req).await;
                done.expect("setup: remove_files");
            }
            Route::RemoveFile => {
                let req = RemoveFileRequest {
                    path: TARGET.into(),
                };
                let done = remove_file_report(&self.state, id, req).await;
                done.expect("setup: remove-file");
            }
            Route::ExcludePurge => {
                let req = PatchIndexConfigRequest {
                    exclude_globs: Some(vec![TARGET.into()]),
                    ..Default::default()
                };
                let done = patch_index_config_report(&self.state, id, req).await;
                let body = done.expect("setup: PATCH");
                let purge = &body["profile_purge"];
                assert!(purge["files_removed"].is_u64(), "setup: {body}");
            }
            Route::LiveUntracked | Route::LiveTracked => {
                let (id, idx) = (&self.handle.id, &self.handle.indexer);
                let failed =
                    handle_removed_in_root(&path, id, &self.watched, idx, &self.tracker).await;
                assert!(failed.is_none(), "setup: live delete: {failed:?}");
            }
            Route::ReindexPrune => reindex(&self.handle, false).await,
            Route::ForcedReindex => reindex(&self.handle, true).await,
            Route::RescanSweep => {
                let pass = crate::service::watch_rescan::reconcile_with_policy(
                    &self.handle.id,
                    std::slice::from_ref(&self.watched),
                    &self.handle.indexer,
                    &self.tracker,
                    Some(&*self.handle),
                )
                .await
                .expect("setup: rescan");
                assert!(pass.is_complete(), "setup: rescan: {pass:?}");
            }
        }
        if on_disk {
            std::fs::remove_file(&path).expect("delete target");
        }
        settle(&self.handle).await;
        // Text that is still a row here was never removed: another fault.
        let corpus = self.corpus().await;
        let stored = stored_text(&corpus, TARGET);
        assert_eq!(stored, "", "other: rows stayed before the stop");
    }

    /// Stop as the daemon does, reopen from disk, and list where removed words
    /// are found.
    async fn stop_and_find(self) -> Vec<String> {
        let id = self.handle.id.0.clone();
        let redb = handle_file(&self.handle, REDB_FILE).await.expect("redb");
        let hnsw = handle_file(&self.handle, HNSW_FILE).await.expect("hnsw");
        assert!(redb.exists(), "setup: no corpus at {}", redb.display());
        self.state.watcher_manager.stop_all().await;
        let budget = ShutdownBudget::from_window(Duration::from_secs(60));
        flush_all_indexes_on_shutdown(&self.state, budget).await;
        let closed = close_corpora_on_shutdown(&self.state, Duration::from_secs(20)).await;
        assert!(closed.unclean.is_empty(), "setup: {:?}", closed.unclean);
        assert_eq!(closed.closed, 1, "setup: corpora closed");
        find_after_reopen(&id, &self.root, &redb, &hnsw).await
    }
}

/// Load the index from its files, as a boot does, and look for each word in the
/// redb rows, the word lane and the vector lane.
///
/// What: a vector hit counts when its id has a row with the word, because a
/// search shows the row's text. The kept word must be in all three places and
/// the witness in redb, or the probes or the flush did not work.
async fn find_after_reopen(id: &str, root: &Path, redb: &Path, hnsw: &Path) -> Vec<String> {
    let corpus = Arc::new(CorpusStore::open(redb).expect("reopen redb"));
    let loaded = UsearchStore::load_from(hnsw).await.expect("reopen hnsw");
    let vectors: Arc<dyn VectorStore> = Arc::new(loaded.expect("setup: no vector snapshot"));
    let mut fresh = CodeIndexer::new(id, root)
        .with_components(Arc::new(MockEmbedder::new(8)), Arc::clone(&vectors));
    fresh.set_corpus_store(Arc::clone(&corpus));
    fresh.load_chunks_from_redb().await.expect("load chunks");

    let rows = corpus.load_all_chunks().expect("rows");
    let near = vectors.search(&[0.5; 8], 100).await.expect("vector search");
    let mut found: Vec<(&str, &str)> = Vec::new();
    for word in [OLD_WORD, NEW_WORD, KEPT_WORD, WITNESS_WORD] {
        let holding: Vec<_> = rows.iter().filter(|c| c.content.contains(word)).collect();
        if !holding.is_empty() {
            found.push((word, "redb rows"));
        }
        if near
            .iter()
            .any(|hit| holding.iter().any(|c| c.id == hit.chunk_id))
        {
            found.push((word, "vector lane"));
        }
        let query = SearchQuery {
            text: word.into(),
            top_k: 20,
            compact: false,
            stage: Some(SearchStage::Lexical),
            ripgrep_fallback: Some(false),
            ..Default::default()
        };
        let (hits, _) = fresh.search_with_drops(&query).await.expect("word search");
        if hits.iter().any(|c| c.content.contains(word)) {
            found.push((word, "word lane"));
        }
    }
    for lane in ["redb rows", "vector lane", "word lane"] {
        assert!(found.contains(&(KEPT_WORD, lane)), "setup: probe {lane}");
    }
    assert!(
        found.contains(&(WITNESS_WORD, "redb rows")),
        "setup: the stop did not flush memory to redb"
    );
    found
        .into_iter()
        .filter(|(word, _)| [OLD_WORD, NEW_WORD].contains(word))
        .map(|(word, lane)| format!("{word} in {lane}"))
        .collect()
}

async fn scenario(route: Route, edit: Edit, refused: bool) -> Vec<String> {
    let id = format!("deleted-124-{route:?}-{edit:?}-{refused}").to_lowercase();
    let fx = Fx::new(&id).await;
    fx.change(route, edit, refused).await;
    fx.remove(route).await;
    fx.stop_and_find().await
}

/// Run `route`'s controls and refused scenarios; panic with `FAULT124` when
/// removed text is found after the reopen.
async fn check(route: Route) {
    let mut back = Vec::new();
    for edit in [Edit::Moved, Edit::InPlace] {
        let control = scenario(route, edit, false).await;
        assert!(control.is_empty(), "control: {edit:?}: {control:?}");
        let found = scenario(route, edit, true).await;
        println!("SEEN124 {route:?} {edit:?}: {found:?}");
        if !found.is_empty() {
            back.push(format!("{edit:?}: {}", found.join(", ")));
        }
    }
    assert!(
        back.is_empty(),
        "FAULT124 {route:?}: removed text came back: {}",
        back.join("; ")
    );
}

/// `search.index.files.remove`. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn remove_files_leaves_no_text() {
    check(Route::RemoveFiles).await;
}

/// A watcher delete of a file the tracker does not hold. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn live_delete_of_an_untracked_file_leaves_no_text() {
    check(Route::LiveUntracked).await;
}

/// A watcher delete of a file the tracker holds. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn live_delete_of_a_tracked_file_leaves_no_text() {
    check(Route::LiveTracked).await;
}

/// A PATCH that excludes the file. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn exclude_purge_leaves_no_text() {
    check(Route::ExcludePurge).await;
}

/// An incremental reindex after the file is deleted. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn reindex_prune_leaves_no_text() {
    check(Route::ReindexPrune).await;
}

/// A forced reindex after the file is deleted. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn forced_reindex_leaves_no_text() {
    check(Route::ForcedReindex).await;
}

/// The rescan's sweep of deleted files. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn rescan_sweep_leaves_no_text() {
    check(Route::RescanSweep).await;
}

/// `POST /remove-file`. Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn single_remove_file_leaves_no_text() {
    check(Route::RemoveFile).await;
}
