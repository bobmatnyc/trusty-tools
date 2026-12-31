//! AWS Bedrock Converse transport — a thin bridge onto `trusty_common::inference`
//! (#2407 migration).
//!
//! Why: the entire Bedrock Converse wire integration (region resolution, the AWS
//! credential chain, the `ChatRequest`/`ChatResponse` <-> Converse conversion,
//! and the `cachePoint` prompt-cache translation) moved into the shared
//! `trusty_common::inference::bedrock` adapter in #2407, so every consumer shares
//! ONE implementation instead of tcode owning a private ~1000-SLOC copy. This
//! module is what remains in tcode: a thin wrapper that delegates every method
//! to the shared adapter. Its local rules: a request whose `temperature`
//! (#12517) or `cachePoint` blocks (#12453) the model rejects is sent again
//! without them, once per field; and an Ergo request is sent with no cache
//! points and no temperature in the first place (#12453, `bedrock_ergo.rs`).
//! What: [`BedrockChatClient`] wraps a
//! [`trusty_common::inference::BedrockAdapter`] and implements
//! [`InferenceAdapter`] by delegation. Since #4425 unified trusty-code's wire
//! types with `trusty_common::inference`'s, the wrapper no longer converts
//! anything: the request, the response, and the error type are already the
//! shared ones, so the former `super::convert` bridge is gone. The shared
//! adapter constructs its AWS client lazily on first `chat`, so
//! [`Self::from_env`]/[`Self::new`] touch no AWS credentials.
//! [`Self::new`]/[`Self::region`] are thin passthroughs kept for public-API
//! compatibility with the pre-#2407 local transport (no in-tree caller uses
//! them post-migration, but this is a published rlib crate and the surface
//! removal would otherwise be undocumented/silent).
//!
//! Streaming (#4425/#4426): [`Self::chat_stream`] forwards to the shared
//! adapter's, which since #4426 is a NATIVE `ConverseStream` transport — a
//! Bedrock turn arrives token-by-token, not as one buffered delta. This
//! wrapper needed no edit for that (only this doc line): because it delegates
//! rather than reimplements, the whole change landed inside
//! `trusty_common::inference::bedrock`.
//! Test: `bedrock::tests::*` (offline construction) plus the shared adapter's own
//! conversion + `#[ignore]`-gated live coverage in
//! `trusty_common::inference::bedrock`.

use std::borrow::Cow;

use async_trait::async_trait;
use trusty_common::inference::{
    BedrockAdapter, BedrockError, ChatRequest, ChatResponse, ChatStream, InferenceAdapter,
    InferenceError, ProviderCapabilities, ToolChoice,
};

use crate::provider::RequestOverrides;

// #12453: Ergo is sent no cache points and no temperature.
#[path = "bedrock_ergo.rs"]
mod ergo;

/// AWS Bedrock Converse transport, backed by the shared inference adapter.
///
/// Why: satisfies the same `chat(&ChatRequest) -> Result<ChatResponse, ..>`
/// contract every other tcode transport exposes, so `DispatchingLlmClient`
/// (`super::dispatch`) can route `bedrock/*` slugs here without any caller
/// knowing the backend differs — while the Converse mechanics live in
/// `trusty_common::inference::bedrock`, not in this crate.
/// What: holds a shared [`BedrockAdapter`] (which owns the resolved region and a
/// lazily-built AWS client). `Debug` so `DispatchingLlmClient`'s
/// `OnceCell<BedrockChatClient>` can derive it.
/// Test: `bedrock::tests::from_env_constructs_offline`.
#[derive(Debug)]
pub struct BedrockChatClient {
    inner: BedrockAdapter,
}

