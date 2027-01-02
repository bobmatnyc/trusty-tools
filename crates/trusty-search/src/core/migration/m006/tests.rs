//! Tests for M006 (issue #12402).
//!
//! Why: M006 deletes durable rows at upgrade, so each acceptance criterion is
//! asserted on what the index holds afterwards: the duplicate pair returns
//! once (AC1), the count matches a force reindex of the same tree (AC2), no
//! current row is deleted and no store keeps an id redb lost (AC3), a stopped
//! pass resumes and a second run changes nothing (AC4), and window vectors
//! come through unchanged.
//! What: a real tempdir tree, a redb corpus and a usearch store, wired to the
//! chunking `MockEmbedder` (one token per whitespace word, window 20). Rows
//! are seeded through `commit_parsed_batch` the way the pre-#12315 batch
//! writer left them: a long function's whole row beside its windows, and a
//! function's old line span beside its new one.
//! Every test carries `#[serial_test::parallel]`: the fixture attaches a
//! corpus, which writes the index-identity file (#11445, IDENTITY_REACHING).
//! Test: this file.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::RwLock;

use super::plan::{M006Plan, PlanFile};
use super::scan::{build_plan, candidate_files, stale_ids};
use super::*;
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::indexer::{CodeIndexer, ParsedBatch};
use crate::core::migration::{run_migrations, MigrationRegistry, CURRENT_SCHEMA_VERSION};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::store::{UsearchStore, VectorStore};
use crate::service::reindex::hash::{hash_content, hashes_for};
use crate::service::server::{index_status_report, SearchAppState};

const DIM: usize = 64;
/// The chunking mock's window: a 40-line function of 4-word lines is ~160
/// tokens and splits into many windows.
const WINDOW: usize = 20;

/// A Rust function of 40 body lines, long enough to split at [`WINDOW`].
fn long_fn(name: &str) -> String {
    let body: Vec<String> = (0..40).map(|i| format!("    let v{i} = {i};")).collect();
    format!("fn {name}() {{\n{}\n}}\n", body.join("\n"))
}

/// A short function placed after `blank` empty lines.
fn shifted_fn(blank: usize) -> String {
    format!("{}fn alpha() {{\n    1\n}}\n", "\n".repeat(blank))
}

/// A deterministic vector for `text`, so a kept vector is recognisable.
fn seed_vector(text: &str) -> Vec<f32> {
    let h = crate::service::reindex::hash::hash_content(text);
    (0..DIM)
        .map(|i| f32::from(h.as_bytes()[i % 64]) / 255.0 + 0.01)
        .collect()
}

struct Fx {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    handle: IndexHandle,
    store: Arc<UsearchStore>,
    corpus: Arc<CorpusStore>,
}

/// A schema-5 index over `files`, under an id no other test uses.
///
/// What: `window` `Some` wires the chunking mock; `None` wires a mock that
/// reports no window. The corpus starts empty; [`seed`] fills it.
fn fixture(tag: &str, window: Option<usize>, files: &[(&str, &str)]) -> Fx {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let id = format!("m006-{tag}-{n}");
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join(".trusty-search")).expect("store dir");
    for (path, content) in files {
        let abs = root.join(path);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(abs, content).expect("write source");
    }
    let (handle, store, corpus) = open_index(&id, &root, window);
    corpus.write_schema_version_sync(5).expect("stamp v5");
    Fx {
        _tmp: tmp,
        root,
        handle,
        store,
        corpus,
    }
}

/// Open the index at `root` as a daemon start does; the vector store and the
/// chunk map start empty.
fn open_index(
    id: &str,
    root: &std::path::Path,
    window: Option<usize>,
) -> (IndexHandle, Arc<UsearchStore>, Arc<CorpusStore>) {
    let path = root.join(".trusty-search").join("index.redb");
    let corpus = Arc::new(CorpusStore::open(&path).expect("corpus"));
    let mock = match window {
        Some(w) => MockEmbedder::new(DIM).with_chunking(w),
        None => MockEmbedder::new(DIM),
    };
    let embedder: Arc<dyn Embedder> = Arc::new(mock);
    let store = Arc::new(UsearchStore::new(DIM).expect("usearch"));
    let mut indexer = CodeIndexer::new(id, root)
        .with_storage_layout(crate::service::storage_layout::StorageLayout::Colocated)
        .with_components(embedder, Arc::clone(&store) as Arc<dyn VectorStore>);
    indexer.set_corpus_store(Arc::clone(&corpus));
    let handle = IndexHandle::bare(
        IndexId::new(id),
        Arc::new(RwLock::new(indexer)),
        root.to_path_buf(),
    );
    (handle, store, corpus)
}

/// `path`'s chunks as the plain parse and as the window split make them; the
/// split returns the parse unchanged when the embedder reports no window.
async fn outputs(fx: &Fx, path: &str) -> (Vec<RawChunk>, Vec<RawChunk>) {
    let content = std::fs::read_to_string(fx.root.join(path)).expect("read source");
    let indexer = fx.handle.indexer.read().await;
    let whole = indexer
        .parse_files_only(vec![(path.to_string(), content)])
        .await
        .expect("parse")
        .chunks;
    let (windows, _headers) = indexer.split_for_embed(whole.clone()).await.expect("split");
    (whole, windows)
}

/// Record the content of `path` on disk as its indexed revision, as a
/// reindex batch does once every chunk landed.
fn record_indexed(fx: &Fx, path: &str) {
    let text = std::fs::read_to_string(fx.root.join(path)).expect("read source");
    let hash = crate::service::reindex::hash::hash_content(&text);
    fx.corpus
        .upsert_file_hashes(&[(path, &hash)])
        .expect("record the hash");
}

/// Commit `chunks` with a seeded vector each, as one batch, deduplicated by
/// id, and record each file's content on disk as its indexed revision.
async fn seed(fx: &Fx, chunks: Vec<RawChunk>) {
    let mut seen = HashSet::new();
    let chunks: Vec<RawChunk> = chunks
        .into_iter()
        .filter(|c| seen.insert(c.id.clone()))
        .collect();
    let embeddings = chunks
        .iter()
        .map(|c| Some(seed_vector(&c.content)))
        .collect();
    let vector_count = chunks.len();
    let files: HashSet<String> = chunks.iter().map(|c| c.file.clone()).collect();
    let parsed = ParsedBatch {
        chunks,
        embeddings,
        entities_by_file: Vec::new(),
        parse_ms: 0,
        embed_ms: 0,
        vector_count,
    };
    fx.handle
        .indexer
        .read()
        .await
        .commit_parsed_batch(parsed, false)
        .await
        .expect("seed commit");
    for file in &files {
        record_indexed(fx, file);
    }
}

/// `chunk` moved to `start..=end`, under the id the chunker gives that span.
fn at_span(chunk: &RawChunk, start: usize, end: usize) -> RawChunk {
    let mut c = chunk.clone();
    c.start_line = start;
    c.end_line = end;
    c.id = crate::core::chunk_id::make(
        &c.file,
        c.chunk_type.as_str(),
        c.function_name.as_deref().unwrap_or(""),
        start,
        end,
    );
    c
}

fn ids(chunks: &[RawChunk]) -> HashSet<String> {
    chunks.iter().map(|c| c.id.clone()).collect()
}

