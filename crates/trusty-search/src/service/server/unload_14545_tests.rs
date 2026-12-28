//! #14545 — a read that overlaps an unload is answered in full or refused.
//!
//! Why: a residency park takes the corpus store out of an index whose maps can
//! be evicted already. A read that held the handle across the park then found
//! no corpus, cleared both evicted flags and answered `200` with no rows.
//! What: a real colocated index, evicted and parked while a caller holds its
//! handle. The overlap is forced by locks and by the order of polls, never by a
//! sleep. [`Unloaded::detached`] is the state a caller is in once the park won:
//! its handle has no corpus and evicted maps. [`judge`] accepts rows or a
//! retryable `503`, nothing else.
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use serde_json::{json, Value};

use super::files::{call_chain_report, global_grep_report, grep_report, index_chunks_report};
use super::index_resolve::resolve_or_load_index;
use super::routing::search_similar_report;
use super::search::search_report;
use super::search_global::global_search_report;
use super::state::SearchAppState;
use super::test_support::{allowlisted_index_root, delete_answer};
use super::tests_components::IsolatedDataDir;
use super::typeahead::typeahead_report;
use super::DeleteIndexParams;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::{CodeIndexer, CorpusReadUnavailable, SearchQuery, SearchStage};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::lazy_loader::cold_park_index;
use crate::service::persistence::PersistedIndex;
use crate::service::reindex::{spawn_reindex_awaitable, ReindexProgress, ReindexStatus};

const PROBE: &str = "unload_probe_14545";
const NAME: &str = "unload-14545";
/// Longest a test waits for a state it drives; reached only on a failure.
const LIMIT: Duration = Duration::from_secs(20);

type Answer = Result<Value, (StatusCode, Value)>;

/// Turns the file watcher off, so no background task reads the parked handle.
struct WatcherOff(Option<std::ffi::OsString>);

impl WatcherOff {
    fn new() -> Self {
        let old = std::env::var_os("TRUSTY_DISABLE_WATCHER");
        unsafe { std::env::set_var("TRUSTY_DISABLE_WATCHER", "1") };
        Self(old)
    }
}

impl Drop for WatcherOff {
    fn drop(&mut self) {
        match self.0.take() {
            Some(old) => unsafe { std::env::set_var("TRUSTY_DISABLE_WATCHER", old) },
            None => unsafe { std::env::remove_var("TRUSTY_DISABLE_WATCHER") },
        }
    }
}

/// One indexed file in a real colocated index, and a handle a caller holds.
struct Unloaded {
    state: Arc<SearchAppState>,
    entry: PersistedIndex,
    id: IndexId,
    handle: Arc<IndexHandle>,
    _root: tempfile::TempDir,
    _data: IsolatedDataDir,
    _watcher: WatcherOff,
}

impl Unloaded {
    /// The index, resident, with its maps evicted.
    async fn evicted() -> Self {
        let (data, watcher) = (IsolatedDataDir::new(), WatcherOff::new());
        let state = SearchAppState::new(IndexRegistry::new());
        let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
        state.install_embedder(embedder).await;
        let state = Arc::new(state);
        let (dir, root) = allowlisted_index_root("ts-14545-");
        std::fs::write(root.join("lib.rs"), format!("pub fn {PROBE}() {{}}\n")).expect("write");
        let mut entry = PersistedIndex::new(NAME, root);
        entry.colocated = true;
        // The embed runs inside the reindex, so no later task refills the maps.
        entry.defer_embed = false;
        state.cold_store.register_cold_entries(vec![entry.clone()]);
        let id = IndexId::new(NAME);
        let handle = match resolve_or_load_index(&state, &id).await {
            Ok(h) => h,
            Err((s, b)) => panic!("first load: {s}: {}", b.0),
        };
        let progress = Arc::new(ReindexProgress::new());
        spawn_reindex_awaitable(Arc::clone(&handle), Arc::clone(&progress), true)
            .await
            .expect("reindex task");
        assert_eq!(progress.status.load(), ReindexStatus::Complete);
        {
            let indexer = handle.indexer.read().await;
            assert!(indexer.reclaim_memory_now().await > 0, "the maps held rows");
            assert!(indexer.corpus_evicted(), "the maps are evicted");
        }
        Self {
            state,
            entry,
            id,
            handle,
            _root: dir,
            _data: data,
            _watcher: watcher,
        }
    }

