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
//! When text came back, [`Fx::start_again`] then runs the daemon's start check
//! and prints `START124`, and `REINDEX124` for a normal reindex after it.
//! Those lines never change the verdict.
//! #14194: every scenario runs on both word engines. Each edit has a third
//! run, where redb also refuses the first delete and a retry then takes the
//! file. After the removal, before the stop, the live index is asked too.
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
use crate::core::indexer::{
    CodeIndexer, SearchQuery, SearchStage, TEST_FAIL_CHUNK_DELETE, TEST_FAIL_SLICE_FROM,
};
use crate::core::lexical::{word_engine, LexicalLane, WordEngine, WordFilter, TANTIVY_IDS};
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

/// What redb refuses in one scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    Nothing,
    /// The write of the changed file.
    Write,
    /// That write, and then the first delete of the file.
    WriteAndDelete,
}

/// Uses Tantivy for one index id while it lives (#14194).
struct OnTantivy(String);

impl OnTantivy {
    fn new(id: &str) -> Self {
        TANTIVY_IDS.lock().expect("ids").push(id.to_string());
        Self(id.to_string())
    }
}

impl Drop for OnTantivy {
    fn drop(&mut self) {
        if let Ok(mut ids) = TANTIVY_IDS.lock() {
            ids.retain(|id| *id != self.0);
        }
    }
}

/// Makes redb refuse every chunk delete of one index while it lives.
struct DeletesRefused(String);

impl DeletesRefused {
    fn new(id: &str) -> Self {
        let id = id.to_string();
        TEST_FAIL_CHUNK_DELETE
            .lock()
            .expect("seam")
            .push(id.clone());
        TEST_FAIL_SLICE_FROM
            .lock()
            .expect("seam")
            .push((id.clone(), 0));
        Self(id)
    }
}

impl Drop for DeletesRefused {
    fn drop(&mut self) {
        if let Ok(mut ids) = TEST_FAIL_CHUNK_DELETE.lock() {
            ids.retain(|id| *id != self.0);
        }
        if let Ok(mut ids) = TEST_FAIL_SLICE_FROM.lock() {
            ids.retain(|(id, _)| *id != self.0);
        }
    }
}

/// The ids the Tantivy index itself gives for `word`, and its stale mark.
///
/// Why: a search drops an id that has no row, so only the lane's own answer
/// shows a word the index kept (#14194).
async fn lane_ids(lane: &Arc<LexicalLane>, word: &str) -> (Vec<String>, bool) {
    lane.settled().await.expect("setup: word index");
    let wait = Duration::from_secs(5);
    let answer = lane.search(word, WordFilter::default(), 20, wait).await;
    let answer = answer.unwrap_or_else(|| panic!("setup: {:?}", lane.status()));
    let ids = answer.hits.into_iter().map(|(id, _)| id).collect();
    (ids, answer.stale)
}

fn source(name: &str, word: &str) -> String {
    format!("pub fn {name}() -> &'static str {{ \"{word}\" }}\n")
}

/// [`TARGET`] after `edit`.
fn changed_text(edit: Edit) -> String {
    let lines = if edit == Edit::Moved { "\n\n\n" } else { "" };
    format!("{lines}{}", source("target_body", NEW_WORD))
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
    try_reindex(handle, force).await.expect("setup: reindex");
}

async fn try_reindex(handle: &Arc<IndexHandle>, force: bool) -> Result<(), String> {
    let run = Arc::new(ReindexProgress::new());
    spawn_reindex_awaitable(Arc::clone(handle), Arc::clone(&run), force)
        .await
        .expect("reindex task");
    settle(handle).await;
    match run.status.load() {
        ReindexStatus::Complete => Ok(()),
        other => Err(format!("reindex ended as {other:?}")),
    }
}

