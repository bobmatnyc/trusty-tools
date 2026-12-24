//! #13752 — an index whose boot restore is parked runs its schema chain before
//! it serves.
//!
//! Why: a boot restore that outlasts `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS` is
//! parked cold and keeps running detached. It registered the index after
//! `spawn_index_migrations` had walked the registry, so the index served at
//! its stored schema and M006 never reached it.
//! What: a second daemon state holds the index's corpus open, so the boot
//! restore retries the open (#8600) past a 1 s deadline and is parked. Parking
//! the holder closes the corpus and lets the detached restore finish. Each
//! test then reads what the registered index holds. No sleep sets the timing:
//! the holder decides when the restore can proceed.
//! Test: `a_restore_parked_at_boot_runs_the_schema_chain_before_it_serves`,
//! `a_parked_restore_whose_chain_fails_registers_with_migration_error`,
//! `an_index_deleted_while_its_parked_boot_chain_runs_stays_deleted`,
//! `an_index_deleted_during_a_timed_out_boot_restore_is_not_parked`.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use super::restore_eager_entry;
use crate::commands::start_restore::{restore_one_index, RelocationScan};
use crate::core::chunker::{ChunkType, RawChunk};
use crate::core::migration::CURRENT_SCHEMA_VERSION;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::cold_park_index;
use crate::service::persistence::PersistedIndex;
use crate::service::persistence_loader::build_indexer_from_entry;
use crate::service::warm_boot::BoundedRestoreOutcome;
use crate::service::SearchAppState;

const TIMEOUT_ENV: &str = "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS";

/// Real-time bound on the detached restore; it fails only a hung restore.
const BOUND: Duration = Duration::from_secs(60);

/// The file both seeded rows belong to; it is never a readable file on disk.
const SEEDED_FILE: &str = "src/a.rs";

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

/// Deterministic in-test embedder — `MockEmbedder` is `cfg(test)`-gated inside
/// the LIBRARY, so it is not linked into this binary test target.
struct TestEmbedder;

#[async_trait::async_trait]
impl Embedder for TestEmbedder {
    async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(vec![0.1; 8])
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![0.1; 8]).collect())
    }
    fn dimension(&self) -> usize {
        8
    }
}

/// Sets the 1 s restore deadline and removes it again, even on panic.
struct ShortDeadline;

impl ShortDeadline {
    fn arm() -> Self {
        // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var(TIMEOUT_ENV, "1") };
        Self
    }
}

impl Drop for ShortDeadline {
    fn drop(&mut self) {
        // SAFETY: as in `arm`.
        unsafe { std::env::remove_var(TIMEOUT_ENV) };
    }
}

/// A colocated entry with the vector lane off, so no embed pass holds the
/// corpus or the permit after the restore.
fn colocated_entry(id: &str, root: PathBuf) -> PersistedIndex {
    let mut entry = PersistedIndex::new(id.to_string(), root);
    entry.colocated = true;
    entry.skip_vector = true;
    entry
}