impl BedrockChatClient {
    /// Construct a `BedrockChatClient` for an explicit (or default) region.
    ///
    /// Why: public-API compatibility passthrough — the pre-#2407 local transport
    /// exposed this constructor; no in-tree caller uses it today (everything goes
    /// through [`Self::from_env`] via `DispatchingLlmClient`), but this is a
    /// published rlib crate, so the constructor is kept rather than silently
    /// dropped.
    /// What: wraps [`BedrockAdapter::new`] with `region`. Async + `Result` to
    /// match the pre-migration signature; never actually fails.
    /// Test: `bedrock::tests::new_constructs_offline`.
    pub async fn new(region: Option<&str>) -> Result<Self, InferenceError> {
        Ok(Self {
            inner: BedrockAdapter::new(region),
        })
    }

    /// Construct a `BedrockChatClient` from the environment.
    ///
    /// Why: the convenience entry point `DispatchingLlmClient` lazily calls on
    /// the first `bedrock/*` request. Region resolves from
    /// `TRUSTY_AWS_REGION`/`AWS_REGION`/default; credentials come from the AWS
    /// chain, resolved lazily on the first `chat`, so this never touches AWS.
    /// What: delegates to [`Self::new`] with `region: None`.
    /// Test: `bedrock::tests::from_env_constructs_offline`.
    pub async fn from_env() -> Result<Self, InferenceError> {
        Self::new(None).await
    }

    /// A client for an assistant's declared AWS `region` and `profile`.
    ///
    /// Why (#14745): an assistant's `[llm] aws_profile` / `aws_region` must
    /// reach the Bedrock client.
    /// What: [`BedrockAdapter::new`] with `region`, then
    /// [`BedrockAdapter::with_profile`]. Touches no file, credential or
    /// network; an undefined profile is refused by [`Self::check_profile`]
    /// and, at the latest, before the first call builds the AWS client.
    /// `None`/`None` is [`Self::from_env`].
    /// Test: `bedrock::tests::with_profile_keeps_the_region_and_refuses_an_undefined_profile`.
    pub fn with_profile(region: Option<&str>, profile: Option<&str>) -> Self {
        Self {
            inner: BedrockAdapter::new(region).with_profile(profile),
        }
    }

    /// Refuse a declared profile the AWS config and credentials files do not
    /// define, naming it; `Ok` when none is declared.
    ///
    /// Why (#14745): an engine that will call Bedrock checks this at start.
    /// What: [`BedrockAdapter::check_profile`]. Reads profile files only.
    /// Test: `bedrock::tests::with_profile_keeps_the_region_and_refuses_an_undefined_profile`.
    pub fn check_profile(&self) -> Result<(), InferenceError> {
        self.inner.check_profile()
    }

    /// The AWS region this client is configured for.
    ///
    /// Why: public-API compatibility passthrough (see [`Self::new`]) — exposed
    /// for diagnostics and telemetry by any caller that held the pre-#2407 type.
    /// What: delegates to the shared adapter's `region()`.
    /// Test: `bedrock::tests::region_reports_resolved_value`.
    pub fn region(&self) -> &str {
        self.inner.region()
    }
}

