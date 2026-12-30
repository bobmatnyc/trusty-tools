//! AWS Bedrock Converse API inference adapter (epic #2400 Wave 2, #2407).
//!
//! Why: Bedrock speaks the Anthropic-dialect Converse API (IAM-based auth, no
//! API key, private-VPC deployments), not the OpenAI-compatible
//! `/chat/completions` schema the [`super::providers::OpenAiCompatAdapter`]
//! family shares — so it needs its own [`InferenceAdapter`] implementation. This
//! module is that adapter, ported from tcode's WORKING `llm::bedrock` transport
//! (#2407) so the M3 bake-off `bedrock/us.anthropic.claude-sonnet-4-6` path is
//! preserved with no regression: the wire-format conversion (`convert`) and the
//! `cachePoint` prompt-cache translation (`cache`) are byte-for-byte the proven
//! logic, retargeted only from tcode's wire types to
//! [`crate::inference::types`] and from `LlmError` to [`InferenceError`].
//! What: [`BedrockAdapter`] wraps a lazily-constructed
//! `aws_sdk_bedrockruntime::Client` (so a `Configurator` that merely registers
//! the factory never touches AWS credentials — #2245) and implements
//! [`InferenceAdapter`]: `chat` converts the request via [`build_converse_parts`]
//! (which funnels [`convert::build_converse_messages`]/
//! [`convert::build_tool_config`]), calls the unary `Converse` operation, maps
//! a failed send to a typed [`InferenceError::Bedrock`] (#10892), and converts
//! the response back via
//! [`convert::converse_output_to_chat_response`]; `chat_stream` (#4426) sends the
//! SAME converted request to `ConverseStream` instead and maps its binary
//! event-stream framing into the neutral [`ChatStream`] via [`stream`], so a
//! `bedrock/*` turn streams token-by-token rather than falling back to the
//! trait's buffered default; `map_tool_choice` emits Converse's own tool-choice
//! JSON shape. Region resolves `TRUSTY_AWS_REGION` > `AWS_REGION` > `us-east-1`;
//! credentials come from the standard AWS credential chain (env,
//! `~/.aws/credentials`, IMDS, SSO — so `AWS_PROFILE=cto` works with zero code
//! changes), unless [`BedrockAdapter::with_profile`] declares a profile, which
//! then supplies them (#14745, the `profile` module). [`register_bedrock_factory`]
//! wires the adapter into a
//! [`Configurator`] under [`ProviderId::Bedrock`].
//! Test: `super::tests::*` (region resolution, message/tool-choice/response
//! conversion, and the `stream_*` suite driving the real streaming path against
//! a scripted `ConverseStream` event sequence — all offline, no real AWS) plus
//! `#[ignore]`-gated live `Converse` and `ConverseStream` calls; the configurator
//! wiring is covered by `crates/trusty-common/tests/inference_bedrock.rs`.

pub mod arn;
pub(crate) mod cache;
mod canonical_body;
pub(crate) mod convert;
mod profile;
mod reasoning;
mod send_error;
pub(crate) mod stream;

// #12518: the cachePoint size floor, so a caller can tell a marker it forces
// will not be sent.
pub use cache::{MIN_CACHEABLE_TOKENS, estimate_tokens, estimate_tools_tokens};

use std::time::Duration;

use async_trait::async_trait;
use aws_config::BehaviorVersion;
use aws_config::meta::region::RegionProviderChain;
use aws_sdk_bedrockruntime::Client as BedrockRuntimeClient;
use aws_sdk_bedrockruntime::types::{
    InferenceConfiguration, Message, SystemContentBlock, ToolConfiguration,
};
use aws_types::SdkConfig;
use aws_types::region::Region;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::claude_temperature::accepts_temperature;
use crate::inference::adapter::InferenceAdapter;
use crate::inference::configurator::{Configurator, ResolvedProvider};
use crate::inference::error::InferenceError;
use crate::inference::registry::{ProviderCapabilities, ProviderId, capabilities};
use crate::inference::streaming::ChatStream;
use crate::inference::types::{ChatRequest, ChatResponse, ToolChoice};