/// One live index over a small repo.
struct Fx {
    engine: WordEngine,
    _tantivy: Option<OnTantivy>,
    _data: IsolatedDataDir,
    _dir: tempfile::TempDir,
    root: PathBuf,
    state: Arc<SearchAppState>,
    handle: Arc<IndexHandle>,
    watched: WatchedRoot,
    tracker: IndexedFiles,
}

impl Fx {
    async fn new(id: &str, engine: WordEngine) -> Self {
        let data = IsolatedDataDir::new();
        let tantivy = (engine == WordEngine::Tantivy).then(|| OnTantivy::new(id));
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
        let used = handle.indexer.read().await.word_engine();
        assert_eq!(used, engine, "setup: word engine");
        reindex(&handle, false).await;
        let watched = WatchedRoot::from_pair(&root, &root);
        Self {
            engine,
            _tantivy: tantivy,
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
        let text = changed_text(edit);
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

    /// Remove [`TARGET`] by `route`, which must report success, and require
    /// that the live index holds nothing of it.
    async fn remove(&self, route: Route) {
        self.run_route(route).await.expect("setup: removal");
        let path = self.root.join(TARGET);
        if path.exists() {
            std::fs::remove_file(&path).expect("delete target");
        }
        settle(&self.handle).await;
        // Text that is still a row here was never removed: another fault.
        let corpus = self.corpus().await;
        let stored = stored_text(&corpus, TARGET);
        assert_eq!(stored, "", "other: rows stayed before the stop");
        self.assert_live_is_clean(route).await;
    }

    /// Run `route` while redb refuses every chunk delete, and require that the
    /// Tantivy index still agrees with the rows redb kept.
    async fn remove_refused(&self, route: Route) {
        let done = {
            let _seam = DeletesRefused::new(&self.handle.id.0);
            self.run_route(route).await
        };
        settle(&self.handle).await;
        println!("REFUSED124 {:?} {route:?}: {done:?}", self.engine);
        // A forced reindex fills a new corpus, so it has nothing to delete.
        if route != Route::ForcedReindex {
            let unsaved = self.handle.indexer.read().await.unsaved_files();
            let kept = unsaved.iter().any(|f| f == TARGET);
            assert!(kept, "setup: {route:?}: no delete was refused");
        }
        let corpus = self.corpus().await;
        let rows = corpus.load_all_chunks().expect("chunk rows");
        let lane = self.handle.indexer.read().await.lexical_lane().cloned();
        let Some(lane) = lane else { return };
        for word in [OLD_WORD, NEW_WORD] {
            let mut ids = lane_ids(&lane, word).await.0;
            ids.sort();
            let holding = rows.iter().filter(|c| c.content.contains(word));
            let mut stored: Vec<String> = holding.map(|c| c.id.clone()).collect();
            stored.sort();
            assert_eq!(ids, stored, "FAULT124 {route:?}: {word} after a refusal");
        }
    }

    /// No removed word is found before the stop, and no mark is left over.
    async fn assert_live_is_clean(&self, route: Route) {
        let left = look(&self.handle).await.expect("setup: live look");
        assert!(left.is_empty(), "FAULT124 {route:?} live: {left:?}");
        let idx = self.handle.indexer.read().await;
        for file in idx.unsaved_files() {
            assert_eq!(file, WITNESS, "FAULT124 {route:?} live: a mark is left");
        }
        let Some(lane) = idx.lexical_lane().cloned() else {
            return;
        };
        drop(idx);
        for word in [OLD_WORD, NEW_WORD] {
            let (ids, _) = lane_ids(&lane, word).await;
            assert!(ids.is_empty(), "FAULT124 {route:?} live: {word}: {ids:?}");
        }
        // The witness is refused as well and stays unsaved until the stop or a
        // reindex, so only its own row says which mark is right.
        let corpus = self.corpus().await;
        let saved = !stored_text(&corpus, WITNESS).is_empty();
        let (ids, stale) = lane_ids(&lane, WITNESS_WORD).await;
        assert_eq!(!ids.is_empty(), saved, "setup: the witness word");
        assert_eq!(stale, !saved, "FAULT124 {route:?} live: the stale mark");
    }

    /// One pass of `route` over [`TARGET`], and what it reported.
    async fn run_route(&self, route: Route) -> Result<(), String> {
        let path = self.root.join(TARGET);
        let id = self.handle.id.0.as_str();
        // These three act on the index while the file is still on disk.
        let on_disk = matches!(
            route,
            Route::RemoveFiles | Route::RemoveFile | Route::ExcludePurge
        );
        if !on_disk && path.exists() {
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
                done.map(drop).map_err(|e| format!("remove_files: {e:?}"))
            }
            Route::RemoveFile => {
                let req = RemoveFileRequest {
                    path: TARGET.into(),
                };
                let done = remove_file_report(&self.state, id, req).await;
                done.map(drop).map_err(|e| format!("remove-file: {e:?}"))
            }
            Route::ExcludePurge => {
                let req = PatchIndexConfigRequest {
                    exclude_globs: Some(vec![TARGET.into()]),
                    ..Default::default()
                };
                let done = patch_index_config_report(&self.state, id, req).await;
                let body = done.map_err(|e| format!("PATCH: {e:?}"))?;
                let purged = body["profile_purge"]["files_removed"].is_u64();
                purged.then_some(()).ok_or(format!("PATCH: {body}"))
            }
            Route::LiveUntracked | Route::LiveTracked => {
                let (id, idx) = (&self.handle.id, &self.handle.indexer);
                let failed =
                    handle_removed_in_root(&path, id, &self.watched, idx, &self.tracker).await;
                failed.map_or(Ok(()), |e| Err(format!("live delete: {e:#}")))
            }
            Route::ReindexPrune => try_reindex(&self.handle, false).await,
            Route::ForcedReindex => try_reindex(&self.handle, true).await,
            Route::RescanSweep => {
                let pass = crate::service::watch_rescan::reconcile_with_policy(
                    &self.handle.id,
                    std::slice::from_ref(&self.watched),
                    &self.handle.indexer,
                    &self.tracker,
                    Some(&*self.handle),
                )
                .await
                .map_err(|e| format!("rescan: {e:?}"))?;
                let whole = pass.is_complete();
                whole.then_some(()).ok_or(format!("rescan: {pass:?}"))
            }
        }
    }

    /// Stop as the daemon does, reopen from disk, and list where removed words
    /// are found. When any is, [`Self::start_again`] prints what a start does.
    async fn stop_and_find(self, route: Route, edit: Edit) -> Vec<String> {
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
        let found = find_after_reopen(&id, &self.root, &redb, &hnsw, self.engine).await;
        // The verdict is `found`; nothing below can change it.
        if !found.is_empty() {
            // The report holds the index permits, which the next start needs.
            drop(closed);
            self.start_again(route, edit).await;
        }
        found
    }

    /// Start a new daemon state on the same files and print what its start
    /// check, and then one normal reindex, leave of the removed text.
    ///
    /// State of [`TARGET`] when the start check runs:
    /// - `ExcludePurge`: ON DISK with the changed text, and EXCLUDED by the
    ///   stored `exclude_globs`, as for a user who excludes a file he keeps.
    /// - `RemoveFiles`, `RemoveFile`: DELETED, not excluded. A file that is
    ///   still there is indexed again by right, so it would show nothing.
    /// - `LiveUntracked`, `LiveTracked`, `ReindexPrune`, `ForcedReindex`,
    ///   `RescanSweep`: DELETED, not excluded.
    async fn start_again(&self, route: Route, edit: Edit) {
        let state = mock_state().await;
        let excluded = route == Route::ExcludePurge;
        let text = excluded.then(|| changed_text(edit));
        let (id, root) = (self.handle.id.clone(), self.root.clone());
        let step = start_check(Arc::clone(&state), id.clone(), root, text);
        let started = guarded(Duration::from_secs(35), step).await;
        println!("START124 {route:?} {edit:?}: {}", verdict(&started));
        if started.is_ok_and(|left| !left.is_empty()) {
            let step = reindex_check(Arc::clone(&state), id);
            let done = guarded(Duration::from_secs(25), step).await;
            println!("REINDEX124 {route:?} {edit:?}: {}", verdict(&done));
        }
        let _ =
            tokio::time::timeout(Duration::from_secs(5), state.watcher_manager.stop_all()).await;
    }
}

/// Where removed words are found, or why that is not known.
type Looked = Result<Vec<String>, String>;

fn verdict(looked: &Looked) -> String {
    match looked {
        Ok(left) if left.is_empty() => "gone".into(),
        Ok(left) => format!("still there in {}", left.join(", ")),
        Err(why) => format!("not proven {}", why.replace('\n', " ")),
    }
}

/// Run `step` in its own task, so its panic or stall is only an `Err` here.
async fn guarded<F>(limit: Duration, step: F) -> Looked
where
    F: std::future::Future<Output = Looked> + Send + 'static,
{
    let mut task = tokio::spawn(step);
    match tokio::time::timeout(limit, &mut task).await {
        Ok(Ok(looked)) => looked,
        Ok(Err(e)) => Err(format!("the step stopped: {e}")),
        Err(_) => {
            task.abort();
            Err(format!("no end in {limit:?}"))
        }
    }
}

/// Puts `TRUSTY_DISABLE_WATCHER` back; the tests here are serial.
struct WatcherOn(Option<std::ffi::OsString>);

impl WatcherOn {
    fn new() -> Self {
        let old = std::env::var_os("TRUSTY_DISABLE_WATCHER");
        unsafe { std::env::remove_var("TRUSTY_DISABLE_WATCHER") };
        Self(old)
    }
}

impl Drop for WatcherOn {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            unsafe { std::env::set_var("TRUSTY_DISABLE_WATCHER", old) };
        }
    }
}