/// Delegating [`InferenceAdapter`] impl (#4425).
///
/// Why: `DispatchingLlmClient` routes `bedrock/*` slugs here through the SHARED
/// trait, so this wrapper must satisfy that trait rather than expose a
/// look-alike inherent `chat`. Every method delegates — including the
/// capability and tool-choice hooks, which Bedrock overrides with the
/// Anthropic dialect: forwarding them (instead of inheriting the trait's
/// OpenAI-dialect defaults) is what keeps a `bedrock/*` turn wire-identical to
/// calling the shared adapter directly.
/// What: name/capabilities/chat/chat_stream/map_tool_choice all forward to
/// [`BedrockAdapter`]. The capability-derived `supports_*` defaults need no
/// override because they read `capabilities()`, which is forwarded.
/// `chat`/`chat_stream` retry without `temperature` or the cache markers when
/// the model rejects them (#12517, #12453, `without_rejected_field`).
/// Test: `bedrock::tests::*`; wire behaviour is covered by the shared adapter's
/// own tests.
#[async_trait]
impl InferenceAdapter for BedrockChatClient {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        self.inner.capabilities()
    }

    // #4425: forward the model-aware form too — a decorator that answered it
    // from the trait default would silently drop back to `capabilities()` and
    // stop reflecting the wrapped adapter.
    fn capabilities_for(&self, model: &str) -> &ProviderCapabilities {
        self.inner.capabilities_for(model)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        // #12518: an unreadable override is refused, never sent as defaults.
        let overrides =
            RequestOverrides::resolved().map_err(|e| InferenceError::Provider(e.to_string()))?;
        let fields = overrides.bedrock_request_fields(&request.model);
        let target = WithFields::new(&self.inner, fields.as_ref());
        chat_omitting_rejected_fields(&target, request, overrides).await
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        // #12518: an unreadable override is refused, never sent as defaults.
        let overrides =
            RequestOverrides::resolved().map_err(|e| InferenceError::Provider(e.to_string()))?;
        let fields = overrides.bedrock_request_fields(&request.model);
        let target = WithFields::new(&self.inner, fields.as_ref());
        chat_stream_omitting_rejected_fields(&target, request, overrides).await
    }

    fn map_tool_choice(&self, choice: ToolChoice) -> serde_json::Value {
        self.inner.map_tool_choice(choice)
    }
}

/// The shared adapter with `additionalModelRequestFields` attached (#12518).
///
/// Why: the 1M-context opt-in has no `ChatRequest` field, so the fields ride
/// beside the request; the retry loop below stays generic over the adapter.
/// What: `chat`/`chat_stream` call the adapter's `*_with_fields` methods
/// with `fields`; everything else delegates.
/// Test: `provider::request_overrides_tests::bedrock_1m_flag_is_sent_for_opus_and_not_ergo`
/// (the fields); the mount is tested in `trusty_common::inference::bedrock`.
struct WithFields<'a> {
    inner: &'a BedrockAdapter,
    fields: Option<&'a serde_json::Value>,
}

impl<'a> WithFields<'a> {
    fn new(inner: &'a BedrockAdapter, fields: Option<&'a serde_json::Value>) -> Self {
        Self { inner, fields }
    }
}

#[async_trait]
impl InferenceAdapter for WithFields<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        self.inner.capabilities()
    }

    fn capabilities_for(&self, model: &str) -> &ProviderCapabilities {
        self.inner.capabilities_for(model)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.inner.chat_with_fields(request, self.fields).await
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.inner
            .chat_stream_with_fields(request, self.fields)
            .await
    }

    fn map_tool_choice(&self, choice: ToolChoice) -> serde_json::Value {
        self.inner.map_tool_choice(choice)
    }
}

/// Most field-rejection retries one turn gets (#12453): one per field this
/// wrapper can drop (`cachePoint`, `temperature`).
const MAX_FIELD_RETRIES: usize = 2;