fn stored(fx: &Fx) -> HashSet<String> {
    fx.corpus.list_chunk_ids().expect("list ids")
}

/// The AC1 tree: `src/place.rs` holds `bind_temp_beside`, stored whole and as
/// its windows. Returns the fixture, the parent id and the window ids.
async fn parent_beside_windows(tag: &str) -> (Fx, String, HashSet<String>) {
    let content = long_fn("bind_temp_beside");
    let fx = fixture(tag, Some(WINDOW), &[("src/place.rs", content.as_str())]);
    let (whole, windows) = outputs(&fx, "src/place.rs").await;
    assert_eq!(whole.len(), 1, "the plain parse keeps one chunk");
    assert!(windows.len() > 1, "the function splits at the window");
    let parent = whole[0].id.clone();
    let window_ids = ids(&windows);
    assert!(!window_ids.contains(&parent));
    seed(&fx, whole.into_iter().chain(windows).collect()).await;
    (fx, parent, window_ids)
}

#[test]
#[serial_test::parallel]
fn m006_advances_exactly_one_version() {
    let m = M006DropSupersededChunks;
    assert_eq!(m.source_version(), 5);
    assert_eq!(m.target_version(), 6);
    assert_eq!(m.target_version(), CURRENT_SCHEMA_VERSION);
    assert!(m.description().contains("M006"));
}

/// Overlapping spans of one symbol select the file; distinct symbols, a
/// repeated identical span and unparseable ids do not.
#[test]
#[serial_test::parallel]
fn candidate_files_selects_overlapping_spans_of_one_symbol() {
    let ids: Vec<String> = vec![
        "a.rs::Function::f::84::114".into(),
        "a.rs::Function::f::84::107".into(),
        "b.rs::Function::g::1::5".into(),
        "b.rs::Function::h::3::9".into(),
        "c.rs::Function::e::1::1".into(),
        "c.rs::Function::e::1::1::dup::1".into(),
        "d.rs:1:20".into(),
        "d.rs:10:30".into(),
        "not an id".into(),
    ];
    let found = candidate_files(&ids);
    assert_eq!(found.keys().cloned().collect::<Vec<_>>(), vec!["a.rs"]);
    assert_eq!(
        found["a.rs"].len(),
        2,
        "every stored id of the file is listed"
    );
}

/// Per row: a stale id goes only when a stored fresh id of the same symbol
/// overlaps it; fresh, unparseable and positional ids always stay.
#[test]
#[serial_test::parallel]
fn stale_ids_deletes_only_rows_a_stored_current_sibling_replaces() {
    let fresh: HashSet<String> = [
        "a.rs::Function::f::84::107",
        "a.rs::Function::g::1::9",
        "a.rs::Function::h::50::60",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let stored: Vec<String> = vec![
        // stale parent; its fresh window is stored: deleted
        "a.rs::Function::f::84::114".into(),
        "a.rs::Function::f::84::107".into(),
        // stale span of g with no overlap with g's stored fresh span: kept
        "a.rs::Function::g::20::30".into(),
        "a.rs::Function::g::1::9".into(),
        // stale span of h; h's fresh id is not stored: kept
        "a.rs::Function::h::48::58".into(),
        // positional and unparseable ids: kept
        "a.rs:1:200".into(),
        "not an id".into(),
    ];
    let found = stale_ids(&stored, &[fresh]);
    assert_eq!(found.stale, vec!["a.rs::Function::f::84::114".to_string()]);
    assert_eq!(
        found.replaced_by,
        vec!["a.rs::Function::f::84::107".to_string()]
    );
    assert!(found.unreplaced, "the kept stale rows are reported");
    assert!(
        stale_ids(&stored, &[HashSet::new()]).stale.is_empty(),
        "no fresh row, no delete"
    );
}

/// AC1: the pre-fix pair (whole function beside its windows) is stored once.
#[tokio::test]
#[serial_test::parallel]
async fn m006_drops_the_stale_parent_and_keeps_the_windows() {
    let (fx, parent, windows) = parent_beside_windows("ac1").await;

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(stored(&fx), windows, "only the windows remain");
    assert_eq!(report.rows_planned, 1);
    assert_eq!(report.files_pruned, 1);
    assert_eq!(report.vectors_dropped, 1);
    assert!(
        !fx.store.contains(&parent).await,
        "the parent's vector is gone"
    );
    let indexer = fx.handle.indexer.read().await;
    assert!(!indexer.chunks.read().await.contains_key(&parent));
    assert!(
        fx.corpus.read_m006_plan_sync().expect("plan").is_none(),
        "a finished pass leaves no marker"
    );
}

/// A line-shift edit's old span is deleted; the new span stays.
#[tokio::test]
#[serial_test::parallel]
async fn m006_drops_an_old_line_span_after_a_shift() {
    let content = shifted_fn(2);
    let fx = fixture("shift", Some(WINDOW), &[("src/shift.rs", content.as_str())]);
    let (_, current) = outputs(&fx, "src/shift.rs").await;
    assert_eq!(current.len(), 1);
    let old = at_span(&current[0], 1, 3);
    let old_id = old.id.clone();
    assert_ne!(
        old_id, current[0].id,
        "precondition: the shift changes the id"
    );
    seed(&fx, vec![old, current[0].clone()]).await;

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(stored(&fx), ids(&current));
    assert!(!fx.store.contains(&old_id).await);
}

/// The AC2/AC3 tree: a split function beside its parent, a line-shifted
/// function beside its old span, and a clean file.
async fn three_files(tag: &str) -> (Fx, HashSet<String>, Vec<String>) {
    let place = long_fn("bind_temp_beside");
    let shift = shifted_fn(2);
    let plain = "fn beta() {\n    2\n}\n".to_string();
    let fx = fixture(
        tag,
        Some(WINDOW),
        &[
            ("src/place.rs", place.as_str()),
            ("src/shift.rs", shift.as_str()),
            ("src/plain.rs", plain.as_str()),
        ],
    );
    let mut current = HashSet::new();
    let mut rows = Vec::new();
    let mut stale = Vec::new();
    for path in ["src/place.rs", "src/shift.rs", "src/plain.rs"] {
        let (whole, windows) = outputs(&fx, path).await;
        current.extend(ids(&windows));
        if path == "src/place.rs" {
            stale.push(whole[0].id.clone());
            rows.extend(whole);
        }
        if path == "src/shift.rs" {
            let old = at_span(&windows[0], 1, 3);
            stale.push(old.id.clone());
            rows.push(old);
        }
        rows.extend(windows);
    }
    seed(&fx, rows).await;
    (fx, current, stale)
}

/// AC2: the count after the pass is the count a force reindex of the same
/// tree commits (the windowed parse of every file). The criterion allows 1%;
/// on this tree the two are equal.
#[tokio::test]
#[serial_test::parallel]
async fn m006_leaves_the_chunk_count_a_force_reindex_would() {
    let (fx, current, _) = three_files("ac2").await;
    let before = fx.corpus.chunk_count().expect("count");
    assert!(
        before > current.len(),
        "precondition: duplicates are stored"
    );

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    let after = fx.corpus.chunk_count().expect("count");
    let force = current.len();
    assert!(
        after.abs_diff(force) * 100 <= force,
        "after {after} vs force reindex {force}"
    );
    assert_eq!(after, force);
}

/// AC3: no current row is deleted, and the chunk map, BM25, the vector store
/// and the symbol graph hold no id redb lost.
#[tokio::test]
#[serial_test::parallel]
async fn m006_deletes_no_current_row_and_leaves_no_orphan_id() {
    let (fx, current, stale) = three_files("ac3").await;

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    let held = stored(&fx);
    assert!(current.is_subset(&held), "a current row was deleted");
    assert_eq!(held, current);
    let indexer = fx.handle.indexer.read().await;
    for id in indexer.chunks.read().await.keys() {
        assert!(held.contains(id), "chunk map keeps {id}");
    }
    assert_eq!(
        indexer.bm25.read().await.len(),
        held.len(),
        "BM25 doc count"
    );
    assert_eq!(fx.store.len().await.expect("len"), held.len());
    for id in &held {
        assert!(
            fx.store.contains(id).await,
            "current row lost its vector: {id}"
        );
    }
    let graph = indexer.snapshot_symbol_graph().await;
    for id in &stale {
        assert!(!fx.store.contains(id).await, "vector kept for {id}");
        assert!(graph.symbol_for_chunk(id).is_none(), "graph kept {id}");
    }
}

/// The window vectors survive: nothing is re-embedded, and each window keeps
/// the vector it had before the pass.
#[tokio::test]
#[serial_test::parallel]
async fn window_vectors_survive_m006_unchanged() {
    let (fx, _parent, windows) = parent_beside_windows("vectors").await;
    let before = fx.store.len().await.expect("len");
    let texts: Vec<(String, String)> = fx
        .corpus
        .load_all_chunks()
        .expect("load")
        .into_iter()
        .filter(|c| windows.contains(&c.id))
        .map(|c| (c.id, c.content))
        .collect();
    assert_eq!(texts.len(), windows.len());

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(fx.store.len().await.expect("len"), before - 1);
    for (id, text) in &texts {
        let hits = fx
            .store
            .search(&seed_vector(text), 1)
            .await
            .expect("search");
        assert_eq!(
            hits.first().map(|h| h.chunk_id.as_str()),
            Some(id.as_str()),
            "window {id} no longer answers with its own vector"
        );
    }
}

/// The error arm: a failed redb delete fails the pass, keeps schema 5 and the
/// marker, and deletes nothing. A pass that warned and carried on would
/// stamp 6 over the stale rows.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_redb_delete_keeps_schema_5_and_the_marker() {
    let (fx, parent, _) = parent_beside_windows("redb-fail").await;
    let id = fx.handle.id.to_string();
    crate::core::indexer::TEST_FAIL_CHUNK_DELETE
        .lock()
        .expect("seam")
        .push(id.clone());
    let outcome = run_migrations(&fx.handle, &MigrationRegistry::new()).await;
    crate::core::indexer::TEST_FAIL_CHUNK_DELETE
        .lock()
        .expect("seam")
        .retain(|x| *x != id);

    assert!(outcome.is_err(), "the failed delete must fail the chain");
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_some());
    assert!(stored(&fx).contains(&parent), "nothing was deleted");
    assert!(fx.store.contains(&parent).await);
}