/// Region env var: trusty-specific override (checked before the standard
/// `AWS_REGION`).
const ENV_REGION_TRUSTY: &str = "TRUSTY_AWS_REGION";
/// Region env var: standard AWS fallback.
const ENV_REGION_AWS: &str = "AWS_REGION";
/// Default AWS region when neither env var is set.
///
/// #5469: public so a consumer that reports the resolved region — trusty-review's
/// `BedrockProvider` — names this constant rather than repeating the literal.
pub const DEFAULT_REGION: &str = "us-east-1";

// #12677: the attempt policy is shared with `chat::bedrock_impl`, so it lives
// in `crate::bedrock_attempt` and both clients call it.
pub(crate) use crate::bedrock_attempt::{ATTEMPT_TIMEOUT, stream_attempt_override};

/// Resolve the AWS region for the Bedrock client.
///
/// Why: operators may specify region via either `TRUSTY_AWS_REGION`
/// (trusty-specific) or `AWS_REGION` (standard); the trusty var takes precedence.
/// #5469: public so trusty-review resolves the region through this walk instead
/// of its own copy of it.
/// What: reads the two env tiers and hands them to [`resolve_region_from`], which
/// returns the first non-empty value in priority order: `explicit`, then
/// `TRUSTY_AWS_REGION`, then `AWS_REGION`, else [`DEFAULT_REGION`].
/// Test: `super::tests::region_resolution_explicit_wins`,
/// `super::tests::region_resolution_trusty_env_wins_over_aws_env`,
/// `super::tests::region_resolution_aws_env_fallback`,
/// `super::tests::region_resolution_defaults_to_us_east_1`.
pub fn resolve_bedrock_region(explicit: Option<&str>) -> String {
    let trusty_env = std::env::var(ENV_REGION_TRUSTY).ok();
    let aws_env = std::env::var(ENV_REGION_AWS).ok();
    resolve_region_from(explicit, trusty_env.as_deref(), aws_env.as_deref())
}

/// Pick the first non-empty region among the four precedence tiers.
///
/// Why: [`resolve_bedrock_region`] reads process-wide env vars, so a test of its
/// precedence either inherits the developer's `AWS_REGION` or has to mutate
/// global state and race every other test in the binary. Taking the two env
/// tiers as arguments makes the ordering provable with neither hazard (#5706,
/// where trusty-review first drew this split; #5469 moved it here so the two
/// crates share one walk).
/// What: returns `explicit` > `trusty_env` > `aws_env` > [`DEFAULT_REGION`].
/// An empty `explicit` counts as unset; an env tier is trimmed first, so a
/// whitespace-only value counts as unset too.
/// Test: `super::tests::region_precedence_walk_tiers`.
pub fn resolve_region_from(
    explicit: Option<&str>,
    trusty_env: Option<&str>,
    aws_env: Option<&str>,
) -> String {
    if let Some(r) = explicit.filter(|s| !s.is_empty()) {
        return r.to_string();
    }
    [trusty_env, aws_env]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REGION)
        .to_string()
}

/// AWS Bedrock Converse API inference adapter.
///
/// Why: satisfies the shared [`InferenceAdapter`] contract so the configurator,
/// the agent loop, trusty-review, and tga can drive a `bedrock/*` model through
/// `Box<dyn InferenceAdapter>` identically to any OpenAI-dialect provider — the
/// Converse mechanics stay entirely inside this adapter.
/// What: holds the resolved region, a lazily-built `BedrockRuntimeClient` (a
/// `tokio::sync::OnceCell`, so construction touches no AWS credentials until the
/// first `chat` — a `Configurator` that merely registers the factory never hits
/// the AWS SDK, #2245), the Bedrock [`ProviderCapabilities`], the
/// `ConverseStream` attempt bound (#12677), and the declared AWS profile, if
/// any (#14745).
/// Test: `super::tests::*`.
#[derive(Debug)]
pub struct BedrockAdapter {
    region: String,
    client: OnceCell<BedrockRuntimeClient>,
    capabilities: ProviderCapabilities,
    /// Per-attempt bound for `ConverseStream`; [`ATTEMPT_TIMEOUT`] outside tests.
    stream_attempt_timeout: Duration,
    /// #14745: the AWS profile whose credentials sign the calls; `None` is the
    /// SDK default chain.
    profile: Option<String>,
    /// The AWS profile files to read; `None` is the SDK's defaults. A test seam.
    profile_files: Option<profile::ProfileFiles>,
}