/// The same request without the field `err` says the model rejects; `None`
/// when `err` names no field this wrapper can drop, or the field is already
/// gone.
///
/// Why: the agent loop sends `temperature: Some(0.0)` and cache markers on
/// every turn. A Bedrock model that rejects either field failed the whole run
/// before turn 1 (#12517 for `temperature`, #12453 for `cachePoint`). AWS
/// names the field in its error, so a retry without it covers every such
/// model; a model list cannot cover one nobody has named yet, and a model
/// that caches (Opus, Sonnet) never sees the retry, so it keeps its cache
/// points.
/// What: only a Bedrock 400 `ValidationException` counts, and only its reason
/// (the text after `ValidationException:`) is read. A reason naming
/// `cachePoint` or "cache point" drops every cache marker (system prompt, history, tools) when
/// the request carries one; a message naming `temperature` drops the
/// temperature when it is set. Each field can be dropped once, which bounds
/// the retries. (#12518) Each drop is logged with the field and the reason.
/// Test: `bedrock::tests::rejected_temperature_is_retried_without_it`,
/// `bedrock::tests::accepted_temperature_and_other_validation_errors_are_untouched`,
/// `bedrock::tests::rejected_cache_point_is_retried_without_cache_markers`,
/// `bedrock::tests::a_caching_model_keeps_its_cache_markers`,
/// `bedrock::tests::cache_point_and_temperature_rejections_retry_once_each`,
/// `bedrock::ergo_tests::cache_point_placement_rejection_retries_without_cache_points`,
/// `bedrock::ergo_tests::forced_placement_rejection_surfaces_unretried`.
/// (#12518) Under a forced cache placement a cache-point rejection is
/// returned, not retried.
fn without_rejected_field(
    request: &ChatRequest,
    err: &InferenceError,
    overrides: &RequestOverrides,
) -> Option<ChatRequest> {
    let InferenceError::Bedrock(BedrockError::Api {
        status: 400,
        code: Some(code),
        message,
    }) = err
    else {
        return None;
    };
    if code != "ValidationException" {
        return None;
    }
    // #12453: read only AWS's reason, never the model id the message quotes
    // ahead of it — a slug can itself contain "temperature".
    let reason_text = message
        .rsplit_once("ValidationException:")
        .map_or(message.as_str(), |(_, reason)| reason);
    let reason = reason_text.to_ascii_lowercase();
    // #12453: a model that does not cache rejects every cachePoint block;
    // Ergo rejects a misplaced one as "Cache point cannot be inserted ...".
    let names_cache_point = reason.contains("cachepoint") || reason.contains("cache point");
    // #12518: every retry is logged with the field and AWS's masked reason.
    let log = |field| {
        super::rejected_field::log_field_retry("bedrock", &request.model, field, reason_text)
    };
    // #12518: a forced placement is the probe's question; its rejection
    // surfaces with AWS's reason instead of being retried away.
    if names_cache_point && overrides.cache_forced() {
        let placement = overrides.cache_placement.unwrap_or_default();
        tracing::warn!(
            model = %request.model,
            %placement,
            "Bedrock rejected the forced cache placement; not retried: {}",
            crate::task::redact_error(reason_text.trim())
        );
        return None;
    }
    if names_cache_point && carries_cache_markers(request) {
        log("cachePoint");
        return Some(without_cache_markers(request));
    }
    if reason.contains("temperature") && request.temperature.is_some() {
        log("temperature");
        return Some(ChatRequest {
            temperature: None,
            ..request.clone()
        });
    }
    None
}

/// Whether any message or tool carries a cache marker — the three sources
/// the shared adapter turns into Converse `cachePoint` blocks.
fn carries_cache_markers(request: &ChatRequest) -> bool {
    request.messages.iter().any(|m| m.cache_control.is_some())
        || request
            .tools
            .iter()
            .flatten()
            .any(|t| t.function.cache_control.is_some())
}

/// `request` with every message and tool cache marker cleared, so the shared
/// adapter emits no `cachePoint` block.
fn without_cache_markers(request: &ChatRequest) -> ChatRequest {
    let mut stripped = request.clone();
    for message in &mut stripped.messages {
        message.cache_control = None;
    }
    for tool in stripped.tools.iter_mut().flatten() {
        tool.function.cache_control = None;
    }
    stripped
}