/// A failed vector drop fails the pass after the redb delete; the next run
/// finishes it from the marker and stamps 6.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_vector_drop_keeps_schema_5_and_the_marker() {
    let (fx, parent, windows) = parent_beside_windows("vec-fail").await;
    let id = fx.handle.id.to_string();
    crate::core::indexer::TEST_FAIL_M006_VECTOR_DROP
        .lock()
        .expect("seam")
        .push(id.clone());
    let failed = run_migrations(&fx.handle, &MigrationRegistry::new()).await;
    crate::core::indexer::TEST_FAIL_M006_VECTOR_DROP
        .lock()
        .expect("seam")
        .retain(|x| *x != id);

    assert!(
        failed.is_err(),
        "the failed vector drop must fail the chain"
    );
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_some());
    assert!(
        fx.store.contains(&parent).await,
        "precondition: vector left"
    );

    run_migrations(&fx.handle, &MigrationRegistry::new())
        .await
        .expect("the retry finishes the pass");
    assert_eq!(
        fx.handle.read_schema_version().await.expect("version"),
        CURRENT_SCHEMA_VERSION
    );
    assert!(
        !fx.store.contains(&parent).await,
        "the retry drops the vector"
    );
    assert_eq!(stored(&fx), windows);
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_none());
}

/// AC4: a pass stopped after its redb deletes resumes from the marker and
/// drops the vectors of rows redb already lost.
#[tokio::test]
#[serial_test::parallel]
async fn m006_resumes_after_a_crash_between_the_redb_delete_and_the_vector_drop() {
    let (fx, parent, windows) = parent_beside_windows("resume").await;
    let corpus = Arc::clone(&fx.corpus);
    let (plan, _) = build_plan(&fx.handle, &corpus, true).await.expect("plan");
    assert_eq!(plan.stale_count(), 1);
    plan.store(&corpus).await.expect("store plan");
    // The crash: the redb delete committed, the process died before the rest.
    corpus
        .delete_chunks(std::slice::from_ref(&parent))
        .expect("redb delete");
    assert!(fx.store.contains(&parent).await);

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("resume");

    assert_eq!(report.files_planned, 1, "resumed from the stored plan");
    assert!(
        !fx.store.contains(&parent).await,
        "the orphan vector is dropped"
    );
    assert_eq!(stored(&fx), windows);
    assert!(corpus.read_m006_plan_sync().expect("plan").is_none());
}

/// AC4: a second run plans nothing and changes nothing.
#[tokio::test]
#[serial_test::parallel]
async fn a_second_m006_run_is_a_no_op() {
    let (fx, _, _) = parent_beside_windows("twice").await;
    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("first run");
    let held = stored(&fx);
    let vectors = fx.store.len().await.expect("len");

    let second = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("second run");

    assert_eq!(second.rows_planned, 0);
    assert_eq!(second.files_pruned, 0);
    assert_eq!(second.vectors_dropped, 0);
    assert_eq!(stored(&fx), held);
    assert_eq!(fx.store.len().await.expect("len"), vectors);
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_none());
}

/// The production chain takes a schema-5 index to 6 and removes the parent.
#[tokio::test]
#[serial_test::parallel]
async fn m006_runs_through_the_production_chain() {
    let (fx, parent, _) = parent_beside_windows("chain").await;
    run_migrations(&fx.handle, &MigrationRegistry::new())
        .await
        .expect("chain");
    assert_eq!(
        fx.handle.read_schema_version().await.expect("version"),
        CURRENT_SCHEMA_VERSION
    );
    assert!(!stored(&fx).contains(&parent));
}

