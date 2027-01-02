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

/// The name prefix every trusty-code mock client reports (`mock_adapter_identity!`).
const MOCK_CLIENT_PREFIX: &str = "mock-";

/// Whether `model` is a `lemonade/` model.
pub fn is_lemonade(model: &str) -> bool {
    model.starts_with(LEMONADE_PREFIX)
}

/// Whether an engine on `llm` routes `lemonade/` asks itself.
///
/// Why: `TCODE_MOCK_LLM` must still win, but a `lemonade/` ask must never
/// reach another provider, whatever the real client is named.
/// What: false only for a trusty-code mock (`mock-` name); every other
/// client, a renamed or wrapped one included, routes (fails closed).
/// Test: `super::tests::lemonade_tests::only_a_mock_is_exempt_from_the_route`,
/// `super::tests::lemonade_tests::production_routes_lemonade_unless_a_mock_is_set`.
pub(super) fn routes(llm: &dyn InferenceAdapter) -> bool {
    // #12453 M1.4: fail closed; an allow-list of one name failed open.
    !llm.name().starts_with(MOCK_CLIENT_PREFIX)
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
    for &(key, ref model) in &models {
        if model.as_deref() == Some(LEMONADE_PREFIX) {
            return Err(invalid(key, "`lemonade/` names no model id".into()));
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
        Self::build(base_url, false)
    }

    /// [`Self::new`] on a client that ignores every proxy setting.
    ///
    /// Why: #14751 — under `[ask] local_only`, `HTTP_PROXY`, `HTTPS_PROXY` or
    /// `ALL_PROXY` must not forward the loopback request off this machine.
    /// What: the inner adapter is `OpenAiCompatAdapter::new_without_proxy`.
    /// Test: `super::tests::local_only_tests::a_local_only_adapter_ignores_every_proxy`,
    /// `local_only_ask_ignores_a_dead_proxy` (`tests/local_only_proxy.rs`).
    pub fn without_proxy(base_url: &str) -> Result<Self, InferenceError> {
        Self::build(base_url, true)
    }

    /// Whether this adapter's client ignores proxy settings (#14751).
    pub fn is_proxy_free(&self) -> bool {
        self.inner.is_proxy_free()
    }

    /// The constructor behind [`Self::new`] and [`Self::without_proxy`].
    fn build(base_url: &str, proxy_free: bool) -> Result<Self, InferenceError> {
        let config = OpenAiCompatConfig {
            name: "lemonade".to_string(),
            base_url: base_url.to_string(),
            api_key: SecretString::new(LOCAL_PLACEHOLDER_KEY),
            extra_headers: Vec::new(),
            capabilities: *capabilities(ProviderId::Local),
        };
        let inner = if proxy_free {
            OpenAiCompatAdapter::new_without_proxy(config)?
        } else {
            OpenAiCompatAdapter::new(config)?
        };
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

/// `request` with `lemonade/` swapped for `local/` in its model.
///
/// What: the inner adapter carries [`ProviderId::Local`] capabilities, so it
/// strips exactly one leading `local/` or `ollama/` marker; handing it one
/// `local/` makes the server receive `<id>` unchanged, even an id that itself
/// starts with `local/` or `ollama/`.
/// Test: `super::tests::lemonade_tests::the_model_id_reaches_the_server_unchanged`.
fn wire(request: &ChatRequest) -> ChatRequest {
    let mut wire = request.clone();
    if let Some(id) = wire.model.strip_prefix(LEMONADE_PREFIX) {
        // #12453 M1.4: a bare `<id>` would lose a leading `local/`/`ollama/`.
        wire.model = format!("local/{id}");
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

/// The adapter for the `base_url` route; proxy-free when `local_only` (#14751).
/// Test: `super::tests::local_only_tests::a_local_only_adapter_ignores_every_proxy`.
pub(super) fn route_adapter(
    base_url: &str,
    local_only: bool,
) -> Result<LemonadeAdapter, InferenceError> {
    // #14751: a local-only ask never goes through a proxy.
    if local_only {
        LemonadeAdapter::without_proxy(base_url)
    } else {
        LemonadeAdapter::new(base_url)
    }
}

impl AskEngine {
    /// The adapter one ask runs on.
    ///
    /// What: a [`LemonadeAdapter`] on `limits.base_url` (set only for a
    /// `lemonade/` model) when this engine routes Lemonade itself, wrapped in
    /// the usage log when one is set; otherwise the engine's own adapter.
    /// #14751: a local-only ask always takes the `base_url` route, whatever
    /// the engine's own adapter is, and never falls back to that adapter.
    /// Test: `super::tests::lemonade_tests::two_instances_reach_their_own_servers`,
    /// `super::tests::local_only_tests::a_failed_local_runtime_fails_plainly_with_no_other_call`.
    pub(super) fn llm_for(
        &self,
        limits: &AskLimits,
    ) -> Result<Arc<dyn InferenceAdapter>, AskError> {
        let route = self.lemonade || limits.local_only;
        let Some(base_url) = limits.base_url.as_deref().filter(|_| route) else {
            if limits.local_only {
                // #14751: unreachable after `local_only::check`; refused, never routed elsewhere.
                return Err(AskError::InvalidSetting {
                    path: self.home.config_path(),
                    key: "base_url",
                    reason: "`[ask] local_only` is on and no local address is set".into(),
                });
            }
            // Db3: a Bedrock request waits on a live AWS sign-in, never a lapsed one.
            return Ok(crate::aws_signin::gate::wrap(Arc::clone(&self.llm)));
        };
        let adapter = route_adapter(base_url, limits.local_only)
            .map_err(|e| AskError::Client(e.to_string()))?;
        tracing::debug!(endpoint = adapter.endpoint(), "ask: lemonade route");
        Ok(request_usage::wrap(
            Arc::new(adapter),
            self.usage_log.clone(),
        ))
    }

    /// An engine on `llm` that routes `lemonade/` asks unless `llm` is a mock.
    /// Test: `super::tests::lemonade_tests::only_a_mock_is_exempt_from_the_route`.
    pub(super) fn with_production_client(
        home: crate::assistants::AssistantHome,
        llm: Arc<dyn InferenceAdapter>,
    ) -> Self {
        Self {
            lemonade: routes(llm.as_ref()),
            ..Self::new(home, llm)
        }
    }

    /// Route `lemonade/` asks as the production engine does (the test seam).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_lemonade_route(mut self) -> Self {
        self.lemonade = true;
        self
    }
}