/// One unary Converse turn through `inner`, retried without each field the
/// model rejects.
///
/// What: the request is first shaped by `ergo::placed_for_model`
/// (#12453), then retried as [`without_rejected_field`] says; at most
/// [`MAX_FIELD_RETRIES`] retries, and any other outcome is returned unchanged.
/// Test: `bedrock::tests::rejected_temperature_is_retried_without_it`,
/// `bedrock::tests::cache_point_and_temperature_rejections_retry_once_each`,
/// `bedrock::ergo_tests::ergo_slot20_tool_then_user_turn_is_one_accepted_request`.
async fn chat_omitting_rejected_fields<A: InferenceAdapter + ?Sized>(
    inner: &A,
    request: &ChatRequest,
    overrides: &RequestOverrides,
) -> Result<ChatResponse, InferenceError> {
    // #12453: Ergo gets no temperature and (#12699) only the system cache
    // point; then retry
    // without each field the model rejected, at most once each.
    let mut current = ergo::placed_for_model(request, overrides);
    for _ in 0..MAX_FIELD_RETRIES {
        match inner.chat(&current).await {
            Err(err) => match without_rejected_field(&current, &err, overrides) {
                Some(retry) => {
                    // #13793: nobody above sees this failure.
                    super::charge::note_failed_call(&err);
                    current = Cow::Owned(retry);
                }
                None => return Err(err),
            },
            reply => return reply,
        }
    }
    inner.chat(&current).await
}

/// One `ConverseStream` handshake through `inner`, retried without each field
/// the model rejects.
///
/// What: as [`chat_omitting_rejected_fields`]. AWS validates the request at
/// the handshake, before any event, so nothing has streamed when it retries.
/// Test: `bedrock::tests::rejected_cache_point_is_retried_without_cache_markers`,
/// `bedrock::ergo_tests::ergo_slot20_tool_then_user_turn_is_one_accepted_request`.
async fn chat_stream_omitting_rejected_fields<A: InferenceAdapter + ?Sized>(
    inner: &A,
    request: &ChatRequest,
    overrides: &RequestOverrides,
) -> Result<ChatStream, InferenceError> {
    // #12453: Ergo gets no temperature and (#12699) only the system cache
    // point; then retry
    // without each field the model rejected, at most once each.
    let mut current = ergo::placed_for_model(request, overrides);
    for _ in 0..MAX_FIELD_RETRIES {
        match inner.chat_stream(&current).await {
            Err(err) => match without_rejected_field(&current, &err, overrides) {
                Some(retry) => {
                    // #13793: nobody above sees this failure.
                    super::charge::note_failed_call(&err);
                    current = Cow::Owned(retry);
                }
                None => return Err(err),
            },
            opened => return opened,
        }
    }
    inner.chat_stream(&current).await
}

// ── Tests ─────────────────────────────────────────────────────────────────────