/// With the deferred-split switch off, an embedder that reports no window is
/// an unknown window: the pass fails and deletes nothing. With the switch on
/// the same embedder never splits, and the old span goes.
#[tokio::test]
#[serial_test::parallel]
async fn an_unknown_window_fails_and_deletes_nothing() {
    let content = shifted_fn(2);
    let fx = fixture("no-window", None, &[("src/shift.rs", content.as_str())]);
    let (current, _) = outputs(&fx, "src/shift.rs").await;
    let old = at_span(&current[0], 1, 3);
    let old_id = old.id.clone();
    seed(&fx, vec![old, current[0].clone()]).await;

    let err = M006DropSupersededChunks
        .run_with_switch(&fx.handle, false)
        .await
        .expect_err("an unknown window must fail the pass");
    assert!(format!("{err:#}").contains("input window"), "{err:#}");
    assert!(stored(&fx).contains(&old_id), "nothing was deleted");
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_none());

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("with the switch on, no window means no split");
    assert_eq!(stored(&fx), ids(&current));
}

/// A stale row with no stored current sibling is kept: here the stored
/// rows are the whole function and an old span, and none of the windows
/// that replace them is stored.
#[tokio::test]
#[serial_test::parallel]
async fn m006_keeps_a_stale_row_with_no_stored_current_sibling() {
    let content = long_fn("bind_temp_beside");
    let fx = fixture(
        "no-sibling",
        Some(WINDOW),
        &[("src/place.rs", content.as_str())],
    );
    let (whole, _windows) = outputs(&fx, "src/place.rs").await;
    let old = at_span(&whole[0], 1, 30);
    let rows = vec![whole[0].clone(), old];
    let before = ids(&rows);
    seed(&fx, rows).await;

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(report.rows_planned, 0);
    assert_eq!(stored(&fx), before, "every row is kept");
}

/// The per-row rule: a file whose other current chunk was never stored
/// still loses the stale row that overlaps a stored current sibling.
#[tokio::test]
#[serial_test::parallel]
async fn m006_drops_a_stale_row_when_another_current_chunk_is_unstored() {
    let content = format!("{}fn beta() {{\n    2\n}}\n", shifted_fn(2));
    let fx = fixture(
        "unstored",
        Some(WINDOW),
        &[("src/two.rs", content.as_str())],
    );
    let (_, current) = outputs(&fx, "src/two.rs").await;
    let alpha = current
        .iter()
        .find(|c| c.function_name.as_deref() == Some("alpha"))
        .expect("alpha chunk")
        .clone();
    assert!(
        current
            .iter()
            .any(|c| c.function_name.as_deref() == Some("beta")),
        "precondition: beta is a current chunk"
    );
    let old = at_span(&alpha, 1, 3);
    let old_id = old.id.clone();
    // beta's current row is never stored.
    seed(&fx, vec![old, alpha.clone()]).await;

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(report.rows_planned, 1);
    let held = stored(&fx);
    assert!(!held.contains(&old_id), "the stale alpha span is deleted");
    assert!(held.contains(&alpha.id), "the current alpha row stays");
    assert!(!fx.store.contains(&old_id).await);
}

/// A failed snapshot save keeps schema 5 and the marker; the retry in the
/// same process drops no new vector but must still save the snapshot
/// before it stamps 6.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_snapshot_save_is_saved_by_the_retry_before_schema_6() {
    let (fx, parent, windows) = parent_beside_windows("save-fail").await;
    let id = fx.handle.id.to_string();
    super::prune::TEST_FAIL_M006_SAVE
        .lock()
        .expect("seam")
        .push(id.clone());
    let failed = run_migrations(&fx.handle, &MigrationRegistry::new()).await;
    super::prune::TEST_FAIL_M006_SAVE
        .lock()
        .expect("seam")
        .retain(|x| *x != id);

    assert!(failed.is_err(), "the failed save must fail the chain");
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    assert!(fx.corpus.read_m006_plan_sync().expect("plan").is_some());

    run_migrations(&fx.handle, &MigrationRegistry::new())
        .await
        .expect("the retry finishes the pass");
    assert_eq!(
        fx.handle.read_schema_version().await.expect("version"),
        CURRENT_SCHEMA_VERSION
    );
    let path = crate::core::migration::m005::resolve_hnsw_path(&fx.handle)
        .await
        .expect("snapshot path");
    let on_disk = UsearchStore::load_from(&path)
        .await
        .expect("load snapshot")
        .expect("the retry wrote the snapshot");
    assert!(!on_disk.contains(&parent).await, "snapshot keeps {parent}");
    for w in &windows {
        assert!(on_disk.contains(w).await, "snapshot lost window {w}");
    }
}

/// The stored text of `id`, read before the pass deletes its row.
fn text_of(fx: &Fx, id: &str) -> String {
    fx.corpus
        .load_all_chunks()
        .expect("load")
        .into_iter()
        .find(|c| c.id == id)
        .expect("stored row")
        .content
}

/// The snapshot on disk, opened as the next daemon start opens it, holds
/// exactly `windows`: `parent` is neither mapped nor a search answer, even to
/// a query with the vector `parent_text` was seeded with.
async fn assert_reopen_lost_only(
    fx: &Fx,
    parent: &str,
    parent_text: &str,
    windows: &HashSet<String>,
) {
    let path = crate::core::migration::m005::resolve_hnsw_path(&fx.handle)
        .await
        .expect("snapshot path");
    let reopened = UsearchStore::load_from(&path)
        .await
        .expect("load snapshot")
        .expect("a snapshot is on disk");
    assert!(!reopened.contains(parent).await, "{parent} came back");
    assert_eq!(reopened.len().await.expect("len"), windows.len());
    for w in windows {
        assert!(reopened.contains(w).await, "the snapshot lost window {w}");
    }
    let hits = reopened
        .search(&seed_vector(parent_text), windows.len() + 1)
        .await
        .expect("search");
    let found: HashSet<String> = hits.into_iter().map(|h| h.chunk_id).collect();
    assert!(!found.is_empty(), "the reopened store answers nothing");
    assert!(found.is_subset(windows), "a removed vector still answers");
}

/// M006 drops its vectors without a whole-graph rebuild: the churn the drop
/// adds is still counted afterwards, and only a rebuild clears it. The drop
/// still reaches the snapshot on disk.
#[tokio::test]
#[serial_test::parallel]
async fn m006_drops_vectors_without_a_whole_graph_rebuild() {
    let (fx, parent, windows) = parent_beside_windows("no-rebuild").await;
    let text = text_of(&fx, &parent);
    let churn = fx.store.churn_since_compact();

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(report.vectors_dropped, 1);
    assert!(!fx.store.contains(&parent).await);
    assert_reopen_lost_only(&fx, &parent, &text, &windows).await;
    assert_eq!(
        fx.store.churn_since_compact(),
        churn + 1,
        "M006 rebuilt the whole vector graph"
    );
}

