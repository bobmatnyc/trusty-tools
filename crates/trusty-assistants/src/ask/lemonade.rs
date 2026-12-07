//! The `lemonade/` route: an ask answered by an AMD Lemonade Server
//! (#12453 M1.4).
//!
//! Why: Lemonade is an OpenAI-compatible local server, and each assistant may
//! point at its own one. The address therefore comes from the instance's
//! `[ask] base_url`, never from a process-wide variable such as `OLLAMA_HOST`,
//! and a failure must name the address tried.
//! What: [`check_base_url`] validates the key when `[ask]` is resolved;
//! [`LemonadeAdapter`] POSTs to `{base_url}/chat/completions` with the
//! `lemonade/` prefix stripped and names the address in every transport, API
//! and parse error; `AskEngine::llm_for` picks it for one ask. No API key is
//! read: the shared placeholder bearer value is sent, as for any local server.
//! Test: `super::tests::lemonade_tests` — the whole module.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use trusty_code::llm::{ChatRequest, ChatResponse, ChatStream, InferenceAdapter, InferenceError};
use trusty_common::inference::providers::local::LOCAL_PLACEHOLDER_KEY;
use trusty_common::inference::{
    OpenAiCompatAdapter, OpenAiCompatConfig, ProviderCapabilities, ProviderId, SecretString,
    capabilities,
};

use super::config::{AskLimits, AskSettings};
use super::error::AskError;
use super::{AskEngine, request_usage};

/// The model prefix that routes an ask to `[ask] base_url`.
pub const LEMONADE_PREFIX: &str = "lemonade/";

/// The name trusty-code's real routing client reports; a mock reports another.
const DISPATCHING_CLIENT: &str = "dispatching";

/// Whether `model` is a `lemonade/` model.
pub fn is_lemonade(model: &str) -> bool {
    model.starts_with(LEMONADE_PREFIX)
}

/// Whether an engine on `llm` routes `lemonade/` asks itself.
///
/// Why: `TCODE_MOCK_LLM` must still win; a mock client answers every model.
/// What: true only for trusty-code's `DispatchingLlmClient`, the client
/// `build_llm_client` returns when no mock is selected.
/// Test: `super::tests::lemonade_tests::only_the_real_client_routes_lemonade`.
pub(super) fn routes(llm: &dyn InferenceAdapter) -> bool {
    llm.name() == DISPATCHING_CLIENT
}

/// Validate `[ask] base_url` against both model keys.
///
/// Why: criterion 5 of #12453 M1.4. The address is printed in errors and
/// logs, so a user name or password in it is refused; a key that no model
/// uses is refused rather than ignored; a `lemonade/` model without it is
/// refused rather than sent to a default host.
/// What: `Ok(None)` when no model is `lemonade/` and `base_url` is unset;
/// `Ok(Some(url))` with the trailing slash removed when a `lemonade/` model
/// is set and the value is an `http`/`https` URL with a host, no userinfo,
/// no query and no fragment. Every other case is
/// [`AskError::InvalidSetting`]. No error text repeats the value.
/// Test: `super::tests::lemonade_tests::a_lemonade_model_without_base_url_is_refused`,
/// `super::tests::lemonade_tests::a_bad_base_url_is_refused_without_echoing_it`,
/// `super::tests::lemonade_tests::base_url_without_a_lemonade_model_names_both_keys`.
pub(super) fn check_base_url(
    settings: &AskSettings,
    config_path: &Path,
) -> Result<Option<String>, AskError> {
    let invalid = |key: &'static str, reason: String| AskError::InvalidSetting {
        path: config_path.to_path_buf(),
        key,
        reason,
    };
    let set = |value: &Option<String>| -> Option<String> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let models = [
        ("model", set(&settings.model)),
        ("brief_model", set(&settings.brief_model)),
    ];
    for (key, model) in &models {
        if model.as_deref() == Some(LEMONADE_PREFIX) {
            return Err(invalid(*key, "`lemonade/` names no model id".into()));
        }
    }
    let lemonade_key = models
        .iter()
        .find(|(_, model)| model.as_deref().is_some_and(is_lemonade))
        .map(|(key, _)| *key);
    let Some(raw) = set(&settings.base_url) else {
        return match lemonade_key {
            Some(key) => Err(invalid(
                "base_url",
                format!(
                    "it is missing; `[ask] {key}` is a `lemonade/` model, which has no \
                     default address"
                ),
            )),
            None => Ok(None),
        };
    };
    if lemonade_key.is_none() {
        return Err(invalid(
            "base_url",
            "it is set, but neither `[ask] model` nor `[ask] brief_model` is a \
             `lemonade/` model; it applies to `lemonade/` models only"
                .into(),
        ));
    }
    let url = reqwest::Url::parse(&raw)
        .map_err(|e| invalid("base_url", format!("it is not a URL ({e})")))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "base_url",
            "it carries a user name or password; the address is printed in errors and logs".into(),
        ));
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid(
            "base_url",
            format!("its scheme is `{}`; use http or https", url.scheme()),
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid("base_url", "it names no host".into()));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(
            "base_url",
            "it carries a query or fragment; give the API root only".into(),
        ));
    }
    Ok(Some(raw.trim_end_matches('/').to_string()))
}