/// A canonical tempdir root, so the restore persists no canonicalized path.
fn canonical_root(prefix: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonicalize tempdir");
    (dir, root)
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

/// Open `entry`'s corpus in a separate daemon state and keep it open.
///
/// With `schema_5` the corpus is stamped at schema 5 and holds two overlapping
/// rows of one symbol, an M006 candidate file. Without it the corpus is fresh
/// and unstamped, schema 0.
async fn hold_corpus(
    entry: &PersistedIndex,
    embedder: &Arc<dyn Embedder>,
    schema_5: bool,
) -> SearchAppState {
    let holder = SearchAppState::new(IndexRegistry::new());
    let indexer = build_indexer_from_entry(entry, embedder)
        .await
        .expect("setup: build the holder's indexer");
    let handle = holder.registry.register(IndexHandle::bare(
        IndexId::new(entry.id.clone()),
        Arc::new(RwLock::new(indexer)),
        entry.root_path.clone(),
    ));
    if schema_5 {
        let corpus = handle
            .indexer
            .read()
            .await
            .corpus_store()
            .expect("setup: a colocated entry opens its corpus");
        corpus
            .upsert_chunks(&[row(1, 10), row(1, 5)])
            .expect("setup: seed two overlapping rows");
        handle
            .write_schema_version(5)
            .await
            .expect("setup: stamp schema 5");
    }
    holder
}

/// Close the holder's corpus by parking its index cold.
async fn release(holder: &SearchAppState, entry: &PersistedIndex) {
    let id = IndexId::new(entry.id.clone());
    assert!(
        cold_park_index(
            &id,
            &holder.registry,
            &holder.cold_store,
            entry.clone(),
            || false
        )
        .await,
        "setup: the holder's index must park and close its corpus"
    );
}

/// Run the boot restore for `entry` while `holder` keeps its corpus open, and
/// assert it was parked; then release the corpus and wait for the detached
/// restore to end. Returns the daemon state the boot restore ran on.
async fn park_then_finish(
    entry: &PersistedIndex,
    embedder: &Arc<dyn Embedder>,
    holder: SearchAppState,
) -> SearchAppState {
    let id = IndexId::new(entry.id.clone());
    let state = SearchAppState::new(IndexRegistry::new());
    let deadline = ShortDeadline::arm();
    let outcome =
        restore_eager_entry(&state, embedder, entry.clone(), RelocationScan::Unavailable).await;
    drop(deadline);
    assert!(
        matches!(outcome, BoundedRestoreOutcome::TimedOut),
        "setup: the boot restore must outlast its 1 s deadline"
    );
    assert!(state.cold_store.contains(&id), "setup: parked cold");
    assert!(
        state.registry.get(&id).is_none(),
        "setup: not registered yet"
    );

    release(&holder, entry).await;
    let finished = tokio::time::timeout(BOUND, async {
        while state.cold_store.is_restore_in_flight(&id) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(finished.is_ok(), "the detached boot restore never ended");
    state
}

/// A boot restore parked by its deadline registers the index at the current
/// schema.
///
/// Why (#13752): the detached restore registered the index after the boot
/// migration spawn had run, so it served at its stored schema; against the
/// pre-fix code the version assertion reads 0.
/// What: parks the boot restore of a fresh unstamped corpus (schema 0), lets
/// it finish, and asserts the registered index is at the current schema with
/// no migration fault.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_restore_parked_at_boot_runs_the_schema_chain_before_it_serves() {
    let (_dir, root) = canonical_root("ts-13752-boot-park-");
    let entry = colocated_entry("boot-park-13752-serve", root);
    let id = IndexId::new(entry.id.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(TestEmbedder);
    let holder = hold_corpus(&entry, &embedder, false).await;

    let state = park_then_finish(&entry, &embedder, holder).await;

    let handle = state
        .registry
        .get(&id)
        .expect("the detached boot restore registers the index");
    let version = handle.read_schema_version().await.expect("schema version");
    assert_eq!(
        version, CURRENT_SCHEMA_VERSION,
        "#13752: the index parked at boot is served at schema {version}, not \
         {CURRENT_SCHEMA_VERSION}; its schema chain did not run before it was registered"
    );
    assert!(
        handle.indexer.read().await.migration_faults().is_empty(),
        "a chain that succeeded records no fault"
    );
}

/// Create the corpus at `root` with an M006 plan marker that does not parse.
///
/// What: written with redb itself, since the marker's writer is private to the
/// library; the names are those of `META_TABLE` and `META_KEY_M006_PLAN`.
fn plant_unreadable_plan(root: &std::path::Path) {
    const META: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("_meta");
    let dir = root.join(".trusty-search");
    std::fs::create_dir_all(&dir).expect("setup: storage directory");
    let db = redb::Database::create(dir.join("index.redb")).expect("setup: create the corpus");
    let txn = db.begin_write().expect("setup: write txn");
    {
        let mut meta = txn.open_table(META).expect("setup: _meta");
        meta.insert("m006_plan", b"not json".as_slice())
            .expect("setup: plant the plan");
    }
    txn.commit().expect("setup: commit");
}

/// A parked boot restore whose chain fails registers the index as faulted.
///
/// Why (#13752): the boot rule (#7979) keeps a failed index serving at its old
/// schema and reports `migration_error`; the parked restore must follow it and
/// never serve the index as if migrated. Against the pre-fix code no chain
/// runs, so no fault is recorded.
/// What: parks the boot restore of a schema-5 index holding an unreadable M006
/// plan marker, so M006 refuses to run. Asserts the registered index holds a
/// migration fault (status `degraded`) and is still at schema 5.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_parked_restore_whose_chain_fails_registers_with_migration_error() {
    let (_dir, root) = canonical_root("ts-13752-boot-fail-");
    plant_unreadable_plan(&root);
    let entry = colocated_entry("boot-park-13752-fail", root);
    let id = IndexId::new(entry.id.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(TestEmbedder);
    let holder = hold_corpus(&entry, &embedder, true).await;

    let state = park_then_finish(&entry, &embedder, holder).await;

    let handle = state
        .registry
        .get(&id)
        .expect("a failed chain still registers the index, as at boot");
    let faults = handle.indexer.read().await.migration_faults().len();
    assert!(
        faults > 0,
        "#13752: the index parked at boot reports no migration fault; its schema \
         chain did not run before it was registered"
    );
    assert_eq!(
        handle.read_schema_version().await.expect("schema version"),
        5,
        "a failed chain leaves the index at its stored schema"
    );
}

/// Delete `id` over the daemon's own RPC method, keeping its data.
///
/// What: runs on a paused-clock runtime, so the delete's 30 s wait for the
/// chain passes at once when it is the only thing left to wait for.
async fn delete(state: &SearchAppState, id: &str) {
    let state = Arc::new(state.clone());
    let frame = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "method": crate::service::rpc::writes::METHOD_INDEX_DELETE,
        "params": { "index_id": id },
    }))
    .expect("encode the frame");
    let response = tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("delete runtime")
            .block_on(async move {
                let router = trusty_common::uds::server::RpcRouter::new();
                crate::service::rpc::writes::register(router, &state)
                    .dispatch(&frame)
                    .await
            })
    })
    .await
    .expect("delete task");
    assert!(response.error.is_none(), "delete: {:?}", response.error);
    assert_eq!(response.result.expect("result")["removed"], true);
}