/// The store a daemon start loads is an mmap view, whose snapshot save is a
/// no-op: the removals persist through the tombstone file alone. They survive
/// a reopen, and the pass neither rebuilds nor copies the graph to the heap.
#[tokio::test]
#[serial_test::parallel]
async fn m006_on_a_view_mode_store_keeps_its_removals_across_a_reopen() {
    let (mut fx, parent, windows) = parent_beside_windows("view").await;
    let text = text_of(&fx, &parent);
    let path = crate::core::migration::m005::resolve_hnsw_path(&fx.handle)
        .await
        .expect("snapshot path");
    fx.store.save(&path).await.expect("save the seeded store");
    let view = UsearchStore::load_from(&path)
        .await
        .expect("load snapshot")
        .expect("the seeded store was saved");
    fx.store = Arc::new(view);
    fx.handle
        .indexer
        .write()
        .await
        .set_store(Arc::clone(&fx.store) as Arc<dyn VectorStore>);
    assert!(fx.store.in_view_mode(), "precondition: a view-mode store");
    assert!(fx.store.contains(&parent).await, "precondition: held");

    run_migrations(&fx.handle, &MigrationRegistry::new())
        .await
        .expect("chain");

    assert_eq!(
        fx.handle.read_schema_version().await.expect("version"),
        CURRENT_SCHEMA_VERSION
    );
    assert!(!fx.store.contains(&parent).await);
    assert_reopen_lost_only(&fx, &parent, &text, &windows).await;
    assert!(
        fx.store.in_view_mode(),
        "M006 replaced the view with a rebuilt graph"
    );
    assert_eq!(fx.store.promotions(), 0, "the graph was copied to the heap");
}

/// AC4: a pass stopped after the first file's redb delete resumes and
/// finishes both files.
#[tokio::test]
#[serial_test::parallel]
async fn m006_resumes_after_a_crash_between_two_files_deletes() {
    let a = long_fn("first_long");
    let b = long_fn("second_long");
    let fx = fixture(
        "two-files",
        Some(WINDOW),
        &[("src/a.rs", a.as_str()), ("src/b.rs", b.as_str())],
    );
    let mut parents = Vec::new();
    let mut rows = Vec::new();
    let mut current = HashSet::new();
    for path in ["src/a.rs", "src/b.rs"] {
        let (whole, windows) = outputs(&fx, path).await;
        parents.push(whole[0].id.clone());
        current.extend(ids(&windows));
        rows.extend(whole);
        rows.extend(windows);
    }
    seed(&fx, rows).await;
    let corpus = Arc::clone(&fx.corpus);
    let (plan, _) = build_plan(&fx.handle, &corpus, true).await.expect("plan");
    assert_eq!(plan.stale_count(), 2);
    plan.store(&corpus).await.expect("store plan");
    // The crash: the first file's delete committed, the second's did not.
    corpus
        .delete_chunks(&[parents[0].clone()])
        .expect("redb delete");

    M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("resume");

    assert_eq!(stored(&fx), current);
    for p in &parents {
        assert!(!fx.store.contains(p).await, "vector kept for {p}");
    }
    assert!(corpus.read_m006_plan_sync().expect("plan").is_none());
}

/// A file edited between the plan and the delete keeps its rows; its own
/// re-index replaces them.
#[tokio::test]
#[serial_test::parallel]
async fn m006_leaves_a_file_edited_since_the_plan() {
    let (fx, parent, _) = parent_beside_windows("edited").await;
    let corpus = Arc::clone(&fx.corpus);
    let (plan, _) = build_plan(&fx.handle, &corpus, true).await.expect("plan");
    plan.store(&corpus).await.expect("store plan");
    std::fs::write(fx.root.join("src/place.rs"), long_fn("renamed")).expect("edit");

    let report = M006DropSupersededChunks
        .run_with_switch(&fx.handle, true)
        .await
        .expect("M006");

    assert_eq!(report.files_changed, 1);
    assert_eq!(report.files_pruned, 0);
    assert!(
        stored(&fx).contains(&parent),
        "an edited file is not pruned"
    );
    assert!(fx.store.contains(&parent).await);
    assert!(corpus.read_m006_plan_sync().expect("plan").is_none());
}

/// The plan round-trips through `_meta`.
#[tokio::test]
#[serial_test::parallel]
async fn m006_plan_roundtrips_through_the_corpus_meta_table() {
    let fx = fixture("plan", Some(WINDOW), &[]);
    let plan = M006Plan {
        files: vec![PlanFile {
            path: "src/a.rs".into(),
            content_hash: crate::service::reindex::hash::hash_content("fn a() {}"),
            stale: vec!["src/a.rs::Function::a::1::9".into()],
            replaced_by: vec!["src/a.rs::Function::a::1::4".into()],
            recheck: true,
            rows_digest: Some(hash_content("rows")),
        }],
    };
    plan.store(&fx.corpus).await.expect("store");
    assert_eq!(M006Plan::load(&fx.corpus).await.expect("load"), Some(plan));
    M006Plan::clear(&fx.corpus).await.expect("clear");
    assert_eq!(M006Plan::load(&fx.corpus).await.expect("load"), None);
}

/// An unreadable marker fails closed: the chain errs and the schema stays 5.
#[tokio::test]
#[serial_test::parallel]
async fn an_unreadable_m006_plan_fails_closed() {
    let (fx, parent, _) = parent_beside_windows("bad-plan").await;
    fx.corpus
        .write_m006_plan_sync(b"not json")
        .expect("plant a bad plan");

    let outcome = run_migrations(&fx.handle, &MigrationRegistry::new()).await;

    assert!(outcome.is_err(), "an unreadable plan must refuse");
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    assert!(stored(&fx).contains(&parent));
}

/// `long_fn(name)` with one early line longer, so the later window
/// boundaries move and the earlier ones do not.
fn long_fn_v2(name: &str) -> String {
    long_fn(name).replace(
        "    let v12 = 12;",
        "    let v12 = 12 + 1 + 2 + 3 + 4 + 5 + 6;",
    )
}

/// Run an ordinary (not force) reindex over `fx`; returns the stored ids.
async fn ordinary_reindex(fx: Fx) -> HashSet<String> {
    let Fx {
        _tmp,
        root: _,
        handle,
        store,
        corpus,
    } = fx;
    // The staged swap needs the only corpus reference.
    drop(corpus);
    drop(store);
    reindex(&Arc::new(handle)).await
}

/// The ordinary reindex of [`ordinary_reindex`] on a handle already shared.
async fn reindex(handle: &Arc<IndexHandle>) -> HashSet<String> {
    let progress = Arc::new(crate::service::reindex::ReindexProgress::new());
    crate::service::reindex::spawn_reindex_awaitable(Arc::clone(handle), progress, false)
        .await
        .expect("reindex");
    let corpus = handle.indexer.read().await.corpus_store().expect("corpus");
    corpus.list_chunk_ids().expect("ids")
}

/// The production chain succeeds and stamps the current schema.
async fn migrate(fx: &Fx) {
    run_migrations(&fx.handle, &MigrationRegistry::new())
        .await
        .expect("chain");
    assert_eq!(
        fx.handle.read_schema_version().await.expect("version"),
        CURRENT_SCHEMA_VERSION
    );
}

/// An edit on disk that was never indexed costs no window of the indexed
/// revision, also when the file is reverted before the next reindex.
///
/// The control run without the chain shows the reindex alone loses nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_unindexed_edit_costs_no_window_of_the_indexed_revision() {
    for run_chain in [false, true] {
        let v1 = long_fn("bind_temp_beside");
        let fx = fixture("v1-v2", Some(WINDOW), &[("src/place.rs", v1.as_str())]);
        let path = fx.root.join("src/place.rs");
        {
            let indexer = fx.handle.indexer.read().await;
            indexer
                .index_file("src/place.rs", &v1)
                .await
                .expect("index v1");
        }
        let before = stored(&fx);
        std::fs::write(&path, long_fn_v2("bind_temp_beside")).expect("edit");
        if run_chain {
            migrate(&fx).await;
        }
        let kept = stored(&fx);
        std::fs::write(&path, &v1).expect("revert");
        let end = ordinary_reindex(fx).await;
        assert!(
            before.is_subset(&end),
            "chain={run_chain}: windows lost after the reindex: {:?}",
            before.difference(&end)
        );
        assert_eq!(kept, before, "chain={run_chain}: M006 deleted a row");
    }
}