/// An OpenAI-compatible adapter on one Lemonade server's API root.
///
/// Why: the address is per assistant and per ask, so it is built from the
/// resolved `[ask] base_url`, never from the environment.
/// What: wraps an [`OpenAiCompatAdapter`] whose endpoint is
/// `{base_url}/chat/completions`, with [`ProviderId::Local`]'s capabilities
/// and the placeholder bearer value. Each request has the `lemonade/` prefix
/// removed from its model; each transport, API or parse error is prefixed
/// with `Lemonade server at {base_url}`. Nothing falls back to another
/// provider.
/// Test: `super::tests::lemonade_tests::one_ask_posts_once_to_the_configured_address`,
/// `super::tests::lemonade_tests::a_closed_port_fails_naming_the_address`.
pub struct LemonadeAdapter {
    inner: OpenAiCompatAdapter,
    base_url: String,
}

impl LemonadeAdapter {
    /// An adapter on `base_url`, the API root `/chat/completions` is added to.
    pub fn new(base_url: &str) -> Result<Self, InferenceError> {
        let inner = OpenAiCompatAdapter::new(OpenAiCompatConfig {
            name: "lemonade".to_string(),
            base_url: base_url.to_string(),
            api_key: SecretString::new(LOCAL_PLACEHOLDER_KEY),
            extra_headers: Vec::new(),
            capabilities: *capabilities(ProviderId::Local),
        })?;
        Ok(Self {
            inner,
            base_url: base_url.to_string(),
        })
    }

    /// The URL each request is POSTed to.
    pub fn endpoint(&self) -> &str {
        self.inner.endpoint()
    }

    /// `error` with the address prefixed to its text; its variant is kept.
    fn named(&self, error: InferenceError) -> InferenceError {
        let at = format!("Lemonade server at {}", self.base_url);
        match error {
            InferenceError::Transport(cause) => {
                InferenceError::Transport(format!("{at} did not answer: {cause}"))
            }
            InferenceError::Api { status, body } => InferenceError::Api {
                status,
                body: format!("{at}: {body}"),
            },
            InferenceError::Deserialise { message, body } => InferenceError::Deserialise {
                message: format!("{at}: {message}"),
                body,
            },
            other => other,
        }
    }
}

/// `request` with the `lemonade/` prefix removed from its model.
fn wire(request: &ChatRequest) -> ChatRequest {
    let mut wire = request.clone();
    if let Some(id) = wire.model.strip_prefix(LEMONADE_PREFIX) {
        wire.model = id.to_string();
    }
    wire
}

#[async_trait]
impl InferenceAdapter for LemonadeAdapter {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        self.inner.capabilities()
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.inner
            .chat(&wire(request))
            .await
            .map_err(|e| self.named(e))
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.inner
            .chat_stream(&wire(request))
            .await
            .map_err(|e| self.named(e))
    }
}

impl AskEngine {
    /// The adapter one ask runs on.
    ///
    /// What: a [`LemonadeAdapter`] on `limits.base_url` (set only for a
    /// `lemonade/` model) when this engine routes Lemonade itself, wrapped in
    /// the usage log when one is set; otherwise the engine's own adapter.
    /// Test: `super::tests::lemonade_tests::two_instances_reach_their_own_servers`.
    pub(super) fn llm_for(
        &self,
        limits: &AskLimits,
    ) -> Result<Arc<dyn InferenceAdapter>, AskError> {
        let Some(base_url) = limits.base_url.as_deref().filter(|_| self.lemonade) else {
            return Ok(Arc::clone(&self.llm));
        };
        let adapter =
            LemonadeAdapter::new(base_url).map_err(|e| AskError::Client(e.to_string()))?;
        tracing::debug!(endpoint = adapter.endpoint(), "ask: lemonade route");
        Ok(request_usage::wrap(
            Arc::new(adapter),
            self.usage_log.clone(),
        ))
    }

    /// Route `lemonade/` asks as the production engine does (the test seam).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_lemonade_route(mut self) -> Self {
        self.lemonade = true;
        self
    }
}
