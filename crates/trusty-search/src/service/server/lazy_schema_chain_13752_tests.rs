//! #13752 — a lazily loaded index runs its schema chain before it serves.
//!
//! Why: the boot-time chain (`spawn_index_migrations`) walks only the indexes
//! resident when it runs. An index the warm-boot age gate or the residency cap
//! parked cold was loaded later by a request and served at its stored schema;
//! M006 never ran. A chain spawned detached after the load (843973f45d) held
//! the per-index permit, so a config PATCH right after the load got a 409.
//! What: each test loads a cold index through the request resolver and asserts,
//! with no polling, what the index holds when the resolver returns: the schema
//! is current and the permit is free; a chain a delete cancelled registers
//! nothing and the next load finishes it; a chain that fails registers the
//! index with `migration_error`, and the next load after a park finishes it.
//! Test: `a_lazy_load_runs_the_schema_chain_before_the_index_is_served`,
//! `a_cancelled_chain_registers_nothing_and_the_next_load_finishes_it`,
//! `a_failed_chain_reports_migration_error_and_the_next_load_finishes_it`,
//! `an_index_deleted_while_its_lazy_chain_runs_stays_deleted`,
//! `a_chain_reached_after_a_delete_writes_no_file_back`,
//! `a_load_whose_cold_entry_a_delete_removed_registers_nothing`.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use super::index_resolve::resolve_or_load_index;
use super::state::SearchAppState;
use crate::core::chunker::{ChunkType, RawChunk};
use crate::core::migration::CURRENT_SCHEMA_VERSION;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::{
    cold_park_index, get_or_load_index, LazyLoadError, LazyRestoreOutcome,
};
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::build_indexer_from_entry;

/// The file both seeded rows belong to; it is never a readable file on disk.
const SEEDED_FILE: &str = "src/a.rs";

/// Real-time bound on each wait; it fails only a hung restore.
const BOUND: Duration = Duration::from_secs(60);

/// The line M006 logs after its last cancel checkpoint; [`HoldAt`] stops there.
const PAST_LAST_CHECKPOINT: &str = "M006: no superseded chunk rows to delete";

/// A log writer that blocks its thread on the first line holding `line`.
///
/// What: sends on `reached`, then waits for `resume`. Installed on one thread
/// only, it holds a restore driven on that thread at a known step.
struct HoldAt {
    line: &'static str,
    reached: std::sync::mpsc::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
    held: bool,
}