/// Why: legacy Converse callers must preserve typed image/history content.
/// What: reuse the same validated role, image and tool conversion as the shared adapter.
/// Test: shared Bedrock conversion tests.
pub fn conversation_messages(
    messages: Vec<crate::inference::ChatMessage>,
) -> Result<(Vec<SystemContentBlock>, Vec<Message>), InferenceError> {
    convert::build_converse_messages(&ChatRequest::new("", messages))
}

impl BedrockAdapter {
    /// Construct a `BedrockAdapter` for the resolved (or defaulted) region.
    ///
    /// Why: construction must be synchronous and credential-free so an
    /// [`AdapterFactory`](crate::inference::AdapterFactory) closure can build it
    /// without an async context and a pure-OpenRouter run never touches AWS.
    /// The AWS client (whose config load is async and may touch the filesystem
    /// or IMDS) is deferred to the first [`Self::chat`] via the internal
    /// `OnceCell`.
    /// What: resolves the region (`region` > `TRUSTY_AWS_REGION` > `AWS_REGION` >
    /// `us-east-1`) and stores an empty client cell plus the Bedrock
    /// capabilities. Never fails.
    /// Test: `super::tests::region_resolution_*`,
    /// `super::tests::new_does_not_touch_aws`.
    pub fn new(region: Option<&str>) -> Self {
        Self {
            region: resolve_bedrock_region(region),
            client: OnceCell::new(),
            capabilities: *capabilities(ProviderId::Bedrock),
            stream_attempt_timeout: ATTEMPT_TIMEOUT,
            profile: None,
            profile_files: None,
        }
    }

    /// Construct a `BedrockAdapter` around an already-built Converse client.
    ///
    /// Why (#5469): a consumer that drives the Converse API itself —
    /// trusty-review's `BedrockProvider`, which keeps its own error mapping,
    /// pricing, and tool-use extraction — needs to inject a client built with
    /// `no_credentials()` so its unit tests exercise provider logic with no AWS
    /// reachable. The lazy `OnceCell` has no other seam for that, and without
    /// this knob the consumer keeps a private client field, which is the
    /// duplication this adapter exists to remove.
    /// What: stores `region` verbatim (no env walk — the caller has already
    /// resolved it) and pre-fills the client cell, so [`Self::client`] returns
    /// the injected client and never loads AWS config.
    /// Test: `super::tests::with_client_prefills_the_lazy_cell`.
    pub fn with_client(region: impl Into<String>, client: BedrockRuntimeClient) -> Self {
        Self {
            region: region.into(),
            client: OnceCell::new_with(Some(client)),
            capabilities: *capabilities(ProviderId::Bedrock),
            stream_attempt_timeout: ATTEMPT_TIMEOUT,
            profile: None,
            profile_files: None,
        }
    }

    /// The AWS region this adapter is configured for.
    ///
    /// Why: exposed for diagnostics and the region-resolution tests.
    /// What: the resolved region string.
    /// Test: `super::tests::region_resolution_*`.
    pub fn region(&self) -> &str {
        &self.region
    }

    /// Sign this adapter's calls with the AWS profile `profile`.
    ///
    /// Why (#14745): an assistant declares `[llm] aws_profile` to fix which AWS
    /// account its Bedrock calls reach, whatever `AWS_PROFILE` or ambient keys
    /// the process has.
    /// What: a non-blank `profile` (trimmed) is used by [`Self::client`] in
    /// place of the SDK default chain; `None` or blank keeps the default
    /// chain. Touches no file and no credential.
    /// Test: `super::profile_tests::a_declared_profile_picks_its_own_credentials`,
    /// `super::profile_tests::no_declared_profile_keeps_the_sdk_default_chain`.
    #[must_use]
    pub fn with_profile(mut self, profile: Option<&str>) -> Self {
        self.profile = profile
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        self
    }