/// Load the stored index into `state` and run the daemon's start check on it.
///
/// Why: `commands::start_restore::restore_one_index` is in the binary, not in
/// this library, so the load is its library twin `restore_index_on_demand`.
/// What: the boot order is load, vector gap, watcher, reconcile
/// (`start_restore.rs`, then `start/daemon.rs`). The control is [`WITNESS`],
/// deleted while nothing runs: HEAD did not move, so only the watcher's start
/// rescan removes its rows. That sweep goes by file name, so [`TARGET`] comes
/// before it. `text` is written back as the file the index excludes.
async fn start_check(
    state: Arc<SearchAppState>,
    id: IndexId,
    root: PathBuf,
    text: Option<String>,
) -> Looked {
    let excluded = text.is_some();
    if let Some(text) = text {
        std::fs::write(root.join(TARGET), text).map_err(|e| format!("write target: {e}"))?;
    }
    std::fs::remove_file(root.join(WITNESS)).map_err(|e| format!("delete witness: {e}"))?;
    if root.join(TARGET).exists() != excluded {
        return Err("the file on disk is not in the state the route needs".into());
    }
    // A new process starts with an empty cache of file hashes.
    crate::service::reindex::hash::hashes_for(&id).clear();

    let entries = crate::service::persistence::load_index_registry();
    let entries = entries.map_err(|e| format!("registry: {e:#}"))?;
    let entry = entries.into_iter().find(|e| e.id == id.0);
    let entry = entry.ok_or("the index is not in the registry")?;
    let embedder: Arc<dyn crate::core::Embedder> = Arc::new(MockEmbedder::new(8));
    crate::service::lazy_restore::restore_index_on_demand(&state, &embedder, entry).await;
    let handle = state.registry.get(&id).ok_or("the index did not load")?;
    if handle.exclude_globs.iter().any(|g| g == TARGET) != excluded {
        return Err(format!("stored excludes: {:?}", handle.exclude_globs));
    }
    let corpus = handle.indexer.read().await.corpus_store();
    let corpus = corpus.ok_or("no corpus after the load")?;
    if !stored_text(&corpus, WITNESS).contains(WITNESS_WORD) {
        return Err("the control had no rows before the start check".into());
    }
    drop(corpus);
    if look(&handle).await?.is_empty() {
        return Err("the text was gone before the start check".into());
    }
    {
        let _on = WatcherOn::new();
        state.watcher_manager.spawn_for_index(&handle).await;
    }
    crate::service::reconcile::reconcile_stale_indexes(&state).await;
    rescan_end(&state, &handle).await?;
    look(&handle).await
}

