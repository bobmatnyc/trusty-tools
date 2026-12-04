//! Rejected-field retry on the OpenAI-compatible transport (#12518).
//!
//! Every test injects a stub adapter into the client's adapter cache, so no
//! credential is resolved and no network is touched.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trusty_common::inference::{
    ChatMessage, ChatRequest, ChatResponse, ChatStream, ChatStreamEvent, InferenceAdapter,
    InferenceError, ProviderCapabilities, capabilities, registry::ProviderId,
};

use trusty_common::credentials::MemoryKeyStore;

use super::OpenAiCompatClient;

/// A fake OpenRouter key: secret-shaped, so the log must mask it.
///
/// Built at runtime so no key-shaped literal sits in source (push protection).
static FAKE_KEY: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("sk-{}-{}-{}", "or", "v1", "0123456789abcdef".repeat(4)));

/// OpenRouter's shape for an upstream 400 that rejects `temperature`.
fn temperature_rejection_body() -> String {
    let raw = serde_json::json!({
        "error": {
            "message": format!(
                "Unsupported parameter: 'temperature' is not supported with this model. \
                 (request key {})",
                *FAKE_KEY
            )
        }
    })
    .to_string();
    serde_json::json!({
        "error": {
            "message": "Provider returned error",
            "code": 400,
            "metadata": { "raw": raw, "provider_name": "Z.AI" }
        }
    })
    .to_string()
}

/// A stub OpenRouter adapter: answers `status`/`body` while the request
/// carries a temperature, else succeeds. Records each request's temperature.
struct StubOpenRouter {
    status: u16,
    body: String,
    seen: Mutex<Vec<Option<f32>>>,
}

impl StubOpenRouter {
    fn new(status: u16, body: String) -> Arc<Self> {
        Arc::new(Self {
            status,
            body,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<Option<f32>> {
        self.seen.lock().expect("stub mutex").clone()
    }

    fn answer(&self, request: &ChatRequest) -> Result<(), InferenceError> {
        self.seen
            .lock()
            .expect("stub mutex")
            .push(request.temperature);
        match request.temperature {
            Some(_) => Err(InferenceError::Api {
                status: self.status,
                body: self.body.clone(),
            }),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl InferenceAdapter for StubOpenRouter {
    fn name(&self) -> &str {
        "openrouter"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenRouter)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.answer(request)?;
        Ok(ChatResponse {
            id: "stub".into(),
            model: request.model.clone(),
            choices: Vec::new(),
            usage: Default::default(),
        })
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.answer(request)?;
        Ok(Box::pin(futures_util::stream::empty::<
            Result<ChatStreamEvent, InferenceError>,
        >()))
    }
}

/// A client whose OpenRouter adapter is `stub`.
async fn client_with(stub: Arc<StubOpenRouter>) -> OpenAiCompatClient {
    let client = OpenAiCompatClient::with_config(
        Box::new(MemoryKeyStore::new()),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
        "http://127.0.0.1:9".into(),
    );
    client
        .adapters
        .lock()
        .await
        .insert(ProviderId::OpenRouter, stub);
    client
}

/// The agent loop's request shape for `model`.
fn turn(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![ChatMessage::user("hello")],
        temperature: Some(0.0),
        max_tokens: Some(64),
        tools: None,
        tool_choice: None,
        stop: None,
        usage: None,
        response_schema: None,
    }
}

/// A `MakeWriter` collecting every formatted log line.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log mutex").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log mutex")).into_owned()
    }
}

/// Why (#12518): an OpenRouter model that rejects `temperature` failed the
/// run before turn 1 — the OpenAI-compatible transport had no retry — and a
/// retry must say which field and why, without leaking a secret.
/// What: GLM 5.3 behind a stub that rejects temperature with OpenRouter's
/// nested 400 body succeeds on the second request, which carries no
/// temperature; the log names the field and the provider reason and masks
/// the secret-shaped key the reason quotes.
/// Test: this test.
#[tokio::test]
async fn openrouter_temperature_rejection_retries_and_logs_masked_reason() {
    let logs = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let stub = StubOpenRouter::new(400, temperature_rejection_body());
    let client = client_with(Arc::clone(&stub)).await;
    let reply = client.chat(&turn("z-ai/glm-5.3")).await;

    assert!(reply.is_ok(), "the turn must reach the model: {reply:?}");
    assert_eq!(stub.seen(), vec![Some(0.0), None]);
    let text = logs.text();
    assert!(text.contains("temperature"), "field logged: {text}");
    assert!(
        text.contains("is not supported with this model"),
        "provider reason logged: {text}"
    );
    assert!(
        !text.contains(FAKE_KEY.as_str()),
        "secret must be masked: {text}"
    );
}

/// Why (#12518): the stream path must retry exactly like the blocking one.
/// What: the handshake rejection is retried once without temperature.
/// Test: this test.
#[tokio::test]
async fn stream_handshake_rejection_retries_without_temperature() {
    let stub = StubOpenRouter::new(400, temperature_rejection_body());
    let client = client_with(Arc::clone(&stub)).await;
    let opened = client.chat_stream(&turn("moonshotai/kimi-k3")).await;
    assert!(opened.is_ok(), "stream must open: {:?}", opened.err());
    assert_eq!(stub.seen(), vec![Some(0.0), None]);
}

/// Why (#12518): a 400 that names no droppable field must surface, not loop.
/// What: one request; the error is returned.
/// Test: this test.
#[tokio::test]
async fn unrelated_400_is_not_retried() {
    let body = r#"{"error":{"message":"tools[0].function.parameters is invalid"}}"#;
    let stub = StubOpenRouter::new(400, body.to_string());
    let client = client_with(Arc::clone(&stub)).await;
    let reply = client.chat(&turn("z-ai/glm-5.3")).await;
    assert!(reply.is_err());
    assert_eq!(stub.seen(), vec![Some(0.0)]);
}

/// Why (#12518): a provider forced to OpenRouter must reach OpenRouter with
/// the model id the caller named, and a real `openrouter/auto` must survive.
/// Test: this test.
#[test]
fn forced_openrouter_slug_routes_and_sends_the_named_model() {
    let forced = crate::provider::route_slug(
        Some(crate::provider::RouteProvider::OpenRouter),
        "fireworks/x",
    );
    let provider = OpenAiCompatClient::provider_for_slug(&forced);
    assert_eq!(provider, ProviderId::OpenRouter);
    assert_eq!(
        OpenAiCompatClient::wire_model(provider, &forced),
        "fireworks/x"
    );
    assert_eq!(
        OpenAiCompatClient::wire_model(ProviderId::OpenRouter, "openrouter/auto"),
        "openrouter/auto"
    );
}