    /// The declared AWS profile; `None` is the SDK default chain.
    ///
    /// Why (#14745): a caller reports or logs which profile signs its calls.
    /// Test: `super::profile_tests::a_declared_profile_picks_its_own_credentials`,
    /// `super::profile_tests::no_declared_profile_keeps_the_sdk_default_chain`.
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    /// Refuse a declared AWS profile the AWS profile files do not define.
    ///
    /// Why (#14745): an undefined profile must stop the caller at start,
    /// naming the profile, not at its first call and never by falling back.
    /// What: `Ok` with no declared profile; otherwise reads the AWS config and
    /// credentials files (no network) and returns
    /// [`InferenceError::MissingConfig`] naming the profile when it is absent
    /// or the files do not parse. [`Self::client`] runs the same check.
    /// Test: `super::profile_tests::an_undefined_declared_profile_fails_at_start_naming_it`.
    pub fn check_profile(&self) -> Result<(), InferenceError> {
        match &self.profile {
            Some(name) => profile::ensure_defined_now(name, self.profile_files.as_ref()),
            None => Ok(()),
        }
    }

    /// Read AWS profiles from `files` instead of the SDK's default files.
    #[cfg(test)]
    pub(crate) fn with_profile_files(mut self, files: profile::ProfileFiles) -> Self {
        self.profile_files = Some(files);
        self
    }

    /// Get (or lazily build) the Bedrock Converse client.
    ///
    /// Why: AWS credential/region resolution is async and must never run for an
    /// adapter that is built but never used; `OnceCell::get_or_try_init`
    /// guarantees at most one build and lets a failed attempt be retried on the
    /// next `chat` rather than poisoning the adapter. #5469: public because a
    /// consumer with its own Converse call path (trusty-review) borrows this
    /// client rather than constructing a second one.
    /// What: builds a `BedrockRuntimeClient` from [`Self::sdk_config`] on first
    /// use; an adapter built by [`Self::with_client`] returns the injected
    /// client. An undefined declared profile is an error and builds nothing.
    /// Test: `super::tests::with_client_prefills_the_lazy_cell`,
    /// `super::profile_tests::an_undefined_declared_profile_fails_at_start_naming_it`;
    /// the build path is exercised by the `#[ignore]`-gated live Converse call.
    pub async fn client(&self) -> Result<&BedrockRuntimeClient, InferenceError> {
        self.client
            .get_or_try_init(|| async {
                Ok::<_, InferenceError>(BedrockRuntimeClient::new(&self.sdk_config().await?))
            })
            .await
    }

    /// The AWS config [`Self::client`] builds its client from.
    ///
    /// What: AWS config pinned to [`Self::region`]. With no declared profile
    /// the standard credential chain supplies credentials; with one, that
    /// profile does ([`profile::configure`]).
    /// Test: `super::profile_tests::a_declared_profile_picks_its_own_credentials`,
    /// `super::profile_tests::no_declared_profile_keeps_the_sdk_default_chain`.
    pub(crate) async fn sdk_config(&self) -> Result<SdkConfig, InferenceError> {
        let loader = aws_config::defaults(BehaviorVersion::latest()).region(
            RegionProviderChain::first_try(Region::new(self.region.clone())),
        );
        // #14745: pass a declared profile to the AWS loader; #11635 cut the
        // trusty-agents builder that did, and no shared builder took it over.
        let loader = profile::configure(
            loader,
            self.profile.as_deref(),
            self.profile_files.as_ref(),
            &self.region,
        )
        .await?;
        Ok(loader.load().await)
    }