/// A file whose disk content is not the indexed revision keeps its rows, and
/// the next ordinary reindex drops the duplicate, reverted or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_file_kept_for_doubt_loses_its_duplicate_at_the_next_reindex() {
    let (fx, _, windows) = parent_beside_windows("doubt").await;
    let before = stored(&fx);
    let path = fx.root.join("src/place.rs");
    let v1 = std::fs::read_to_string(&path).expect("read v1");
    std::fs::write(&path, long_fn_v2("bind_temp_beside")).expect("edit");

    migrate(&fx).await;

    assert_eq!(stored(&fx), before, "an unproven file keeps every row");
    std::fs::write(&path, &v1).expect("revert");
    assert_eq!(ordinary_reindex(fx).await, windows);
}

/// A file edited between the plan and the delete, then reverted, still loses
/// its duplicate at the next ordinary reindex.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_file_edited_since_the_plan_loses_its_duplicate_at_the_next_reindex() {
    let (fx, parent, windows) = parent_beside_windows("edited-reindex").await;
    let (plan, _) = build_plan(&fx.handle, &fx.corpus, true)
        .await
        .expect("plan");
    plan.store(&fx.corpus).await.expect("store plan");
    let path = fx.root.join("src/place.rs");
    let v1 = std::fs::read_to_string(&path).expect("read v1");
    std::fs::write(&path, long_fn_v2("bind_temp_beside")).expect("edit");

    migrate(&fx).await;

    assert!(stored(&fx).contains(&parent), "an edited file is kept");
    std::fs::write(&path, &v1).expect("revert");
    assert_eq!(ordinary_reindex(fx).await, windows);
}

/// A file absent during the pass and back before the next reindex loses its
/// duplicate there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_file_absent_during_the_pass_loses_its_duplicate_when_it_returns() {
    let (fx, _, windows) = parent_beside_windows("absent").await;
    let before = stored(&fx);
    let path = fx.root.join("src/place.rs");
    let v1 = std::fs::read_to_string(&path).expect("read v1");
    std::fs::remove_file(&path).expect("remove");

    migrate(&fx).await;

    assert_eq!(stored(&fx), before);
    std::fs::write(&path, &v1).expect("restore");
    assert_eq!(ordinary_reindex(fx).await, windows);
}

/// A stale parent stays while one of the windows that replace it is not
/// stored: its lines would have no row. The next reindex settles the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_stale_parent_stays_until_every_window_that_replaces_it_is_stored() {
    let content = long_fn("bind_temp_beside");
    let fx = fixture("partial", Some(WINDOW), &[("src/place.rs", &content)]);
    let (whole, windows) = outputs(&fx, "src/place.rs").await;
    let all = ids(&windows);
    let parent = whole[0].id.clone();
    let rows = whole
        .into_iter()
        .chain(windows.into_iter().take(1))
        .collect();
    seed(&fx, rows).await;

    migrate(&fx).await;

    assert!(stored(&fx).contains(&parent), "the only row of most lines");
    assert_eq!(ordinary_reindex(fx).await, all);
}

/// A file with one replaced stale row and one unreplaced stale row loses the
/// first in the pass and the second at the next ordinary reindex.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_partly_pruned_file_is_finished_by_the_next_reindex() {
    let content = format!("{}\n{}", long_fn("first_long"), long_fn("second_long"));
    let fx = fixture("mixed", Some(WINDOW), &[("src/two.rs", &content)]);
    let (whole, windows) = outputs(&fx, "src/two.rs").await;
    assert_eq!(whole.len(), 2, "precondition: two functions");
    let all = ids(&windows);
    let (first, second) = (whole[0].id.clone(), whole[1].id.clone());
    let of_first = windows
        .into_iter()
        .filter(|c| c.function_name == whole[0].function_name)
        .collect::<Vec<_>>();
    seed(&fx, whole.into_iter().chain(of_first).collect()).await;

    migrate(&fx).await;

    let held = stored(&fx);
    assert!(!held.contains(&first), "its windows are all stored");
    assert!(held.contains(&second), "none of its windows is stored");
    assert_eq!(ordinary_reindex(fx).await, all);
}

/// A resumed plan deletes nothing once the rows that replace its stale rows
/// are gone: the same content was re-indexed unsplit in between.
#[tokio::test]
#[serial_test::parallel]
async fn a_resumed_plan_keeps_a_row_whose_replacement_is_gone() {
    let (fx, parent, windows) = parent_beside_windows("resume-swap").await;
    let (plan, _) = build_plan(&fx.handle, &fx.corpus, true)
        .await
        .expect("plan");
    plan.store(&fx.corpus).await.expect("store plan");
    let gone: Vec<String> = windows.into_iter().collect();
    fx.corpus.delete_chunks(&gone).expect("drop the windows");

    migrate(&fx).await;

    assert!(stored(&fx).contains(&parent), "the only row left");
}

/// A failure to forget a kept file's hash fails the pass: the duplicate would
/// otherwise survive every later ordinary reindex under schema 6.
#[tokio::test]
#[serial_test::parallel]
async fn a_failed_hash_forget_keeps_schema_5() {
    let (fx, _, _) = parent_beside_windows("forget-fail").await;
    let id = fx.handle.id.to_string();
    std::fs::write(fx.root.join("src/place.rs"), long_fn_v2("bind_temp_beside")).expect("edit");
    let seam = &crate::service::reindex::hash::TEST_FAIL_FORGET_HASH;
    seam.lock().expect("seam").push(id.clone());
    let outcome = run_migrations(&fx.handle, &MigrationRegistry::new()).await;
    seam.lock().expect("seam").retain(|x| *x != id);

    assert!(outcome.is_err(), "the failed forget must fail the chain");
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    migrate(&fx).await;
}

/// The vector sweep waits for a write to a file it sweeps, so it never drops
/// the entries of an id that write is putting back.
#[tokio::test]
#[serial_test::parallel]
async fn the_vector_sweep_waits_for_a_write_to_a_swept_file() {
    let (fx, parent, _) = parent_beside_windows("sweep-lock").await;
    fx.corpus
        .delete_chunks(std::slice::from_ref(&parent))
        .expect("redb delete");
    let indexer = fx.handle.indexer.read().await;
    let sweep = [parent];
    let write = indexer.lock_path_for_write("src/place.rs").await;
    let early = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        indexer.drop_rows_absent_from_corpus(&sweep),
    )
    .await;
    assert!(early.is_err(), "the sweep ran beside a write to its file");
    drop(write);
    let dropped = indexer.drop_rows_absent_from_corpus(&sweep).await;
    assert_eq!(dropped.expect("sweep"), 1);
}

/// An index in a daemon state, as the status route reads it.
struct Served {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    state: Arc<SearchAppState>,
    handle: Arc<IndexHandle>,
}