    /// The index, parked, while `self.handle` lives on.
    async fn parked() -> Self {
        let fx = Self::evicted().await;
        fx.park().await;
        fx
    }

    /// A caller that resolved the handle before the park and reads after it.
    ///
    /// The handle goes back into the registry and the cold entry goes away, so
    /// every report below gets exactly this handle, as that caller did.
    async fn detached() -> Self {
        let fx = Self::parked().await;
        fx.state.cold_store.purge(&fx.id);
        fx.state.registry.restore(Arc::clone(&fx.handle));
        let indexer = fx.handle.indexer.read().await;
        assert!(!indexer.has_corpus_store(), "the park took the corpus");
        assert!(indexer.corpus_evicted(), "the maps are still evicted");
        drop(indexer);
        fx
    }

    async fn park(&self) {
        let (registry, cold) = (&self.state.registry, &self.state.cold_store);
        let parked = cold_park_index(&self.id, registry, cold, self.entry.clone(), || false).await;
        assert!(parked, "the park must succeed");
    }

    /// Start a park that must wait, and return once it took the corpus out.
    async fn park_while_held(&self) -> tokio::task::JoinHandle<bool> {
        let (state, id) = (Arc::clone(&self.state), self.id.clone());
        let entry = self.entry.clone();
        let park = tokio::spawn(async move {
            cold_park_index(&id, &state.registry, &state.cold_store, entry, || false).await
        });
        let taken = async {
            while self.handle.indexer.read().await.has_corpus_store() {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(LIMIT, taken)
            .await
            .expect("the park takes the corpus");
        park
    }

    fn query(&self) -> SearchQuery {
        lexical(PROBE)
    }
}

fn lexical(text: &str) -> SearchQuery {
    SearchQuery {
        text: text.to_string(),
        stage: Some(SearchStage::Lexical),
        ..Default::default()
    }
}

fn request<T: serde::de::DeserializeOwned>(body: Value) -> T {
    serde_json::from_value(body).expect("request body")
}

fn body<T: serde::Serialize>(answer: Result<T, (StatusCode, Value)>) -> Answer {
    answer.map(|b| serde_json::to_value(b).expect("body"))
}

/// Rows under `key`, or a `503` that says to retry. An empty answer fails.
fn judge(surface: &str, key: &str, answer: Answer) {
    match answer {
        Ok(body) => assert!(
            body[key].as_array().is_some_and(|rows| !rows.is_empty()),
            "#14545: {surface} answered an unloaded index with no rows: {body}"
        ),
        Err((status, body)) => assert!(
            status == StatusCode::SERVICE_UNAVAILABLE && body["retryable"] == json!(true),
            "#14545: {surface} must refuse with a retryable 503, got {status}: {body}"
        ),
    }
}

/// The reported fault, end to end: the park runs while the search waits.
///
/// Why: `search_report` resolves the handle, then waits before its read lock.
/// What: a write guard on `stages` stops the search after it resolved the
/// handle. A whole park runs in that gap, then the search goes on.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_search_that_overlaps_an_unload_never_answers_empty() {
    let fx = Unloaded::evicted().await;
    let stages = fx.handle.stages.write().await;
    let before = Arc::strong_count(&fx.handle);
    let mut search = Box::pin(search_report(&fx.state, NAME, fx.query()));
    let resolved = async {
        while Arc::strong_count(&fx.handle) == before {
            assert!(
                futures::poll!(&mut search).is_pending(),
                "the search stops at the stages lock"
            );
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(LIMIT, resolved)
        .await
        .expect("the search resolves its handle");

    fx.park().await;
    drop(stages);

    judge("search", "results", search.await);
}

/// Every lane refuses on a handle whose corpus the park took.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn every_search_stage_refuses_an_unloaded_handle() {
    let fx = Unloaded::detached().await;
    let indexer = fx.handle.indexer.read().await;
    for stage in [
        Some(SearchStage::Semantic),
        Some(SearchStage::Lexical),
        Some(SearchStage::Graph),
        None,
    ] {
        let query = SearchQuery {
            stage,
            ..fx.query()
        };
        match indexer.search_with_outcome(&query).await {
            Ok(found) => assert!(
                !found.results.is_empty(),
                "#14545: stage {stage:?} answered an unloaded index with no rows"
            ),
            Err(e) => assert!(
                e.downcast_ref::<CorpusReadUnavailable>().is_some(),
                "#14545: stage {stage:?} refused with another error: {e:#}"
            ),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn typeahead_on_an_unloaded_handle_never_answers_empty() {
    let fx = Unloaded::detached().await;
    let answer = typeahead_report(&fx.state, NAME, request(json!({ "q": PROBE }))).await;
    judge("typeahead", "hits", body(answer));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn similar_on_an_unloaded_handle_never_answers_no_seed_chunk() {
    let fx = Unloaded::detached().await;
    let answer = search_similar_report(&fx.state, NAME, request(json!({ "file": "lib.rs" }))).await;
    judge("similar", "results", answer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn grep_on_an_unloaded_handle_never_answers_empty() {
    let fx = Unloaded::detached().await;
    let answer = grep_report(&fx.state, NAME, request(json!({ "pattern": PROBE }))).await;
    judge("grep", "matches", body(answer));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn global_grep_on_an_unloaded_handle_never_answers_empty() {
    let fx = Unloaded::detached().await;
    let answer = global_grep_report(&fx.state, request(json!({ "pattern": PROBE }))).await;
    judge("global grep", "matches", body(answer));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn call_chain_on_an_unloaded_handle_never_answers_not_found() {
    let fx = Unloaded::detached().await;
    let params = super::files::CallChainParams {
        entry_point: PROBE.to_string(),
        direction: None,
        max_depth: None,
        include_source: None,
    };
    let answer = call_chain_report(&fx.state, NAME, params).await;
    judge("call chain", "text", answer.map(|t| json!({ "text": [t] })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn chunk_pages_on_an_unloaded_handle_never_answer_empty() {
    let fx = Unloaded::detached().await;
    let answer = index_chunks_report(&fx.state, NAME, &request(json!({}))).await;
    judge("chunk page", "chunks", answer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn chunk_cursor_on_an_unloaded_handle_never_answers_empty() {
    let fx = Unloaded::detached().await;
    let answer = index_chunks_report(&fx.state, NAME, &request(json!({ "after": "" }))).await;
    judge("chunk cursor", "chunks", answer);
}

/// A fan-out that reads an unloaded handle says that its answer is partial.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_fan_out_counts_an_unloaded_handle_as_skipped() {
    let fx = Unloaded::detached().await;
    let answer = global_search_report(&fx.state, request(json!({ "query": PROBE }))).await;
    let body = answer.expect("a fan-out answers");
    assert_eq!(body["partial"], json!(true), "#14545: {body}");
    assert_eq!(body["indexes_searched"], json!([]), "{body}");
}

/// An index parked after the fan-out listed it is counted, not dropped.
///
/// What: the first poll lists the indexes and stops at the detached query
/// embed. The park runs there, so the index is gone when its search starts.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_fan_out_counts_an_index_parked_after_the_listing() {
    let fx = Unloaded::evicted().await;
    let req = request(json!({ "query": PROBE }));
    let mut fan_out = Box::pin(global_search_report(&fx.state, req));
    assert!(futures::poll!(&mut fan_out).is_pending(), "at the embed");

    fx.park().await;

    let body = fan_out.await.expect("a fan-out answers");
    assert_eq!(body["total_indexes"], json!(1), "it was listed: {body}");
    assert_eq!(body["partial"], json!(true), "#14545: {body}");
    assert_eq!(body["cold_indexes_skipped"], json!(1), "#14545: {body}");
}

/// A global grep names how many indexes it did not read because they are parked.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_global_grep_reports_a_parked_index() {
    let fx = Unloaded::parked().await;
    for pattern in [
        json!({ "pattern": PROBE }),
        json!({ "pattern": PROBE, "index_id": NAME }),
    ] {
        let answer = body(global_grep_report(&fx.state, request(pattern)).await);
        let body = answer.expect("a global grep answers");
        assert_eq!(body["cold_indexes_skipped"], json!(1), "#14545: {body}");
    }
    fx.state.cold_store.purge(&fx.id);
    let answer = body(global_grep_report(&fx.state, request(json!({ "pattern": PROBE }))).await);
    let body = answer.expect("a global grep answers");
    assert!(
        body.get("cold_indexes_skipped").is_none(),
        "absent when nothing was skipped: {body}"
    );
}

/// A parked index is a retryable `503` on the reads that cannot load it.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_parked_index_is_retryable_not_unknown() {
    let fx = Unloaded::parked().await;
    let typeahead = typeahead_report(&fx.state, NAME, request(json!({ "q": PROBE }))).await;
    judge("typeahead", "hits", body(typeahead));
    let similar =
        search_similar_report(&fx.state, NAME, request(json!({ "file": "lib.rs" }))).await;
    judge("similar", "results", similar);
    let params = super::files::CallChainParams {
        entry_point: PROBE.to_string(),
        direction: None,
        max_depth: None,
        include_source: None,
    };
    let chain = call_chain_report(&fx.state, NAME, params).await;
    judge("call chain", "text", chain.map(|t| json!({ "text": [t] })));
}

/// A provider that answers without a network.
struct FixedReply;

#[async_trait::async_trait]
impl trusty_common::ChatProvider for FixedReply {
    fn name(&self) -> &str {
        "fixed"
    }
    fn model(&self) -> &str {
        "fixed"
    }
    async fn chat_stream(
        &self,
        _messages: Vec<trusty_common::ChatMessage>,
        _tools: Vec<trusty_common::ToolDef>,
        tx: tokio::sync::mpsc::Sender<trusty_common::ChatEvent>,
    ) -> anyhow::Result<()> {
        let reply = trusty_common::ChatEvent::Delta("reply".to_string());
        tx.send(reply).await.map_err(|e| anyhow::anyhow!("{e}"))
    }
}

async fn chat(fx: &Unloaded) -> Answer {
    let provider: Arc<dyn trusty_common::ChatProvider> = Arc::new(FixedReply);
    let set = fx.state.chat_provider.set(Some(provider));
    assert!(set.is_ok(), "the provider is set once");
    let req = request(json!({ "index_id": NAME, "message": PROBE }));
    crate::service::ui::chat_report(&fx.state, req).await
}

/// Chat must not answer from no sources while the index is unloaded.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn chat_on_an_unloaded_handle_never_answers_without_sources() {
    let fx = Unloaded::detached().await;
    judge("chat", "sources", chat(&fx).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn chat_on_a_parked_index_never_answers_without_sources() {
    let fx = Unloaded::parked().await;
    judge("chat", "sources", chat(&fx).await);
}

/// A read during a park that rolls back leaves the index searchable.
///
/// Why: that read used to clear the evicted flags. The store came back, but
/// nothing refilled the maps, so the index looked empty until a restart.
/// What: a held store clone makes the park wait and roll back. One search runs
/// while the corpus is out; after the rollback a search must find the probe.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_search_during_a_rolled_back_park_leaves_the_index_searchable() {
    let fx = Unloaded::evicted().await;
    let store = fx.handle.indexer.read().await.corpus_store();
    let park = fx.park_while_held().await;
    {
        let indexer = fx.handle.indexer.read().await;
        let _during = indexer.search_with_outcome(&fx.query()).await;
    }
    assert!(!park.await.expect("park task"), "the park rolls back");

    let indexer = fx.handle.indexer.read().await;
    let after = indexer.search_with_outcome(&fx.query()).await;
    assert!(
        !after.expect("the corpus is back").results.is_empty(),
        "#14545: the index looks empty after a rolled-back park"
    );
    drop(store);
}

/// A delete that lands while a park waits is not undone by the rollback.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_delete_during_a_rolled_back_park_stays_deleted() {
    let fx = Unloaded::evicted().await;
    let store = fx.handle.indexer.read().await.corpus_store();
    let park = fx.park_while_held().await;
    let (status, body) = delete_answer(&fx.state, NAME, DeleteIndexParams::default()).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    assert!(!park.await.expect("park task"), "the park rolls back");
    assert!(
        fx.state.registry.get(&fx.id).is_none(),
        "#14545: the rollback restored a deleted index"
    );
    assert!(!fx.state.cold_store.contains(&fx.id), "and no cold entry");
    let indexer = fx.handle.indexer.read().await;
    assert!(
        indexer.index_file("b.rs", "pub fn b() {}\n").await.is_err(),
        "a write through a surviving handle is refused"
    );
    drop(store);
}

/// A warm does not report an unloaded index as warm.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_warm_of_an_unloaded_handle_is_an_error() {
    let fx = Unloaded::detached().await;
    let warmed = crate::core::indexer::warm_corpus(&fx.handle.indexer).await;
    assert!(warmed.is_err(), "#14545: an evicted index was called warm");
}

/// The background corpus wait ends at once, with an error, and does not spin.
///
/// What: the wait runs on its own task, so a loop that never yields fails this
/// test at `LIMIT` instead of blocking it.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_background_corpus_wait_refuses_an_unloaded_handle() {
    let fx = Unloaded::detached().await;
    let handle = Arc::clone(&fx.handle);
    let wait = tokio::spawn(async move {
        let indexer = handle.indexer.read().await;
        indexer.wait_for_corpus_view(LIMIT * 2).await
    });
    let waited = tokio::time::timeout(LIMIT, wait).await;
    let waited = waited.expect("the wait ends").expect("wait task");
    assert!(waited.is_err(), "#14545: an empty map was called current");
}

/// A write through an unloaded handle is refused, so nothing is lost.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_write_on_an_unloaded_handle_is_refused() {
    let fx = Unloaded::detached().await;
    let indexer = fx.handle.indexer.read().await;
    let write = indexer.index_file("b.rs", "pub fn b() {}\n").await;
    assert!(write.is_err(), "the corpus is gone; the write must fail");
}

/// An index with no corpus, or with an empty one, still answers no rows.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn an_index_that_is_really_empty_still_answers_empty() {
    let _data = IsolatedDataDir::new();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut indexer = CodeIndexer::new("empty-14545", dir.path());
    let bare = indexer.search_with_outcome(&lexical(PROBE)).await;
    assert!(bare.expect("no corpus: an answer").results.is_empty());

    let store = CorpusStore::open(&dir.path().join("index.redb")).expect("open");
    indexer.set_corpus_store(Arc::new(store));
    let empty = indexer.search_with_outcome(&lexical(PROBE)).await;
    assert!(empty.expect("empty corpus: an answer").results.is_empty());
    let page = indexer.enumerate_chunks_after(None, 10).await;
    assert_eq!(page.expect("a page").0, 0);
}