// #12453: what the wrapper sends Ergo.
#[cfg(test)]
#[path = "bedrock_ergo_tests.rs"]
mod ergo_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// #14745: `with_profile` keeps the declared region, builds without
    /// touching AWS, and `check_profile` refuses a profile no AWS file
    /// defines, naming it; no declared profile passes.
    /// Test: this test.
    #[test]
    fn with_profile_keeps_the_region_and_refuses_an_undefined_profile() {
        let client = BedrockChatClient::with_profile(Some("eu-west-1"), Some("missing-14745"));
        assert_eq!(client.region(), "eu-west-1");
        let err = client
            .check_profile()
            .expect_err("an undefined profile is refused");
        assert!(err.to_string().contains("'missing-14745'"), "{err}");
        BedrockChatClient::with_profile(Some("eu-west-1"), None)
            .check_profile()
            .expect("no declared profile passes");
    }

    /// `from_env` builds a client without touching AWS (the shared adapter's
    /// client is lazy).
    ///
    /// Why: pins that constructing the Bedrock transport — e.g. on the first
    /// `bedrock/*` dispatch — requires no AWS credentials, matching the
    /// pre-migration lazy-construction guarantee (#2245).
    /// What: call `from_env`; assert it succeeds.
    /// Test: this test.
    #[tokio::test]
    async fn from_env_constructs_offline() {
        assert!(BedrockChatClient::from_env().await.is_ok());
    }

    /// `new` with an explicit region builds a client without touching AWS.
    ///
    /// Why: pins the public-API-compatibility constructor's lazy-construction
    /// guarantee, matching [`from_env_constructs_offline`].
    /// What: call `new(Some("us-west-2"))`; assert it succeeds.
    /// Test: this test.
    #[tokio::test]
    async fn new_constructs_offline() {
        assert!(BedrockChatClient::new(Some("us-west-2")).await.is_ok());
    }

    /// `region()` reports the resolved region, explicit value preferred.
    ///
    /// Why: pins the public-API-compatibility accessor actually reflects what
    /// the shared adapter resolved, not a stale/default value.
    /// What: build with an explicit region; assert `region()` returns it.
    /// Test: this test.
    #[tokio::test]
    async fn region_reports_resolved_value() {
        let client = BedrockChatClient::new(Some("eu-west-1"))
            .await
            .expect("build");
        assert_eq!(client.region(), "eu-west-1");
    }

    // ── #12517: models that reject `temperature` ────────────────────────────

    use std::sync::Mutex;
    use trusty_common::inference::{
        BedrockError, CacheControl, ChatMessage, ChatStreamEvent, FunctionDefinition, ProviderId,
        ToolDefinition, capabilities,
    };

    /// A Converse-shaped model id `accepts_temperature` does not classify, so
    /// the shared adapter still sends `temperature` for it.
    const UNLISTED_MODEL: &str = "bedrock/vendor.model-that-rejects-temperature-v1:0";

    /// A stand-in for the shared Bedrock adapter that answers like AWS.
    ///
    /// What: records each request's `temperature`; when `reject` is set and the
    /// request carries a temperature, fails with a 400 `ValidationException`
    /// whose message ends in `reject`, else succeeds. No AWS, no network.
    /// #12453: what AWS answers a model that does not cache.
    const CACHE_POINT_REJECTION: &str =
        "This model doesn't support the cachePoint field. Remove cachePoint and try again.";

    struct StubConverse {
        reject: Option<&'static str>,
        /// #12453: reject a request that carries any cache marker.
        reject_cache: bool,
        /// #12453: answer every request with the cachePoint rejection.
        always_reject_cache: bool,
        seen: Mutex<Vec<Option<f32>>>,
        seen_cache: Mutex<Vec<bool>>,
    }

    impl StubConverse {
        fn new(reject: Option<&'static str>) -> Self {
            Self {
                reject,
                reject_cache: false,
                always_reject_cache: false,
                seen: Mutex::new(Vec::new()),
                seen_cache: Mutex::new(Vec::new()),
            }
        }

        fn rejecting_cache(reject: Option<&'static str>) -> Self {
            Self {
                reject_cache: true,
                ..Self::new(reject)
            }
        }

        fn seen(&self) -> Vec<Option<f32>> {
            self.seen.lock().expect("stub mutex").clone()
        }

        fn seen_cache(&self) -> Vec<bool> {
            self.seen_cache.lock().expect("stub mutex").clone()
        }

        fn rejection(request: &ChatRequest, reason: &str) -> InferenceError {
            InferenceError::Bedrock(BedrockError::Api {
                status: 400,
                code: Some("ValidationException".into()),
                message: format!(
                    "Converse call failed (model={}, region=us-east-1): service error: \
                     ValidationException: {reason}",
                    request.model
                ),
            })
        }

        fn answer(&self, request: &ChatRequest) -> Result<(), InferenceError> {
            self.seen
                .lock()
                .expect("stub mutex")
                .push(request.temperature);
            let cached = carries_cache_markers(request);
            self.seen_cache.lock().expect("stub mutex").push(cached);
            if self.always_reject_cache || (self.reject_cache && cached) {
                return Err(Self::rejection(request, CACHE_POINT_REJECTION));
            }
            match (self.reject, request.temperature) {
                (Some(reason), Some(_)) => Err(Self::rejection(request, reason)),
                _ => Ok(()),
            }
        }
    }

    #[async_trait]
    impl InferenceAdapter for StubConverse {
        fn name(&self) -> &str {
            "bedrock"
        }

        fn capabilities(&self) -> &ProviderCapabilities {
            capabilities(ProviderId::Bedrock)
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

    /// The agent loop's request shape: `temperature: Some(0.0)`.
    fn turn_request(model: &str) -> ChatRequest {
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

    /// Why (#12517): a Bedrock model that rejects `temperature` failed every
    /// run-task before turn 1, because the agent loop always sends one.
    /// What: against a stub that rejects `temperature` with AWS's message,
    /// both the unary and the stream path succeed, and the second request of
    /// each carries no temperature.
    /// Test: this test.
    #[tokio::test]
    async fn rejected_temperature_is_retried_without_it() {
        let reason = "This model doesn't support the temperature field.";
        let request = turn_request(UNLISTED_MODEL);

        let unary = StubConverse::new(Some(reason));
        let reply =
            chat_omitting_rejected_fields(&unary, &request, &RequestOverrides::default()).await;
        assert!(reply.is_ok(), "unary turn must reach the model: {reply:?}");
        assert_eq!(unary.seen(), vec![Some(0.0), None]);

        let stream = StubConverse::new(Some(reason));
        let opened =
            chat_stream_omitting_rejected_fields(&stream, &request, &RequestOverrides::default())
                .await;
        assert!(
            opened.is_ok(),
            "stream turn must reach the model: {:?}",
            opened.err()
        );
        assert_eq!(stream.seen(), vec![Some(0.0), None]);
    }

    /// Why (#12517): the retry must not touch a model that accepts
    /// `temperature`, nor hide a validation error about something else.
    /// What: an accepting stub gets exactly one request with the caller's
    /// `temperature`; a `ValidationException` that does not name `temperature`
    /// is returned after one request, unretried.
    /// Test: this test.
    #[tokio::test]
    async fn accepted_temperature_and_other_validation_errors_are_untouched() {
        let request = turn_request("bedrock/us.anthropic.claude-sonnet-4-6");

        let accepting = StubConverse::new(None);
        assert!(
            chat_omitting_rejected_fields(&accepting, &request, &RequestOverrides::default())
                .await
                .is_ok()
        );
        assert!(
            chat_stream_omitting_rejected_fields(
                &accepting,
                &request,
                &RequestOverrides::default()
            )
            .await
            .is_ok()
        );
        assert_eq!(accepting.seen(), vec![Some(0.0), Some(0.0)]);

        let other = StubConverse::new(Some("The provided model identifier is invalid."));
        let reply =
            chat_omitting_rejected_fields(&other, &request, &RequestOverrides::default()).await;
        assert!(reply.is_err(), "an unrelated 400 must surface");
        assert_eq!(other.seen(), vec![Some(0.0)]);
    }

    // ── #12453: models that reject `cachePoint` ─────────────────────────────

    /// The agent loop's request with all three cache markers set: the system
    /// prompt, the last history message, and the last tool.
    fn cached_turn_request(model: &str) -> ChatRequest {
        let mut system = ChatMessage::system("You are the PM.");
        system.cache_control = Some(CacheControl::ephemeral());
        let mut task = ChatMessage::user("hello");
        task.cache_control = Some(CacheControl::ephemeral());
        ChatRequest {
            messages: vec![system, task],
            tools: Some(vec![ToolDefinition::function(FunctionDefinition {
                name: "bash".into(),
                description: None,
                parameters: None,
                cache_control: Some(CacheControl::ephemeral()),
            })]),
            ..turn_request(model)
        }
    }

    /// Why (#12453): Bedrock rejected every request to a model that does not
    /// cache, before turn 1, because the request always carries cache markers.
    /// What: against a stub that rejects any cache marker with AWS's message,
    /// both the unary and the stream path succeed, and the second request of
    /// each carries no cache marker.
    /// Test: this test.
    #[tokio::test]
    async fn rejected_cache_point_is_retried_without_cache_markers() {
        // #12453: not Ergo, which `ergo::placed_for_model` strips up front.
        let request = cached_turn_request(UNLISTED_MODEL);

        let unary = StubConverse::rejecting_cache(None);
        let reply =
            chat_omitting_rejected_fields(&unary, &request, &RequestOverrides::default()).await;
        assert!(reply.is_ok(), "unary turn must reach the model: {reply:?}");
        assert_eq!(unary.seen_cache(), vec![true, false]);

        let stream = StubConverse::rejecting_cache(None);
        let opened =
            chat_stream_omitting_rejected_fields(&stream, &request, &RequestOverrides::default())
                .await;
        assert!(
            opened.is_ok(),
            "stream turn must reach the model: {:?}",
            opened.err()
        );
        assert_eq!(stream.seen_cache(), vec![true, false]);
    }

    /// Why (#12453): a model that caches (Opus, Sonnet) must keep its cache
    /// points; only a rejection may drop them.
    /// What: an accepting stub sees one request per path, with markers; a
    /// stub that rejects only `temperature` gets the retry with markers kept.
    /// Test: this test.
    #[tokio::test]
    async fn a_caching_model_keeps_its_cache_markers() {
        let request = cached_turn_request("bedrock/us.anthropic.claude-sonnet-4-6");

        let accepting = StubConverse::new(None);
        assert!(
            chat_omitting_rejected_fields(&accepting, &request, &RequestOverrides::default())
                .await
                .is_ok()
        );
        assert!(
            chat_stream_omitting_rejected_fields(
                &accepting,
                &request,
                &RequestOverrides::default()
            )
            .await
            .is_ok()
        );
        assert_eq!(accepting.seen_cache(), vec![true, true]);

        let temperature_only =
            StubConverse::new(Some("This model doesn't support the temperature field."));
        assert!(
            chat_omitting_rejected_fields(
                &temperature_only,
                &request,
                &RequestOverrides::default()
            )
            .await
            .is_ok()
        );
        assert_eq!(temperature_only.seen(), vec![Some(0.0), None]);
        assert_eq!(temperature_only.seen_cache(), vec![true, true]);
    }

    /// Why (#12453): a model may reject both `cachePoint` and `temperature`;
    /// AWS names one per answer, so each needs its own retry, and the two
    /// together must not loop.
    /// What: a stub rejecting both gets exactly three requests (both fields,
    /// then without cache markers, then without either) and the turn
    /// succeeds; a stub that rejects `cachePoint` no matter what gets two
    /// requests and the error comes back.
    /// Test: this test.
    #[tokio::test]
    async fn cache_point_and_temperature_rejections_retry_once_each() {
        let request = cached_turn_request(UNLISTED_MODEL);
        let reason = "This model doesn't support the temperature field.";

        let both = StubConverse::rejecting_cache(Some(reason));
        let reply =
            chat_omitting_rejected_fields(&both, &request, &RequestOverrides::default()).await;
        assert!(reply.is_ok(), "the turn must reach the model: {reply:?}");
        assert_eq!(both.seen(), vec![Some(0.0), Some(0.0), None]);
        assert_eq!(both.seen_cache(), vec![true, false, false]);

        let both_stream = StubConverse::rejecting_cache(Some(reason));
        let opened = chat_stream_omitting_rejected_fields(
            &both_stream,
            &request,
            &RequestOverrides::default(),
        )
        .await;
        assert!(opened.is_ok(), "stream: {:?}", opened.err());
        assert_eq!(both_stream.seen_cache(), vec![true, false, false]);

        let stubborn = StubConverse {
            always_reject_cache: true,
            ..StubConverse::new(None)
        };
        let reply =
            chat_omitting_rejected_fields(&stubborn, &request, &RequestOverrides::default()).await;
        assert!(
            reply.is_err(),
            "a rejection that survives the retry surfaces"
        );
        assert_eq!(stubborn.seen_cache(), vec![true, false]);
    }
}