/// Register `fx`'s index and drop its other corpus references, which a staged
/// reindex needs gone.
fn serve(fx: Fx) -> Served {
    let Fx {
        _tmp,
        root,
        handle,
        store,
        corpus,
    } = fx;
    drop(store);
    drop(corpus);
    let registry = IndexRegistry::new();
    let handle = registry.register(handle);
    Served {
        _tmp,
        root,
        state: Arc::new(SearchAppState::new(registry)),
        handle,
    }
}

/// How many files the index status reports as kept unproven.
async fn kept_in_status(served: &Served) -> serde_json::Value {
    let body = index_status_report(&served.state, &served.handle.id.0)
        .await
        .expect("status");
    body["m006_files_unproven"].clone()
}

/// Leave `path` the way a rescan before 1.2.0 did: its rows are current, its
/// durable hash names an earlier revision.
fn record_stale_hash(fx: &Fx, path: &str) {
    let hash = hash_content("an earlier revision");
    fx.corpus
        .upsert_file_hashes(&[(path, &hash)])
        .expect("record the hash");
}

/// Proof by content: a changed file that was rescanned under a stale hash
/// loses its duplicate at upgrade, and its hash goes with it.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescanned_file_with_a_stale_hash_loses_its_duplicate() {
    let (fx, parent, windows) = parent_beside_windows("stale-hash").await;
    record_stale_hash(&fx, "src/place.rs");

    migrate(&fx).await;

    assert_eq!(stored(&fx), windows, "the duplicate goes at upgrade");
    assert!(!fx.store.contains(&parent).await, "and so does its vector");
    let hash = fx.corpus.file_hash("src/place.rs").expect("read the hash");
    assert_eq!(hash, None, "the stale hash leaves with the row");
    assert_eq!(kept_in_status(&serve(fx)).await, 0);
}

/// Proof by content: the same with no recorded hash at all.
#[tokio::test]
#[serial_test::parallel]
async fn a_rescanned_file_with_no_hash_loses_its_duplicate() {
    let (fx, parent, windows) = parent_beside_windows("no-hash").await;
    fx.corpus.clear_file_hashes().expect("clear hashes");

    migrate(&fx).await;

    assert_eq!(stored(&fx), windows, "the duplicate goes at upgrade");
    assert!(!fx.store.contains(&parent).await, "and so does its vector");
    assert_eq!(kept_in_status(&serve(fx)).await, 0);
}

/// `alpha`'s old span beside its current row, and `beta`'s current row as
/// `beta` returns it; the file has no recorded hash.
async fn shifted_beside_beta(tag: &str, beta: impl FnOnce(RawChunk) -> Option<RawChunk>) -> Fx {
    let content = format!("{}fn beta() {{\n    2\n}}\n", shifted_fn(2));
    let fx = fixture(tag, Some(WINDOW), &[("src/two.rs", content.as_str())]);
    let (_, mut current) = outputs(&fx, "src/two.rs").await;
    assert_eq!(current.len(), 2, "precondition: alpha and beta");
    let at = current
        .iter()
        .position(|c| c.function_name.as_deref() == Some("beta"))
        .expect("beta chunk");
    let beta = beta(current.remove(at));
    let alpha = current.remove(0);
    let mut rows = vec![at_span(&alpha, 1, 3), alpha];
    rows.extend(beta);
    seed(&fx, rows).await;
    fx.corpus.clear_file_hashes().expect("clear hashes");
    fx
}

/// Proof by content needs every chunk of the file: with one not stored, the
/// file keeps every row and the status counts it.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_with_one_chunk_not_stored_is_kept_and_counted() {
    let fx = shifted_beside_beta("one-missing", |_| None).await;
    let before = stored(&fx);

    migrate(&fx).await;

    assert_eq!(stored(&fx), before, "an unproven file keeps every row");
    assert_eq!(kept_in_status(&serve(fx)).await, 1);
}

/// Proof by content compares text: one row with the current id and other text
/// keeps the file.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_with_one_chunk_of_other_text_is_kept_and_counted() {
    let fx = shifted_beside_beta("other-text", |mut c| {
        c.content.push_str(" // another revision");
        Some(c)
    })
    .await;
    let before = stored(&fx);

    migrate(&fx).await;

    assert_eq!(stored(&fx), before, "an unproven file keeps every row");
    assert_eq!(kept_in_status(&serve(fx)).await, 1);
}

/// A revert to the revision the stale hash named, after a delete by content,
/// is indexed by the next ordinary reindex.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_revert_after_a_delete_by_content_is_reindexed() {
    let (fx, _, windows) = parent_beside_windows("content-revert").await;
    let old = long_fn_v2("bind_temp_beside");
    fx.corpus
        .upsert_file_hashes(&[("src/place.rs", &hash_content(&old))])
        .expect("record the old revision's hash");

    migrate(&fx).await;

    assert_eq!(stored(&fx), windows, "deleted by content");
    std::fs::write(fx.root.join("src/place.rs"), &old).expect("revert");
    let expected = ids(&outputs(&fx, "src/place.rs").await.1);
    assert_ne!(expected, windows, "precondition: the revisions differ");
    assert_eq!(ordinary_reindex(fx).await, expected);
}

/// A file edited between the proof by content and the delete keeps every row,
/// is counted, and is settled by the next ordinary reindex after a revert.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_file_edited_after_the_proof_by_content_is_kept() {
    let (fx, _, windows) = parent_beside_windows("content-edited").await;
    fx.corpus.clear_file_hashes().expect("clear hashes");
    let (plan, _) = build_plan(&fx.handle, &fx.corpus, true)
        .await
        .expect("plan");
    assert_eq!(plan.stale_count(), 1, "proven by content");
    plan.store(&fx.corpus).await.expect("store plan");
    let before = stored(&fx);
    let path = fx.root.join("src/place.rs");
    let v1 = std::fs::read_to_string(&path).expect("read v1");
    std::fs::write(&path, long_fn_v2("bind_temp_beside")).expect("edit");

    migrate(&fx).await;

    assert_eq!(stored(&fx), before, "the edit voids the proof");
    let served = serve(fx);
    assert_eq!(kept_in_status(&served).await, 1);
    std::fs::write(&path, &v1).expect("revert");
    assert_eq!(reindex(&served.handle).await, windows);
    assert_eq!(kept_in_status(&served).await, 0);
}

/// A row rewritten between the proof by content and the delete, a current one
/// or the stale one, keeps every row: the delete re-reads their text.
#[tokio::test]
#[serial_test::parallel]
async fn a_row_rewritten_after_the_proof_by_content_keeps_the_file() {
    for rewrite_parent in [false, true] {
        let (fx, parent, windows) = parent_beside_windows("content-row").await;
        fx.corpus.clear_file_hashes().expect("clear hashes");
        let (plan, _) = build_plan(&fx.handle, &fx.corpus, true)
            .await
            .expect("plan");
        assert_eq!(plan.stale_count(), 1, "proven by content");
        plan.store(&fx.corpus).await.expect("store plan");
        let before = stored(&fx);
        let target = if rewrite_parent {
            parent.clone()
        } else {
            windows.iter().next().expect("a window").clone()
        };
        let mut row = fx.corpus.get_chunks(&[target.as_str()]).expect("read row");
        row[0].content.push_str(" // another revision");
        fx.corpus.upsert_chunks(&row).expect("rewrite the row");

        migrate(&fx).await;

        assert_eq!(stored(&fx), before, "rewrite_parent={rewrite_parent}");
        assert_eq!(kept_in_status(&serve(fx)).await, 1);
    }
}