    /// One unary `Converse` call, with optional `additionalModelRequestFields`.
    ///
    /// Why (#12518): a model-specific opt-in — the `anthropic_beta` list that
    /// asks an Anthropic model for its 1M-token window — has no
    /// [`ChatRequest`] field; Converse carries it as
    /// `additionalModelRequestFields`. A per-call argument leaves the shared
    /// request type, and every existing caller, unchanged.
    /// What: the body [`InferenceAdapter::chat`] runs (it passes `None`).
    /// `fields` must be a JSON object; anything else is refused before the
    /// client is built.
    /// Test: `super::tests::request_fields_document_accepts_only_an_object`;
    /// the mount is covered by the `#[ignore]`-gated live call.
    pub async fn chat_with_fields(
        &self,
        request: &ChatRequest,
        fields: Option<&Value>,
    ) -> Result<ChatResponse, InferenceError> {
        // #5588: Converse has no schema-constrained-output parameter — refuse
        // before the client is built, never drop the schema silently.
        self.ensure_structured_output_supported(request)?;
        let fields = request_fields_document(fields)?;
        let client = self.client().await?;
        let parts = build_converse_parts(request)?;

        let mut sdk_req = client
            .converse()
            .model_id(bedrock_model_id(&request.model))
            .inference_config(parts.inference)
            .set_messages(Some(parts.messages))
            .set_additional_model_request_fields(fields);

        if !parts.system.is_empty() {
            sdk_req = sdk_req.set_system(Some(parts.system));
        }
        if let Some(tool_config) = parts.tool_config {
            sdk_req = sdk_req.tool_config(tool_config);
        }

        // #12661: sort the body's JSON keys so identical requests are byte-identical.
        let resp = sdk_req
            .customize()
            .interceptor(canonical_body::CanonicalJsonBody)
            .send()
            .await
            .map_err(|e| {
                // #10892: a typed cause, not a flattened `Provider` string.
                InferenceError::Bedrock(send_error::classify_send_error(
                    "Converse",
                    &request.model,
                    &self.region,
                    &e,
                ))
            })?;

        Ok(convert::converse_output_to_chat_response(
            &resp,
            &request.model,
        ))
    }

    /// Execute one `ConverseStream` call and yield its events incrementally
    /// (#4426).
    ///
    /// Why: without this override a `bedrock/*` turn used the trait's buffered
    /// default — the caller waited for the whole answer and then received it as
    /// a single delta, which is indistinguishable from not streaming at all.
    /// Bedrock's own streaming operation has been proven in this workspace since
    /// #3767 (`crate::chat::bedrock_impl`, live on trusty-agents' chat path);
    /// this is that capability moved onto [`InferenceAdapter`], the surface epic
    /// #4429 is converging on. Every consumer of the shared adapter — trusty-code
    /// foremost, which delegates `chat_stream` straight through — gets real token
    /// streaming with no change of its own.
    /// What: converts `request` with the SAME [`build_converse_parts`] the unary
    /// [`Self::chat_with_fields`] uses (so the two transports can never disagree about
    /// messages, sampling, or tool config), sends `ConverseStream`, and returns
    /// the SDK's event receiver wrapped as a [`ChatStream`] via
    /// [`stream::drive`]. A failed `stream=true` handshake surfaces
    /// SYNCHRONOUSLY as a typed [`InferenceError::Bedrock`] (#10892; per the trait contract, so the caller may choose
    /// to retry non-streaming); a mid-stream failure surfaces as a terminal `Err`
    /// item and never as a `Done`. Dropping the returned stream drops the
    /// receiver, cancelling the AWS request.
    /// Test: `super::tests::stream_*` drive [`stream::drive`] over a scripted
    /// event sequence; `chat_without_credentials_returns_missing_credential`
    /// covers the handshake error; `super::tests::live_bedrock_converse_stream` (`#[ignore]`)
    /// covers this method end to end against the real service.
    /// #12518: `fields` as in [`Self::chat_with_fields`]; the trait's
    /// `chat_stream` passes `None`.
    pub async fn chat_stream_with_fields(
        &self,
        request: &ChatRequest,
        fields: Option<&Value>,
    ) -> Result<ChatStream, InferenceError> {
        // #5588: same refusal as the unary path — the two transports share a body.
        self.ensure_structured_output_supported(request)?;
        let fields = request_fields_document(fields)?;
        let client = self.client().await?;
        let parts = build_converse_parts(request)?;

        let mut sdk_req = client
            .converse_stream()
            .model_id(bedrock_model_id(&request.model))
            .inference_config(parts.inference)
            .set_messages(Some(parts.messages))
            .set_additional_model_request_fields(fields);

        if !parts.system.is_empty() {
            sdk_req = sdk_req.set_system(Some(parts.system));
        }
        if let Some(tool_config) = parts.tool_config {
            sdk_req = sdk_req.tool_config(tool_config);
        }

        // #12677: bound each stream attempt inside the SigV4 window; unary is unbounded.
        let attempt_bound = stream_attempt_override(
            client.config().timeout_config(),
            self.stream_attempt_timeout,
        );
        // #12661: same canonical body as the unary path.
        let output = sdk_req
            .customize()
            .config_override(attempt_bound)
            .interceptor(canonical_body::CanonicalJsonBody)
            .send()
            .await
            .map_err(|e| {
                // #10892: a typed cause, not a flattened `Provider` string.
                InferenceError::Bedrock(send_error::classify_send_error(
                    "ConverseStream",
                    &request.model,
                    &self.region,
                    &e,
                ))
            })?;

        Ok(stream::drive(stream::SdkEventSource::new(
            output,
            &request.model,
            &self.region,
        )))
    }
}

