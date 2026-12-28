//! Every reply whose word lane gave up on a reload says so (#14425).
//!
//! Why: the all-index search, typeahead and chat replies never said it, and the
//! single-index reply read a per-index flag that a reload committing just
//! before the reply had already cleared. Each looked like "nothing matched".
//! What: parks the reload of an evicted index on the scan gate, so the word
//! lane gives up every time, and reads the mark off each reply's JSON.
//! Test: this module.

use std::pin::pin;
use std::time::Duration;

use super::*;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry, StageStatus};

const HIDDEN: &str = "the reply hid that its word lane gave up";
/// No literal to match exactly, so only the word lanes can answer it.
const QUERY: &str = "authenticate";

/// A word-only index over one file, registered as `id`, with a fixed chat model.
struct Fixture {
    _tmp: tempfile::TempDir,
    state: Arc<SearchAppState>,
    handle: Arc<IndexHandle>,
    id: String,
}

impl Fixture {
    async fn build(id: &str) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let corpus = CorpusStore::open(&tmp.path().join("index.redb")).expect("open corpus");
        let mut indexer = CodeIndexer::new(id, tmp.path());
        indexer.set_corpus_store(Arc::new(corpus));
        indexer
            .index_files_batch(&[("src/a.rs".into(), "fn authenticate() {}\n".into())])
            .await
            .expect("index batch");
        let registry = IndexRegistry::new();
        let index_id = IndexId::new(id);
        let mut handle = IndexHandle::bare(
            index_id.clone(),
            Arc::new(tokio::sync::RwLock::new(indexer)),
            tmp.path().to_path_buf(),
        );
        // #5917: no watcher, whose start rescan drops the row (no file on disk).
        handle.serve_only = true;
        registry.register(handle);
        let state = Arc::new(SearchAppState::new(registry));
        let handle = state.registry.get(&index_id).expect("registered");
        handle.stages.write().await.lexical.status = StageStatus::Ready;
        assert!(state.chat_provider.set(Some(Arc::new(FixedModel))).is_ok());
        Self {
            _tmp: tmp,
            state,
            handle,
            id: id.to_string(),
        }
    }

    /// Evict the index and hold its reload until the returned guard drops.
    async fn evict_and_park_reload(&self) -> tokio::sync::OwnedRwLockReadGuard<()> {
        let indexer = self.handle.indexer.read().await;
        let parked = indexer.scan_gate_for_test().read_owned().await;
        assert!(
            indexer.reclaim_memory_now().await > 0,
            "the caches were full"
        );
        parked
    }

    async fn single(&self) -> serde_json::Value {
        let query = crate::core::indexer::SearchQuery {
            text: QUERY.to_string(),
            top_k: 5,
            ..Default::default()
        };
        search_report(&self.state, &self.id, query)
            .await
            .expect("single-index search answers")
    }

    async fn global(&self) -> serde_json::Value {
        let request =
            serde_json::from_value(serde_json::json!({ "query": QUERY })).expect("request");
        super::global_search_report(&self.state, request)
            .await
            .expect("the fan-out answers")
    }

    async fn typeahead(&self) -> serde_json::Value {
        let params = serde_json::from_value(serde_json::json!({ "q": QUERY })).expect("params");
        let reply = super::typeahead::typeahead_report(&self.state, &self.id, params)
            .await
            .expect("typeahead answers");
        serde_json::to_value(reply).expect("typeahead reply as JSON")
    }

    async fn chat(&self) -> serde_json::Value {
        let request = serde_json::json!({ "index_id": self.id, "message": QUERY });
        crate::service::ui::chat_report(
            &self.state,
            serde_json::from_value(request).expect("request"),
        )
        .await
        .expect("chat answers")
    }
}

/// A chat model that answers at once, with no network.
struct FixedModel;

#[async_trait::async_trait]
impl trusty_common::ChatProvider for FixedModel {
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
        let _ = tx.send(trusty_common::ChatEvent::Delta("ok".into())).await;
        Ok(())
    }
}

