//! `search.chat` says when its index could not be searched (#5917).
//!
//! Why: chat answered over a failed context search as if nothing had matched.
//! What: breaks the parent module's index, then reads the reply's
//! `index_search_failed` and the prompt that the model received.
//! Test: this module.

use super::*;

/// A chat model that answers at once, with no network, and keeps its prompt.
#[derive(Default)]
pub(super) struct PromptKeeper(std::sync::Mutex<String>);

#[async_trait::async_trait]
impl trusty_common::ChatProvider for PromptKeeper {
    fn name(&self) -> &str {
        "keeper"
    }
    fn model(&self) -> &str {
        "keeper"
    }
    async fn chat_stream(
        &self,
        messages: Vec<trusty_common::ChatMessage>,
        _tools: Vec<trusty_common::ToolDef>,
        tx: tokio::sync::mpsc::Sender<trusty_common::ChatEvent>,
    ) -> anyhow::Result<()> {
        *self.0.lock().expect("prompt") = messages[0].content.clone();
        let _ = tx.send(trusty_common::ChatEvent::Delta("ok".into())).await;
        Ok(())
    }
}

impl PromptKeeper {
    /// Make a keeper the chat model of `state`.
    pub(super) fn install(state: &SearchAppState) -> Arc<Self> {
        let keeper = Arc::new(Self::default());
        let provider: Arc<dyn trusty_common::ChatProvider> = keeper.clone();
        assert!(state.chat_provider.set(Some(provider)).is_ok());
        keeper
    }

    /// Ask `question` of `index_id`; returns the reply and the system prompt.
    pub(super) async fn ask(
        &self,
        state: &Arc<SearchAppState>,
        index_id: &str,
        question: &str,
    ) -> (serde_json::Value, String) {
        let request = serde_json::json!({ "index_id": index_id, "message": question });
        let body = crate::service::ui::chat_report(
            state,
            serde_json::from_value(request).expect("request"),
        )
        .await
        .expect("chat answers");
        let prompt = self.0.lock().expect("prompt").clone();
        (body, prompt)
    }
}

/// Assert that both the chat reply and the model's prompt report the fault.
pub(super) fn assert_chat_reports_the_fault(body: &serde_json::Value, prompt: &str) {
    assert_eq!(
        (
            body["index_search_failed"].as_bool(),
            prompt.contains("The index could not be searched"),
        ),
        (Some(true), true),
        "chat hid that the index could not be searched (reply, prompt): {body}\n{prompt}"
    );
    assert_eq!(body["reply"], "ok", "the model still answers: {body}");
    assert_eq!(body["sources"], serde_json::json!([]), "{body}");
}

/// #5917: chat over an unreadable index says so to the client and to the model,
/// and gives neither the error's text nor a path. It answered as if the search
/// had found nothing.
#[tokio::test]
#[serial_test::serial]
async fn chat_over_an_unreadable_index_says_so_in_the_reply_and_the_prompt() {
    let fx = Fixture::build("chat-unread-5917").await;
    let model = PromptKeeper::install(&fx.state);
    fx.break_corpus_reads().await;
    let _parked = fx.park_reload().await;

    let (body, prompt) = model
        .ask(&fx.state, "chat-unread-5917", "authenticate_user")
        .await;
    assert_chat_reports_the_fault(&body, &prompt);
    let root = fx._tmp.path().to_string_lossy().into_owned();
    for text in [body.to_string(), prompt] {
        for internal in [root.as_str(), "corpus", "redb", "table"] {
            assert!(!text.contains(internal), "{internal:?} leaked: {text}");
        }
    }
}

/// #5917: the same for the other ways a chat's index goes unsearched: it is not
/// loaded, its corpus never opened (#4087), or a migration holds it (#6581).
#[tokio::test]
#[serial_test::serial]
async fn chat_over_an_index_that_cannot_be_searched_says_so() {
    let fx = Fixture::build("chat-migrating-5917").await;
    let model = PromptKeeper::install(&fx.state);

    let (body, prompt) = model.ask(&fx.state, "chat-absent-5917", "auth").await;
    assert_chat_reports_the_fault(&body, &prompt);

    let mut unopened = crate::core::indexer::CodeIndexer::new("chat-unopened-5917", "/nowhere");
    unopened.corpus_open_failed = true;
    fx.state
        .registry
        .register(crate::core::registry::IndexHandle::bare(
            crate::core::registry::IndexId::new("chat-unopened-5917"),
            Arc::new(tokio::sync::RwLock::new(unopened)),
            "/nowhere".into(),
        ));
    let (body, prompt) = model.ask(&fx.state, "chat-unopened-5917", "auth").await;
    assert_chat_reports_the_fault(&body, &prompt);

    let _window = open_migration_window(&fx).await;
    let (body, prompt) = model.ask(&fx.state, "chat-migrating-5917", "auth").await;
    assert_chat_reports_the_fault(&body, &prompt);
}

/// #5917 guard: over a healthy index, no match is still an empty context and no
/// fault, and a match still reaches the reply and the prompt.
#[tokio::test]
#[serial_test::serial]
async fn chat_over_a_healthy_index_reports_no_search_fault() {
    let fx = Fixture::build("chat-healthy-5917").await;
    let model = PromptKeeper::install(&fx.state);

    let (body, prompt) = model.ask(&fx.state, "chat-healthy-5917", "zzqxv").await;
    assert_eq!(body["index_search_failed"], false, "{body}");
    assert_eq!(body["sources"], serde_json::json!([]), "{body}");
    assert!(
        prompt.ends_with("=== Search Context ===\n\n=== End Context ==="),
        "{prompt}"
    );

    let (body, prompt) = model
        .ask(&fx.state, "chat-healthy-5917", "authenticate_user")
        .await;
    assert_eq!(body["index_search_failed"], false, "{body}");
    assert!(
        body["sources"].as_array().is_some_and(|s| !s.is_empty()),
        "{body}"
    );
    assert!(prompt.contains("fn authenticate_user()"), "{prompt}");
}