/// One normal reindex, as `trusty-search index` runs it, then a look.
async fn reindex_check(state: Arc<SearchAppState>, id: IndexId) -> Looked {
    let handle = state.registry.get(&id).ok_or("the index is gone")?;
    reindex(&handle, false).await;
    look(&handle).await
}

/// Wait until the start rescan removed [`WITNESS`] and all start work ended.
///
/// What: the rescan holds the index permit, so a free permit after the removal
/// is its end. Five equal answers in a row, because on macOS a late event can
/// remove the witness just before the rescan takes the permit.
async fn rescan_end(state: &SearchAppState, handle: &IndexHandle) -> Result<(), String> {
    use crate::core::file_events::FileEventKind;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    let mut quiet = 0;
    loop {
        let corpus = handle.indexer.read().await.corpus_store();
        let corpus = corpus.ok_or("no corpus during the start check")?;
        let (events, _live) = handle.file_events.subscribe_with_replay().await;
        let rescan = events.iter().any(|e| e.kind == FileEventKind::Rescan);
        let removed = stored_text(&corpus, WITNESS).is_empty();
        let reconciling = state
            .reconcile_summary
            .lock()
            .map_or(true, |s| s.in_progress);
        let semantic = handle.stages.read().await.semantic.status;
        let embedding = matches!(semantic, StageStatus::Pending | StageStatus::InProgress);
        let held = index_task_in_flight(&handle.id);
        if rescan && removed && !reconciling && !embedding && !held {
            quiet += 1;
            if quiet == 5 {
                return Ok(());
            }
        } else {
            quiet = 0;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "control: rescan seen {rescan}, control file removed {removed}, \
                 reconcile runs {reconciling}, embedding {embedding}, permit held {held}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Look for the removed words in the loaded index, in the three places of
/// [`find_after_reopen`]; the kept word must be in all three.
async fn look(handle: &IndexHandle) -> Looked {
    crate::core::indexer::warm_words(&handle.indexer).await?;
    let idx = handle.indexer.read().await;
    let corpus = idx.corpus_store().ok_or("no corpus to look in")?;
    let rows = corpus.load_all_chunks();
    let rows = rows.map_err(|e| format!("chunk rows: {e:#}"))?;
    let mut left = Vec::new();
    for word in [KEPT_WORD, OLD_WORD, NEW_WORD] {
        let holding = rows.iter().filter(|c| c.content.contains(word));
        let ids: Vec<String> = holding.map(|c| c.id.clone()).collect();
        let query = SearchQuery {
            text: word.into(),
            top_k: 20,
            compact: false,
            stage: Some(SearchStage::Lexical),
            ripgrep_fallback: Some(false),
            ..Default::default()
        };
        let hits = idx.search_with_drops(&query).await;
        let (hits, _) = hits.map_err(|e| format!("word search: {e:#}"))?;
        for (lane, seen) in [
            ("redb rows", !ids.is_empty()),
            (
                "vector lane",
                idx.vectors_present(&ids).await.contains(&true),
            ),
            ("word lane", hits.iter().any(|c| c.content.contains(word))),
        ] {
            if word != KEPT_WORD && seen {
                left.push(format!("{word} in {lane}"));
            } else if word == KEPT_WORD && !seen {
                return Err(format!("probe {lane}: the kept word is not found"));
            }
        }
    }
    Ok(left)
}

/// Load the index from its files, as a boot does, and look for each word in the
/// redb rows, the word lane and the vector lane.
///
/// What: a vector hit counts when its id has a row with the word, because a
/// search shows the row's text. The kept word must be in all three places and
/// the witness in redb, or the probes or the flush did not work.
/// #14194: the Tantivy files must open as they were written; a rebuild from redb
/// would hide a word they kept.
async fn find_after_reopen(
    id: &str,
    root: &Path,
    redb: &Path,
    hnsw: &Path,
    engine: WordEngine,
) -> Vec<String> {
    let corpus = Arc::new(CorpusStore::open(redb).expect("reopen redb"));
    let loaded = UsearchStore::load_from(hnsw).await.expect("reopen hnsw");
    let vectors: Arc<dyn VectorStore> = Arc::new(loaded.expect("setup: no vector snapshot"));
    let mut fresh = CodeIndexer::new(id, root)
        .with_components(Arc::new(MockEmbedder::new(8)), Arc::clone(&vectors));
    fresh.set_corpus_store(Arc::clone(&corpus));
    fresh.load_chunks_from_redb().await.expect("load chunks");
    assert_eq!(fresh.word_engine(), engine, "setup: word engine");

    let rows = corpus.load_all_chunks().expect("rows");
    let near = vectors.search(&[0.5; 8], 100).await.expect("vector search");
    let mut found: Vec<(&str, &str)> = Vec::new();
    if let Some(lane) = fresh.lexical_lane() {
        for word in [OLD_WORD, NEW_WORD, KEPT_WORD, WITNESS_WORD] {
            let (ids, stale) = lane_ids(lane, word).await;
            assert!(!stale, "setup: a new start has no refused write");
            if !ids.is_empty() {
                found.push((word, "Tantivy files"));
            }
        }
        let rebuilt = lane.status().rebuild_reason;
        assert_eq!(rebuilt, None, "setup: the files were not opened");
        for word in [KEPT_WORD, WITNESS_WORD] {
            let probe = (word, "Tantivy files");
            assert!(found.contains(&probe), "setup: probe {word}");
        }
    }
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

async fn scenario(route: Route, edit: Edit, refused: Refused, engine: WordEngine) -> Vec<String> {
    let id = format!("deleted-124-{route:?}-{edit:?}-{refused:?}-{engine:?}").to_lowercase();
    let fx = Fx::new(&id, engine).await;
    fx.change(route, edit, refused != Refused::Nothing).await;
    if refused == Refused::WriteAndDelete {
        fx.remove_refused(route).await;
    }
    fx.remove(route).await;
    fx.stop_and_find(route, edit).await
}

/// Run `route`'s controls and refused scenarios on both word engines; panic
/// with `FAULT124` when removed text is found after the reopen.
///
/// What: with `TRUSTY_LEXICAL_ENGINE=tantivy` set for the whole process, only
/// Tantivy can run, and the output says so.
async fn check(route: Route) {
    let mut engines = vec![WordEngine::Memory, WordEngine::Tantivy];
    if word_engine() == WordEngine::Tantivy {
        println!("ENGINE124 {route:?}: the setting leaves out the memory engine");
        engines.remove(0);
    }
    let mut back = Vec::new();
    for engine in engines {
        for edit in [Edit::Moved, Edit::InPlace] {
            let control = scenario(route, edit, Refused::Nothing, engine).await;
            assert!(control.is_empty(), "control: {edit:?}: {control:?}");
            for refused in [Refused::Write, Refused::WriteAndDelete] {
                let found = scenario(route, edit, refused, engine).await;
                println!("SEEN124 {engine:?} {route:?} {edit:?} {refused:?}: {found:?}");
                if !found.is_empty() {
                    let found = found.join(", ");
                    back.push(format!("{engine:?} {edit:?} {refused:?}: {found}"));
                }
            }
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