impl std::io::Write for HoldAt {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.held && String::from_utf8_lossy(buf).contains(self.line) {
            self.held = true;
            let _ = self.reached.send(());
            let _ = self.resume.recv_timeout(BOUND);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Drive `restore` on its own thread, run `meanwhile` while it is held at
/// `line`, then let it finish.
async fn while_held_at<F, Fut>(line: &'static str, restore: F, meanwhile: impl Future<Output = ()>)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()>,
{
    let (reached, at_line) = std::sync::mpsc::channel();
    let (go, resume) = std::sync::mpsc::channel();
    let writer = std::sync::Mutex::new(HoldAt {
        line,
        reached,
        resume,
        held: false,
    });
    let worker = std::thread::spawn(move || {
        let log = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(writer)
            .finish();
        tracing::subscriber::with_default(log, || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("restore runtime")
                .block_on(restore());
        });
    });
    let held = tokio::task::spawn_blocking(move || at_line.recv_timeout(BOUND))
        .await
        .expect("wait task");
    assert!(held.is_ok(), "setup: the restore never logged {line:?}");
    meanwhile.await;
    go.send(()).expect("resume the restore");
    tokio::task::spawn_blocking(move || worker.join().expect("the restore thread"))
        .await
        .expect("join task");
}

/// A daemon state with a mock embedder installed, as a lazy load needs one.
async fn mock_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// A colocated entry with the vector lane off, so no embed pass holds the
/// corpus or the permit after a load.
fn seeded_entry(id: &str, root: PathBuf) -> PersistedIndex {
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    entry.skip_vector = true;
    entry
}

/// One stored row of `f` in [`SEEDED_FILE`] spanning `start..=end`.
fn row(start: usize, end: usize) -> RawChunk {
    RawChunk {
        id: crate::core::chunk_id::make(SEEDED_FILE, "Function", "f", start, end),
        file: SEEDED_FILE.to_string(),
        start_line: start,
        end_line: end,
        content: "fn f() {}".to_string(),
        function_name: Some("f".to_string()),
        language: Some("rust".to_string()),
        chunk_type: ChunkType::Function,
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

/// Build `entry`'s corpus at schema 5 with two overlapping rows of one symbol
/// (an M006 candidate file), register it, then park it cold the way the
/// residency sweep does.
async fn park_at_schema_5(state: &Arc<SearchAppState>, entry: &PersistedIndex) {
    let id = IndexId::new(entry.id.clone());
    let embedder = state.current_embedder().await.expect("mock embedder");
    let indexer = build_indexer_from_entry(entry, &embedder)
        .await
        .expect("build indexer");
    {
        let corpus = indexer
            .corpus_store()
            .expect("a colocated entry opens its corpus");
        corpus
            .upsert_chunks(&[row(1, 10), row(1, 5)])
            .expect("seed two overlapping rows");
        corpus.write_schema_version_sync(5).expect("stamp schema 5");
    }
    state.registry.register(IndexHandle::bare(
        id.clone(),
        Arc::new(RwLock::new(indexer)),
        entry.root_path.clone(),
    ));
    park(state, entry).await;
}

/// Park `entry` cold through the residency path, closing its corpus.
async fn park(state: &Arc<SearchAppState>, entry: &PersistedIndex) {
    let id = IndexId::new(entry.id.clone());
    assert!(
        cold_park_index(
            &id,
            &state.registry,
            &state.cold_store,
            entry.clone(),
            || false
        )
        .await,
        "setup: the index must park cold"
    );
    assert!(state.registry.get(&id).is_none(), "setup: parked");
}

/// The status body of `id`, which must be registered.
async fn status(state: &Arc<SearchAppState>, id: &str) -> serde_json::Value {
    super::index_status_report(state, id)
        .await
        .unwrap_or_else(|(status, body)| panic!("status must answer: {status} {body}"))
}

/// A request that lazy-loads a cold index finds it at the current schema.
///
/// Why (#13752): before the fix the loaded index stayed at schema 0; after a
/// detached chain (843973f45d) the permit was still held when the load
/// returned, so a PATCH got 409.
/// What: registers a cold entry over a fresh unstamped corpus (schema 0, six
/// migrations behind), resolves it the way a search does, and asserts at once
/// that the schema is current, no fault or wait is reported, and the
/// per-index permit is free.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_lazy_load_runs_the_schema_chain_before_the_index_is_served() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-serve-");
    let name = "lazy-chain-13752-serve";
    let id = IndexId::new(name.to_string());
    let mut entry = PersistedIndex::new(name.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry]);
    assert!(state.registry.get(&id).is_none(), "setup: cold");

    let handle = resolve_or_load_index(&state, &id)
        .await
        .unwrap_or_else(|(status, body)| panic!("the lazy load must resolve: {status} {}", body.0));

    let version = handle.read_schema_version().await.expect("schema version");
    assert_eq!(
        version, CURRENT_SCHEMA_VERSION,
        "#13752: the lazily loaded index is served at schema {version}, not \
         {CURRENT_SCHEMA_VERSION}; its schema chain did not run before it was registered"
    );
    let body = status(&state, name).await;
    assert!(body["migration_error"].is_null(), "{body}");
    assert!(body["migration_waiting"].is_null(), "{body}");
    assert_eq!(
        crate::service::reindex::index_semaphore(&id).available_permits(),
        1,
        "#13752: the chain must not hold the index permit once the index serves"
    );
}

/// A chain that a delete cancels registers nothing; the next load finishes it.
///
/// Why (#13752): a cancelled chain stopped at a checkpoint with the schema
/// still behind. Registering that handle would serve a half-migrated index
/// over a delete in flight.
/// What: parks a schema-5 index holding an M006 candidate file, raises the
/// #3049 cancel flag, and resolves it: the answer is `503 index_loading`, the
/// id is not registered and its cold entry is kept. With the flag cleared, a
/// second resolve registers the index at the current schema.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_cancelled_chain_registers_nothing_and_the_next_load_finishes_it() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-cancel-");
    let name = "lazy-chain-13752-cancel";
    let id = IndexId::new(name.to_string());
    let entry = seeded_entry(name, root);
    park_at_schema_5(&state, &entry).await;

    crate::service::reindex::signal_index_cancel(&id);
    let first = resolve_or_load_index(&state, &id).await;
    let Err((status_code, body)) = first else {
        panic!(
            "#13752: a lazy load whose schema chain a delete cancelled registered \
             the index and served it"
        );
    };
    assert_eq!(body.0["error"], "index_loading", "{status_code} {}", body.0);
    assert!(state.registry.get(&id).is_none(), "nothing is registered");
    assert!(
        state.cold_store.contains(&id),
        "the cold entry is kept so the next load resumes the chain"
    );