#[async_trait]
impl InferenceAdapter for BedrockAdapter {
    /// The stable provider name (`"bedrock"`).
    fn name(&self) -> &str {
        ProviderId::Bedrock.as_str()
    }

    /// The Bedrock capability descriptor.
    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    /// Execute one Converse call and return the normalized response.
    ///
    /// Why: the one method the whole agent loop depends on; all Converse
    /// mechanics (message conversion, tool config, region/auth, SDK-error
    /// classification) live here so callers only speak [`ChatRequest`]/
    /// [`ChatResponse`].
    /// What: converts `request` via [`convert::build_converse_messages`] and
    /// [`convert::build_tool_config`], sends the Converse request (model id =
    /// [`bedrock_model_id`] applied to `request.model`, e.g.
    /// `us.anthropic.claude-sonnet-4-6` with the `bedrock/` routing prefix
    /// stripped), maps a failed send to [`InferenceError::Bedrock`] via
    /// `send_error::classify_send_error` (#10892: a typed
    /// [`crate::inference::BedrockError`] carrying the full source-chain
    /// context), and converts the response back via [`convert::converse_output_to_chat_response`] (which keeps the
    /// FULL `request.model` slug, prefix included, for telemetry readability —
    /// only the value sent to AWS is stripped).
    /// Test: `super::tests::*` cover the conversion helpers directly;
    /// `chat_without_credentials_returns_missing_credential` drives the error
    /// path; the `#[ignore]`-gated `live_bedrock_call` exercises this end-to-end.
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.chat_with_fields(request, None).await
    }

    /// Execute one `ConverseStream` call; see [`BedrockAdapter::chat_stream_with_fields`].
    ///
    /// Test: `super::tests::stream_*`; `super::tests::live_bedrock_converse_stream` (`#[ignore]`).
    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.chat_stream_with_fields(request, None).await
    }

    /// Translate a neutral [`ToolChoice`] into Converse's own tool-choice JSON
    /// shape.
    ///
    /// Why: Converse's `toolChoice` is `{"auto":{}}` / `{"any":{}}` /
    /// `{"tool":{"name":...}}` — structurally different from the OpenAI dialect
    /// the [`InferenceAdapter::map_tool_choice`] default produces.
    /// [`convert::build_tool_config`] accepts BOTH this shape and the OpenAI
    /// shape, so this mapping is what a dialect-aware caller uses.
    /// What: `None` -> `"none"` (a sentinel string; Converse has no "don't call
    /// any tool" choice, so [`convert::build_tool_config`] omits `toolConfig`
    /// entirely when it sees this). `Auto` -> `{"auto":{}}`. `Required` ->
    /// `{"any":{}}` (Converse's "must call some tool"). `Function(name)` ->
    /// `{"tool":{"name":name}}`.
    /// Test: `super::tests::map_tool_choice_*`.
    fn map_tool_choice(&self, choice: ToolChoice) -> Value {
        match choice {
            ToolChoice::None => json!("none"),
            ToolChoice::Auto => json!({"auto": {}}),
            ToolChoice::Required => json!({"any": {}}),
            ToolChoice::Function(name) => json!({"tool": {"name": name}}),
        }
    }
}