/// An index deleted while its parked boot restore runs the chain stays deleted.
///
/// Why (#13752): the parked boot restore registered its handle after the chain
/// without asking whether the index still existed.
/// What: parks a schema-5 entry cold, drives the boot restore, holds its chain
/// past the last cancel checkpoint, deletes the index, lets the chain finish,
/// and asserts neither store holds the id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_index_deleted_while_its_parked_boot_chain_runs_stays_deleted() {
    let (_dir, root) = canonical_root("ts-13752-boot-delete-");
    let entry = colocated_entry("boot-park-13752-delete", root);
    let id = IndexId::new(entry.id.clone());
    let embedder: Arc<dyn Embedder> = Arc::new(TestEmbedder);
    let holder = hold_corpus(&entry, &embedder, true).await;
    release(&holder, &entry).await;
    let state = SearchAppState::new(IndexRegistry::new());
    state.cold_store.register_cold_entries(vec![entry.clone()]);

    let restoring = state.clone();
    while_held_at(
        PAST_LAST_CHECKPOINT,
        move || async move {
            restore_one_index(&restoring, &embedder, entry, RelocationScan::Unavailable).await;
        },
        delete(&state, &id.0),
    )
    .await;

    assert!(
        state.registry.get(&id).is_none(),
        "#13752: the index deleted while its boot chain ran was registered again"
    );
    assert!(!state.cold_store.contains(&id), "nor is it parked cold");
}

/// A boot restore that times out after a delete does not park the index.
///
/// Why (#13752): the deadline parked the entry it was started with, so a
/// deleted index came back cold and the next query loaded it.
/// What: starts the boot restore of a registered entry whose corpus another
/// state holds open, deletes it before the 1 s deadline, and asserts neither
/// store holds the id at the deadline or after the detached restore ends.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_index_deleted_during_a_timed_out_boot_restore_is_not_parked() {
    let (_dir, root) = canonical_root("ts-13752-boot-late-");
    let entry = colocated_entry("boot-park-13752-late", root);
    let id = IndexId::new(entry.id.clone());
    crate::service::persistence::upsert_index_registry_entry(entry.clone()).expect("persist");
    let embedder: Arc<dyn Embedder> = Arc::new(TestEmbedder);
    let holder = hold_corpus(&entry, &embedder, true).await;
    let state = SearchAppState::new(IndexRegistry::new());

    let deadline = ShortDeadline::arm();
    let (outcome, ()) = tokio::join!(
        restore_eager_entry(
            &state,
            &embedder,
            entry.clone(),
            RelocationScan::Unavailable
        ),
        async {
            while !state.cold_store.is_restore_in_flight(&id) {
                tokio::task::yield_now().await;
            }
            // Let the restore pass its start before the delete lands.
            tokio::time::sleep(Duration::from_millis(200)).await;
            delete(&state, &id.0).await;
        }
    );
    drop(deadline);
    assert!(
        matches!(outcome, BoundedRestoreOutcome::TimedOut),
        "setup: the boot restore must outlast its 1 s deadline"
    );
    assert!(
        !state.cold_store.contains(&id),
        "#13752: the deleted index was parked cold, so the next query loads it"
    );

    release(&holder, &entry).await;
    let finished = tokio::time::timeout(BOUND, async {
        while state.cold_store.is_restore_in_flight(&id) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(finished.is_ok(), "the detached boot restore never ended");
    assert!(
        state.registry.get(&id).is_none(),
        "#13752: the deleted index was registered by the detached restore"
    );
}