/// A delete by content that stopped before its vector drop is finished by the
/// retry, although the deleted row can no longer be compared.
#[tokio::test]
#[serial_test::parallel]
async fn a_delete_by_content_resumes_after_a_failed_vector_drop() {
    let (fx, parent, windows) = parent_beside_windows("content-resume").await;
    fx.corpus.clear_file_hashes().expect("clear hashes");
    let id = fx.handle.id.to_string();
    let seam = &crate::core::indexer::TEST_FAIL_M006_VECTOR_DROP;
    seam.lock().expect("seam").push(id.clone());
    let failed = run_migrations(&fx.handle, &MigrationRegistry::new()).await;
    seam.lock().expect("seam").retain(|x| *x != id);
    assert!(failed.is_err(), "the failed vector drop fails the chain");
    assert_eq!(fx.handle.read_schema_version().await.expect("version"), 5);
    assert_eq!(stored(&fx), windows, "the rows are gone");

    migrate(&fx).await;

    assert_eq!(stored(&fx), windows);
    assert!(!fx.store.contains(&parent).await, "the vector is dropped");
    assert_eq!(kept_in_status(&serve(fx)).await, 0);
}

/// An unreadable file is no proof, in the plan phase and in the delete phase:
/// the pass finishes, the file keeps every row and is counted, and the next
/// reindex that can read it removes the duplicate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_unreadable_file_is_kept_and_counted() {
    for planned in [false, true] {
        let (fx, _, windows) = parent_beside_windows("unreadable").await;
        if planned {
            let (plan, _) = build_plan(&fx.handle, &fx.corpus, true)
                .await
                .expect("plan");
            assert_eq!(plan.stale_count(), 1);
            plan.store(&fx.corpus).await.expect("store plan");
        }
        let before = stored(&fx);
        // A directory in the file's place exists and cannot be read as text.
        let path = fx.root.join("src/place.rs");
        let v1 = std::fs::read_to_string(&path).expect("read v1");
        std::fs::remove_file(&path).expect("remove");
        std::fs::create_dir(&path).expect("directory");

        migrate(&fx).await;

        assert_eq!(stored(&fx), before, "planned={planned}: a row was deleted");
        let served = serve(fx);
        assert_eq!(kept_in_status(&served).await, 1, "planned={planned}");
        std::fs::remove_dir(&path).expect("remove directory");
        std::fs::write(&path, &v1).expect("restore");
        assert_eq!(reindex(&served.handle).await, windows);
        assert_eq!(kept_in_status(&served).await, 0, "planned={planned}");
    }
}

/// The kept-file count is durable: a restart reports it again, and the
/// reindex after it takes it to 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn the_kept_file_count_survives_a_restart_and_falls_at_a_reindex() {
    let (fx, _, _) = parent_beside_windows("count-restart").await;
    std::fs::write(fx.root.join("src/place.rs"), long_fn_v2("bind_temp_beside")).expect("edit");
    migrate(&fx).await;
    let served = serve(fx);
    assert_eq!(kept_in_status(&served).await, 1);

    // The restart: every handle and the in-process hash cache go.
    let Served {
        _tmp,
        root,
        state,
        handle,
    } = served;
    let id = handle.id.clone();
    drop(state);
    drop(handle);
    hashes_for(&id).clear();
    let (handle, store, corpus) = open_index(&id.0, &root, Some(WINDOW));
    {
        let indexer = handle.indexer.read().await;
        let mut map = indexer.chunks.write().await;
        for chunk in corpus.load_all_chunks().expect("load") {
            map.insert(chunk.id.clone(), chunk);
        }
    }
    let served = serve(Fx {
        _tmp,
        root,
        handle,
        store,
        corpus,
    });
    assert_eq!(kept_in_status(&served).await, 1, "after the restart");

    reindex(&served.handle).await;
    assert_eq!(kept_in_status(&served).await, 0, "after the reindex");
}

/// A watcher rescan that re-indexes a kept file settles it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_rescan_of_a_kept_file_lowers_the_count() {
    let (fx, _, _) = parent_beside_windows("count-rescan").await;
    std::fs::write(fx.root.join("src/place.rs"), long_fn_v2("bind_temp_beside")).expect("edit");
    let expected = ids(&outputs(&fx, "src/place.rs").await.1);
    migrate(&fx).await;
    let served = serve(fx);
    assert_eq!(kept_in_status(&served).await, 1);

    let root = std::fs::canonicalize(&served.root).expect("canonicalize");
    let tracker = crate::service::indexed_files::IndexedFiles::new();
    crate::service::watch_rescan::reconcile_after_rescan(
        &served.handle.id,
        &root,
        &root,
        &served.handle.indexer,
        &tracker,
    )
    .await
    .expect("rescan");

    let corpus = served.handle.indexer.read().await.corpus_store();
    let held = corpus.expect("corpus").list_chunk_ids().expect("ids");
    assert_eq!(held, expected, "the rescan replaced the file's rows");
    assert_eq!(kept_in_status(&served).await, 0);
}

/// A chunker failure on one file is no proof for that file only: it is kept
/// and counted, and the other file of the same batch is still pruned.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_the_chunker_fails_on_is_kept_and_its_batch_is_pruned() {
    let bad = "src/chunker_fails_12402.rs";
    let (a, b) = (long_fn("first_long"), long_fn("second_long"));
    let fx = fixture(
        "chunker",
        Some(WINDOW),
        &[("src/a.rs", a.as_str()), (bad, b.as_str())],
    );
    let mut rows = Vec::new();
    let mut parent = String::new();
    for path in ["src/a.rs", bad] {
        let (whole, windows) = outputs(&fx, path).await;
        if path == "src/a.rs" {
            parent = whole[0].id.clone();
        }
        rows.extend(whole);
        rows.extend(windows);
    }
    seed(&fx, rows).await;
    let mut expected = stored(&fx);
    assert!(expected.remove(&parent), "precondition: the parent is held");

    let seam = &super::scan::TEST_FAIL_M006_CHUNK;
    seam.lock().expect("seam").push(bad.to_string());
    migrate(&fx).await;
    seam.lock().expect("seam").retain(|x| x != bad);

    assert_eq!(stored(&fx), expected, "only the other file's parent goes");
    assert_eq!(kept_in_status(&serve(fx)).await, 1);
}

/// A plan stored before the proof by content existed still loads, as a proof
/// by hash.
#[test]
#[serial_test::parallel]
fn a_plan_without_a_rows_digest_still_loads() {
    let blob = r#"{"files":[{"path":"a.rs","content_hash":"h","stale":["s"],"replaced_by":["r"],"recheck":false}]}"#;
    let plan: M006Plan = serde_json::from_str(blob).expect("parse");
    assert_eq!(plan.files[0].rows_digest, None);
    assert_eq!(plan.by_content_count(), 0);
}