/// #14425 criterion 1: the reload commits after the word lane gave up and
/// before the reply is built; the single-index reply still reports it.
///
/// The held embedding cache stops the search behind its lanes, with no hook.
#[tokio::test]
#[serial_test::serial]
async fn a_reload_that_commits_before_the_reply_does_not_hide_the_give_up() {
    let fx = Fixture::build("word-lane-single").await;
    let parked = fx.evict_and_park_reload().await;
    let cache = fx.handle.indexer.read().await.embedding_cache_for_test();
    let held = cache.write().await;

    let mut reply = pin!(fx.single());
    // The search runs only when polled here, so once the lane has given up the
    // search stands at the held cache.
    while !fx.handle.indexer.read().await.lane_degraded() {
        tokio::select! {
            biased;
            early = &mut reply => panic!("the held cache did not stop the search: {early}"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
    drop(parked);
    tokio::time::timeout(Duration::from_secs(10), async {
        while fx.handle.indexer.read().await.corpus_evicted() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the reload commits");
    assert!(
        !fx.handle.indexer.read().await.lane_degraded(),
        "precondition: the commit cleared the per-index flag"
    );
    drop(held);

    let body = reply.await;
    assert_eq!(body["meta"]["bm25_lane_degraded"], true, "{HIDDEN}: {body}");
}

/// #14425: the all-index reply is partial and names the index.
#[tokio::test]
#[serial_test::serial]
async fn the_all_index_reply_names_an_index_whose_word_lane_gave_up() {
    let fx = Fixture::build("word-lane-global").await;
    let _parked = fx.evict_and_park_reload().await;
    let body = fx.global().await;
    assert_eq!(body["partial"], true, "{HIDDEN}: {body}");
    assert_eq!(body["bm25_lane_degraded"], true, "{HIDDEN}: {body}");
    assert_eq!(
        body["bm25_lane_degraded_index_ids"],
        serde_json::json!(["word-lane-global"]),
        "{HIDDEN}: {body}"
    );
}

/// #14425: the typeahead reply says it.
#[tokio::test]
#[serial_test::serial]
async fn the_typeahead_reply_says_its_word_lane_gave_up() {
    let fx = Fixture::build("word-lane-typeahead").await;
    let _parked = fx.evict_and_park_reload().await;
    let body = fx.typeahead().await;
    assert_eq!(body["bm25_lane_degraded"], true, "{HIDDEN}: {body}");
}

/// #14425: the chat reply says it of its context search.
#[tokio::test]
#[serial_test::serial]
async fn the_chat_reply_says_its_word_lane_gave_up() {
    let fx = Fixture::build("word-lane-chat").await;
    let _parked = fx.evict_and_park_reload().await;
    let body = fx.chat().await;
    assert_eq!(body["bm25_lane_degraded"], true, "{HIDDEN}: {body}");
}

/// #14425 criterion 3: a loaded index answers with its matches and no mark.
#[tokio::test]
#[serial_test::serial]
async fn replies_from_a_loaded_index_carry_no_give_up() {
    let fx = Fixture::build("word-lane-loaded").await;
    let has_rows = |rows: &serde_json::Value| rows.as_array().is_some_and(|r| !r.is_empty());

    let single = fx.single().await;
    assert_eq!(single["meta"]["bm25_lane_degraded"], false, "{single}");
    assert!(has_rows(&single["results"]), "{single}");
    let global = fx.global().await;
    assert_eq!(global["partial"], false, "{global}");
    assert_eq!(global["bm25_lane_degraded"], false, "{global}");
    assert_eq!(
        global["bm25_lane_degraded_index_ids"],
        serde_json::json!([]),
        "{global}"
    );
    assert!(has_rows(&global["results"]), "{global}");
    let typeahead = fx.typeahead().await;
    assert_eq!(typeahead["bm25_lane_degraded"], false, "{typeahead}");
    assert!(has_rows(&typeahead["hits"]), "{typeahead}");
    let chat = fx.chat().await;
    assert_eq!(chat["bm25_lane_degraded"], false, "{chat}");
    assert!(has_rows(&chat["sources"]), "{chat}");
}