/// One [`ChatRequest`] converted into the four pieces both Converse operations
/// take (#4426).
///
/// Why: `Converse` and `ConverseStream` have DIFFERENT fluent-builder types, so
/// the request assembly cannot be shared by passing a builder around — but the
/// conversion itself must be shared, or the streaming and buffered transports
/// silently drift (a `cache_control` marker, a tool-pairing repair, or a
/// sampling knob honoured on one path and not the other is exactly the class of
/// bug that makes "streaming broke tool calls" reports). Producing the pieces
/// once and letting each caller mount them on its own builder keeps a single
/// conversion with two call sites.
/// What: `system` is Converse's system-prompt array (empty when the transcript
/// has no system content); `messages` is the alternation-safe, tool-pairing-
/// repaired conversation; `inference` carries `max_tokens`/`temperature`;
/// `tool_config` is `None` when the request declares no tools (or when the
/// tool-choice mapping says to omit it entirely).
/// Test: covered through both call sites — `super::tests::*` conversion tests
/// for the pieces and `super::tests::stream_*` for the streaming mount.
pub(crate) struct ConverseParts {
    /// Converse's top-level system-prompt blocks.
    pub(crate) system: Vec<SystemContentBlock>,
    /// The user/assistant conversation, role-merged and tool-pairing-repaired.
    pub(crate) messages: Vec<Message>,
    /// Sampling configuration (`max_tokens`, `temperature`).
    pub(crate) inference: InferenceConfiguration,
    /// Tool definitions + tool choice, when the request declares any.
    pub(crate) tool_config: Option<ToolConfiguration>,
}

/// Convert a [`ChatRequest`] into the shared Converse request pieces.
///
/// Why: see [`ConverseParts`] — this is the ONE conversion both
/// [`BedrockAdapter::chat`] and [`BedrockAdapter::chat_stream`] run, so the two
/// transports are guaranteed to send the same thing.
/// What: delegates messages/system to [`convert::build_converse_messages`] and
/// tools to [`convert::build_tool_config`] (only when `request.tools` is set),
/// and builds the [`InferenceConfiguration`] from `max_tokens`/`temperature`
/// via `set_*` so an absent knob omits the field rather than sending a default;
/// `temperature` is also omitted for a model [`accepts_temperature`] rejects.
/// Errors propagate from the converters (an unrepresentable message or an
/// invalid tool schema).
/// Test: `super::tests::*` (message/tool conversion),
/// `super::tests::stream_*`, and
/// `super::tests::build_converse_parts_omits_temperature_only_for_claude_5_5`.
pub(crate) fn build_converse_parts(request: &ChatRequest) -> Result<ConverseParts, InferenceError> {
    let (system, messages) = convert::build_converse_messages(request)?;

    // #9318: Opus 5.5 and Sonnet 5.5 reject `temperature`; omit it for them.
    let temperature = request
        .temperature
        .filter(|_| accepts_temperature(&request.model));
    let inference = InferenceConfiguration::builder()
        .set_max_tokens(request.max_tokens.map(|v| v as i32))
        .set_temperature(temperature)
        .build();

    let tool_config = match &request.tools {
        Some(tools) => convert::build_tool_config(tools, request.tool_choice.as_ref())?,
        None => None,
    };

    Ok(ConverseParts {
        system,
        messages,
        inference,
        tool_config,
    })
}

/// `fields` as the `Document` Converse's `additionalModelRequestFields` takes.
///
/// Why (#12518): Converse requires an object there; a caller's mistake must
/// fail before any AWS call, not as an opaque service error.
/// What: `None` -> `Ok(None)`; a JSON object -> its `Document`; any other
/// value -> [`InferenceError::Provider`].
/// Test: `super::tests::request_fields_document_accepts_only_an_object`.
pub(crate) fn request_fields_document(
    fields: Option<&Value>,
) -> Result<Option<aws_smithy_types::Document>, InferenceError> {
    match fields {
        None => Ok(None),
        Some(value) => convert::json_to_document(value).map(Some).ok_or_else(|| {
            InferenceError::Provider(
                "Bedrock additionalModelRequestFields must be a JSON object".into(),
            )
        }),
    }
}