    crate::service::reindex::clear_index_cancel(&id);
    let handle = resolve_or_load_index(&state, &id)
        .await
        .unwrap_or_else(|(status, body)| {
            panic!("the second load must resolve: {status} {}", body.0)
        });
    let version = handle.read_schema_version().await.expect("schema version");
    assert_eq!(
        version, CURRENT_SCHEMA_VERSION,
        "the second load finishes the chain"
    );
    assert!(status(&state, name).await["migration_error"].is_null());
}

/// A chain that fails registers the index as faulted; a later load finishes it.
///
/// Why (#13752): the boot rule (#7979) keeps a failed index serving at its old
/// schema and reports `migration_error`; the lazy path must follow it and never
/// serve the index as if migrated.
/// What: parks a schema-5 index holding an unreadable M006 plan marker, so
/// M006 refuses to run. The resolve registers the index at schema 5 with
/// `migration_error` set, status `degraded`, and the permit free. Once the
/// marker is gone, a park and a second resolve reach the current schema with
/// the fault cleared.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_failed_chain_reports_migration_error_and_the_next_load_finishes_it() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-fail-");
    let name = "lazy-chain-13752-fail";
    let id = IndexId::new(name.to_string());
    let entry = seeded_entry(name, root);
    park_at_schema_5(&state, &entry).await;
    {
        let embedder = state.current_embedder().await.expect("mock embedder");
        let indexer = build_indexer_from_entry(&entry, &embedder)
            .await
            .expect("reopen the parked corpus");
        indexer
            .corpus_store()
            .expect("corpus")
            .write_m006_plan_sync(b"not json")
            .expect("setup: plant an unreadable plan");
    }

    let handle = resolve_or_load_index(&state, &id)
        .await
        .unwrap_or_else(|(status, body)| panic!("the lazy load must resolve: {status} {}", body.0));
    let body = status(&state, name).await;
    assert!(
        !body["migration_error"].is_null(),
        "#13752: the lazily loaded index reports no migration_error; its schema \
         chain did not run before it was registered: {body}"
    );
    assert_eq!(body["status"], "degraded", "{body}");
    assert_eq!(
        handle.read_schema_version().await.expect("schema version"),
        5
    );
    assert_eq!(
        crate::service::reindex::index_semaphore(&id).available_permits(),
        1,
        "a failed chain leaves the permit free"
    );
    handle
        .indexer
        .read()
        .await
        .corpus_store()
        .expect("corpus")
        .clear_m006_plan_sync()
        .expect("remove the unreadable plan");
    drop(handle);

    park(&state, &entry).await;
    let handle = resolve_or_load_index(&state, &id)
        .await
        .unwrap_or_else(|(status, body)| {
            panic!("the second load must resolve: {status} {}", body.0)
        });
    let version = handle.read_schema_version().await.expect("schema version");
    assert_eq!(
        version, CURRENT_SCHEMA_VERSION,
        "the next load finishes the chain"
    );
    assert!(status(&state, name).await["migration_error"].is_null());
}

/// Delete `id` through the route's core and assert it was removed.
async fn delete(state: &Arc<SearchAppState>, id: &str, delete_data: bool) {
    let params = super::DeleteIndexParams {
        delete_data,
        expected_root_path: None,
    };
    let body = super::delete_index_report(state, id, params)
        .await
        .unwrap_or_else(|(status, body)| panic!("the delete must answer: {status} {body}"));
    assert_eq!(body["removed"], true, "{body}");
}

/// An index deleted while a lazy load runs its schema chain stays deleted.
///
/// Why (#13752): a `delete_data=false` delete stops waiting for the chain,
/// deregisters and answers. The restore then registered its handle, so the
/// deleted index served again until the restart.
/// What: holds the chain past its last cancel checkpoint, deletes the index,
/// lets the chain finish, and asserts neither store holds the id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_index_deleted_while_its_lazy_chain_runs_stays_deleted() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-delete-");
    let name = "lazy-chain-13752-delete";
    let id = IndexId::new(name.to_string());
    let entry = seeded_entry(name, root);
    park_at_schema_5(&state, &entry).await;
    let embedder = state.current_embedder().await.expect("mock embedder");

    let loading = Arc::clone(&state);
    while_held_at(
        PAST_LAST_CHECKPOINT,
        move || async move {
            crate::service::lazy_restore::restore_index_on_demand(&loading, &embedder, entry).await;
        },
        delete(&state, name, false),
    )
    .await;

    assert!(
        state.registry.get(&id).is_none(),
        "#13752: the index deleted while its chain ran was registered again"
    );
    assert!(!state.cold_store.contains(&id), "nor is it parked cold");
}