/// Strip the `bedrock/` dispatch-routing prefix from a model slug, yielding the
/// bare id the Converse API's `model_id` parameter expects.
///
/// Why: `request.model` carries the FULL dispatch slug (e.g.
/// `bedrock/us.anthropic.claude-sonnet-4-6`) so provider resolution can
/// pattern-match the `bedrock/` prefix — but AWS Bedrock's Converse `model_id`
/// rejects that prefixed form outright (`ValidationException: The provided model
/// identifier is invalid`, confirmed live), while the bare id succeeds.
/// [`BedrockAdapter::chat`] calls this right before `.model_id(...)` so the value
/// sent to AWS is correct regardless of what any caller passes.
/// #4493: this was one of two hand-rolled per-provider copies of that rule
/// (Anthropic-direct had the other) while the OpenAI-dialect providers had none
/// — the reason `openai/gpt-4o-mini` reached `api.openai.com` prefixed. It now
/// delegates to the ONE shared implementation so the three cannot drift.
/// What: forwards to [`ProviderId::wire_model_id`] for [`ProviderId::Bedrock`],
/// which returns `slug` with a leading `"bedrock/"` removed, or `slug` unchanged
/// when there is no such prefix (defensive passthrough — a caller that already
/// hands over a bare id must not be mangled).
/// Test: `super::tests::bedrock_model_id_strips_prefix`,
/// `super::tests::bedrock_model_id_passthrough_without_prefix`.
pub(crate) fn bedrock_model_id(slug: &str) -> &str {
    ProviderId::Bedrock.wire_model_id(slug)
}

/// Build a Bedrock adapter for a resolved provider.
///
/// Why: the single construction path the factory funnels through. Bedrock
/// resolves with NO key (the AWS credential chain, not a [`KeyStore`] secret), so
/// unlike the keyed OpenAI-dialect factories this ignores `resolved.key()`
/// entirely.
/// What: builds a [`BedrockAdapter`] against the ambient region
/// (`TRUSTY_AWS_REGION`/`AWS_REGION`/default). Infallible — the AWS client is
/// constructed lazily on first `chat`.
/// Test: `crates/trusty-common/tests/inference_bedrock.rs`.
///
/// [`KeyStore`]: crate::credentials::KeyStore
pub fn build(resolved: &ResolvedProvider) -> Result<Box<dyn InferenceAdapter>, InferenceError> {
    debug_assert_eq!(resolved.provider(), ProviderId::Bedrock);
    Ok(Box::new(BedrockAdapter::new(None)))
}

/// Production factory: build a Bedrock adapter for a resolved provider.
///
/// Why: this is what [`register_bedrock_factory`] registers into a
/// [`Configurator`] so `build("bedrock/<slug>", &store)` yields a live Bedrock
/// adapter.
/// What: delegates to [`build`].
/// Test: `crates/trusty-common/tests/inference_bedrock.rs`.
pub fn factory(resolved: &ResolvedProvider) -> Result<Box<dyn InferenceAdapter>, InferenceError> {
    build(resolved)
}

/// Register the Bedrock adapter factory into `cfg` under [`ProviderId::Bedrock`].
///
/// Why: Bedrock is deliberately NOT part of
/// [`super::providers::register_default_factories`] (that entry point is the
/// OpenAI-dialect family). A consumer that wants Bedrock opts in with this one
/// explicit call, keeping the Anthropic-dialect wiring additive and separate
/// from the OpenAI-dialect registration seam (#2407/#2408).
/// What: registers [`factory`] under [`ProviderId::Bedrock`]; a later
/// registration for Bedrock replaces it.
/// Test: `crates/trusty-common/tests/inference_bedrock.rs::bedrock_factory_registers_and_builds`.
pub fn register_bedrock_factory(cfg: &mut Configurator) {
    cfg.register(ProviderId::Bedrock, Box::new(factory));
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "send_error_tests.rs"]
mod send_error_tests;

// #14745: a declared AWS profile reaches the client.
#[cfg(test)]
#[path = "profile_tests.rs"]
mod profile_tests;

// #12453: reasoningContent parse and replay.
#[cfg(test)]
#[path = "reasoning_tests.rs"]
mod reasoning_tests;

// #12677: per-attempt timeout and re-signed retries.
#[cfg(test)]
#[path = "attempt_timeout_tests.rs"]
mod attempt_timeout_tests;

// #12661: byte-stable request bodies across builds.
#[cfg(test)]
#[path = "canonical_body_tests.rs"]
mod canonical_body_tests;