/// A chain that gets its turn only after the delete finished runs nothing.
///
/// Why (#13752): the chain waits for the per-index permit with no teardown
/// guard, so a `delete_data=true` delete completes in that wait. The chain
/// then migrated the deleted corpus and saved into its directory.
/// What: holds the permit, starts the load, deletes the index with its data,
/// frees the permit, and asserts nothing is registered and the index
/// directory did not come back.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_chain_reached_after_a_delete_writes_no_file_back() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-late-");
    let name = "lazy-chain-13752-late";
    let id = IndexId::new(name.to_string());
    let mut entry = seeded_entry(name, root.clone());
    // The vector lane gives M006 a snapshot to save.
    entry.skip_vector = false;
    park_at_schema_5(&state, &entry).await;
    write_proven_source(&state, &entry).await;
    let storage = root.join(".trusty-search");
    assert!(storage.exists(), "setup: colocated storage");
    let embedder = state.current_embedder().await.expect("mock embedder");

    let permit = crate::service::reindex::index_semaphore(&id)
        .acquire_owned()
        .await
        .expect("permit");
    let loading = Arc::clone(&state);
    while_held_at(
        "schema migrations waiting for the index permit",
        move || async move {
            crate::service::lazy_restore::restore_index_on_demand(&loading, &embedder, entry).await;
        },
        async {
            delete(&state, name, true).await;
            assert!(!storage.exists(), "setup: the delete removed the data");
            drop(permit);
        },
    )
    .await;

    assert!(state.registry.get(&id).is_none(), "nothing is registered");
    assert!(
        !storage.exists(),
        "#13752: the chain wrote the deleted index's files back"
    );
}

/// A load that waited while its index was deleted restores nothing.
///
/// Why (#13752): a caller copies the cold entry and then waits for the loading
/// gate. A delete that finished in that wait had removed the entry and the
/// cancel flag, so the restore saw no delete and registered the index again.
/// What: loads a cold index through the real loader, which hands the restore
/// its copy of the entry; deletes the index to the end before the restore
/// starts; asserts that no store holds the id, that the caller is told the
/// index is unknown, and that the kept corpus file is unchanged.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_load_whose_cold_entry_a_delete_removed_registers_nothing() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-13752-stale-");
    let name = "lazy-chain-13752-stale";
    let id = IndexId::new(name.to_string());
    let entry = seeded_entry(name, root);
    let redb =
        crate::service::persistence::corpus_redb_path_for_entry(&entry).expect("corpus path");
    park_at_schema_5(&state, &entry).await;
    let embedder = state.current_embedder().await.expect("mock embedder");

    let mut kept = Vec::new();
    let answer = get_or_load_index(
        &id,
        &state.registry,
        &state.cold_store,
        BOUND,
        |copied| async {
            delete(&state, name, false).await;
            kept = std::fs::read(&redb).expect("setup: the delete kept the corpus");
            crate::service::lazy_restore::restore_index_on_demand(&state, &embedder, copied).await;
            LazyRestoreOutcome::Finished
        },
    )
    .await;

    assert!(
        state.registry.get(&id).is_none(),
        "#13752: a restore from a stale copy registered the deleted index again"
    );
    assert!(!state.cold_store.contains(&id), "nor is it parked cold");
    assert!(
        matches!(answer, Err(LazyLoadError::NotFound)),
        "a deleted index is unknown, not loading: {:?}",
        answer.err()
    );
    let after = std::fs::read(&redb).expect("read the corpus");
    assert!(after == kept, "the restore wrote to the deleted index");
}

/// Write [`SEEDED_FILE`] so that row 1..=5 is current and 1..=10 is stale, and
/// record its hash, which makes M006 delete the stale row and save.
async fn write_proven_source(state: &Arc<SearchAppState>, entry: &PersistedIndex) {
    let content = "fn f() {\n    1;\n    2;\n    3\n}\n";
    let path = entry.root_path.join(SEEDED_FILE);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("source dir");
    std::fs::write(&path, content).expect("source file");
    let embedder = state.current_embedder().await.expect("mock embedder");
    let indexer = build_indexer_from_entry(entry, &embedder)
        .await
        .expect("reopen the parked corpus");
    let hash = crate::service::reindex::hash::hash_content(content);
    indexer
        .corpus_store()
        .expect("corpus")
        .upsert_file_hashes(&[(SEEDED_FILE, hash.as_str())])
        .expect("record the hash");
}
