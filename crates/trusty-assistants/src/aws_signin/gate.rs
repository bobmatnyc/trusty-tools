//! The inference wrapper that keeps a lapsed sign-in from reaching Bedrock
//! (Db3).
//!
//! Why: a lapsed sign-in used to surface as a generic Bedrock
//! `missing_credential` failure on every ask. It must be its own state,
//! "sign-in needed", decided before any model call, and it must never become
//! a retry loop.
//! What: [`wrap`] puts a `GatedAdapter` around an ask's adapter when the
//! process has an `[aws_signin]` section; otherwise the adapter is returned
//! unchanged. Before a request whose model routes to Bedrock it runs
//! [`SignInKeeper::ensure_fresh`]: fresh passes; sign-in needed, or a
//! keeper failure, is a `BedrockError::MissingCredential` whose text starts
//! with [`SIGN_IN_NEEDED`], which the agent loop does not retry and the ask
//! maps to `AskError::SignInNeeded` ([`is_sign_in_needed`]). A Bedrock call
//! that fails with the SDK's SSO token errors ([`is_sdk_sso_failure`]) marks
//! the token refused and the sign-in lapsed. Other models pass untouched.
//!
//! [`Scope`]: a Bedrock model outside `[aws_signin] models` is refused before
//! any call. The inference half of the isolation check
//! ([`super::isolation::check_inference`]) must pass, or every Bedrock call
//! is refused. In key mode inference signs with the key chain and never
//! waits on the sign-in: a keeper that could not be built only logs, and a
//! built one runs a background sign-in check at most once per
//! [`BACKGROUND_CHECK_SECS`], which keeps the sign-in-needed state, its one
//! notice and the expiry warning going on their own.
//! Test: `super::tests::gate_tests`, `super::tests::key_tests`.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::llm::{ChatRequest, ChatResponse, ChatStream, InferenceAdapter, InferenceError};
use trusty_common::inference::{BedrockError, ProviderCapabilities, ToolChoice};

use super::keeper::{Freshness, SignInKeeper};
use super::{SIGN_IN_NEEDED, SignInError, SignInSettings};

/// Key mode: the shortest time between two background sign-in checks.
pub const BACKGROUND_CHECK_SECS: i64 = 600;

/// What the gate admits, from `[aws_signin]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    /// Inference signs with the key chain, not the sign-in.
    pub key_mode: bool,
    /// The Bedrock model ids admitted; empty admits any.
    pub models: Vec<String>,
}

impl Scope {
    /// The scope `settings` declare.
    pub fn of(settings: &SignInSettings) -> Self {
        Self {
            key_mode: settings.key_profile.is_some(),
            models: settings.models.clone(),
        }
    }

    /// Whether `model` (with or without the `bedrock/` prefix) is admitted.
    /// Test: `super::tests::key_tests::a_model_outside_the_scope_is_refused_before_any_call`.
    pub fn admits(&self, model: &str) -> bool {
        let bare = |m: &str| m.strip_prefix("bedrock/").unwrap_or(m).to_owned();
        self.models.is_empty() || self.models.iter().any(|m| bare(m) == bare(model))
    }
}

/// What [`build_shared`] makes once per process.
struct Parts {
    /// The sign-in keeper, or why it could not be built.
    keeper: Result<Arc<SignInKeeper>, String>,
    scope: Scope,
    /// The inference half of the isolation check.
    inference: Result<(), String>,
}

type Shared = Result<Option<Parts>, String>;

/// Texts of the SDK's SSO token failures in a `MissingCredential` chain
/// (aws-config 1.8 `sso/token.rs`, `sso/cache.rs`, and the SSO portal's
/// `UnauthorizedException`).
const SDK_SSO_FAILURES: [&str; 5] = [
    "the SSO token has expired",
    "failed to load the cached SSO token",
    "SSO OIDC CreateToken",
    "cached SSO token file",
    "UnauthorizedException",
];

/// The process's keeper: built once from `[aws_signin]`; `Ok(None)` when the
/// section is absent; `Err` (the refusal text) when it is not isolated.
static SHARED: OnceLock<Shared> = OnceLock::new();

/// `inner`, gated when the process has an `[aws_signin]` section.
/// Test: `super::tests::gate_tests::with_no_settings_the_adapter_is_unchanged`.
pub fn wrap(inner: Arc<dyn InferenceAdapter>) -> Arc<dyn InferenceAdapter> {
    match SHARED.get_or_init(build_shared) {
        Ok(None) => inner,
        Ok(Some(parts)) => gated(
            inner,
            parts.keeper.clone(),
            parts.scope.clone(),
            parts.inference.clone(),
        ),
        Err(refusal) => wrap_with(inner, Err(refusal.clone())),
    }
}

/// `inner` gated by `keeper`, or refusing every Bedrock call with `keeper`'s
/// refusal text.
pub fn wrap_with(
    inner: Arc<dyn InferenceAdapter>,
    keeper: Result<Arc<SignInKeeper>, String>,
) -> Arc<dyn InferenceAdapter> {
    wrap_scoped(inner, keeper, Scope::default())
}

/// [`wrap_with`] under `scope`.
pub fn wrap_scoped(
    inner: Arc<dyn InferenceAdapter>,
    keeper: Result<Arc<SignInKeeper>, String>,
    scope: Scope,
) -> Arc<dyn InferenceAdapter> {
    gated(inner, keeper, scope, Ok(()))
}

/// Key mode: `inference` is the inference half of the isolation check and
/// `keeper` the sign-in, each with its own failure.
/// Test: `super::tests::key_tests::inference_survives_a_broken_sign_in`.
pub fn wrap_key_mode(
    inner: Arc<dyn InferenceAdapter>,
    inference: Result<(), String>,
    keeper: Result<Arc<SignInKeeper>, String>,
    models: Vec<String>,
) -> Arc<dyn InferenceAdapter> {
    let scope = Scope {
        key_mode: true,
        models,
    };
    gated(inner, keeper, scope, inference)
}

fn gated(
    inner: Arc<dyn InferenceAdapter>,
    keeper: Result<Arc<SignInKeeper>, String>,
    scope: Scope,
    inference: Result<(), String>,
) -> Arc<dyn InferenceAdapter> {
    Arc::new(GatedAdapter {
        inner,
        keeper,
        scope,
        inference,
        last_check: AtomicI64::new(i64::MIN),
    })
}

fn build_shared() -> Shared {
    let settings = match super::settings::load_for_process() {
        Ok(Some(settings)) => settings,
        Ok(None) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let scope = Scope::of(&settings);
    let keeper = super::cli::keeper_for(&settings, None).map_err(|e| e.to_string());
    let inference = super::isolation::check_inference_process(&settings)
        .map(drop)
        .map_err(|e| e.to_string());
    if scope.key_mode
        && let Err(e) = &keeper
    {
        tracing::warn!(error = %e, "AWS sign-in: not usable; key-mode inference goes on without it");
    }
    Ok(Some(Parts {
        keeper,
        scope,
        inference,
    }))
}

/// Whether `error` is a [`SIGN_IN_NEEDED`] refusal of this gate.
/// Test: `super::tests::gate_tests::a_lapsed_sign_in_refuses_before_the_model`.
pub fn is_sign_in_needed(error: &InferenceError) -> bool {
    matches!(error, InferenceError::Bedrock(BedrockError::MissingCredential(m)) if m.starts_with(SIGN_IN_NEEDED))
}

/// Whether `error` is the SDK reporting an unusable SSO token.
/// Test: `super::tests::gate_tests::sdk_sso_failures_are_told_apart`.
pub fn is_sdk_sso_failure(error: &InferenceError) -> bool {
    match error {
        InferenceError::Bedrock(BedrockError::MissingCredential(m)) => {
            !m.starts_with(SIGN_IN_NEEDED) && SDK_SSO_FAILURES.iter().any(|t| m.contains(t))
        }
        _ => false,
    }
}

fn refusal(reason: &str) -> InferenceError {
    InferenceError::from(BedrockError::MissingCredential(format!(
        "{SIGN_IN_NEEDED}: {reason}; the owner has been asked to sign in (`ta aws-sign-in status`)"
    )))
}

fn not_isolated(reason: &str) -> InferenceError {
    InferenceError::from(BedrockError::MissingCredential(format!(
        "{reason}; Bedrock is not called"
    )))
}

fn out_of_scope(model: &str) -> InferenceError {
    InferenceError::from(BedrockError::Other(format!(
        "model `{model}` is outside the assistants' inference scope (`[aws_signin] models`); \
         refused before any call"
    )))
}

fn routes_to_bedrock(model: &str) -> bool {
    trusty_code::provider::provider_for(model).name() == "bedrock"
}

/// The gated adapter; see the module doc.
struct GatedAdapter {
    inner: Arc<dyn InferenceAdapter>,
    keeper: Result<Arc<SignInKeeper>, String>,
    scope: Scope,
    inference: Result<(), String>,
    /// Key mode: unix seconds of the last background sign-in check.
    last_check: AtomicI64,
}

impl GatedAdapter {
    /// Admit a request, or refuse it before the model.
    async fn admit(&self, request: &ChatRequest) -> Result<(), InferenceError> {
        if !routes_to_bedrock(&request.model) {
            return Ok(());
        }
        if !self.scope.admits(&request.model) {
            return Err(out_of_scope(&request.model));
        }
        // Without key mode inference is the sign-in, so an isolation fault
        // is "sign-in needed", as before.
        if let Err(r) = &self.inference {
            return Err(if self.scope.key_mode {
                not_isolated(r)
            } else {
                refusal(r)
            });
        }
        if self.scope.key_mode {
            // No sign-in state reaches a key-mode call.
            if let Ok(keeper) = &self.keeper {
                self.check_sign_in_in_background(keeper);
            }
            return Ok(());
        }
        let keeper = self.keeper.as_ref().map_err(|r| refusal(r))?;
        match keeper.ensure_fresh().await {
            Ok(Freshness::Fresh { .. }) => Ok(()),
            Ok(Freshness::SignInNeeded { reason }) => Err(refusal(&reason)),
            Err(e @ SignInError::Oidc(_)) => Err(InferenceError::from(BedrockError::Transport(
                format!("AWS sign-in could not be checked: {e}"),
            ))),
            Err(e) => Err(refusal(&e.to_string())),
        }
    }

    /// Key mode: run [`SignInKeeper::ensure_fresh`] off the call path, at most
    /// once per [`BACKGROUND_CHECK_SECS`]; its result never reaches the call.
    fn check_sign_in_in_background(&self, keeper: &Arc<SignInKeeper>) {
        let now = chrono::Utc::now().timestamp();
        let last = self.last_check.load(Ordering::SeqCst);
        if last != i64::MIN && now - last < BACKGROUND_CHECK_SECS {
            return;
        }
        if self
            .last_check
            .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let keeper = Arc::clone(keeper);
        tokio::spawn(async move {
            if let Err(e) = keeper.ensure_fresh().await {
                tracing::warn!(error = %e, "AWS sign-in: the background check failed");
            }
        });
    }

    /// After a failed Bedrock call: a SDK SSO failure lapses the sign-in.
    async fn observe(&self, request: &ChatRequest, error: &InferenceError) {
        if self.scope.key_mode || !routes_to_bedrock(&request.model) || !is_sdk_sso_failure(error) {
            return;
        }
        if let Ok(keeper) = &self.keeper
            && let Err(e) = keeper
                .note_call_failure("AWS refused the cached sign-in")
                .await
        {
            tracing::warn!(error = %e, "AWS sign-in: the refused sign-in could not be recorded");
        }
    }
}

#[async_trait]
impl InferenceAdapter for GatedAdapter {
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
        self.admit(request).await?;
        let result = self.inner.chat(request).await;
        if let Err(e) = &result {
            self.observe(request, e).await;
        }
        result
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.admit(request).await?;
        let result = self.inner.chat_stream(request).await;
        if let Err(e) = &result {
            self.observe(request, e).await;
        }
        result
    }

    fn map_tool_choice(&self, choice: ToolChoice) -> Value {
        self.inner.map_tool_choice(choice)
    }

    fn supports_native_tools(&self) -> bool {
        self.inner.supports_native_tools()
    }

    fn supports_prompt_caching(&self) -> bool {
        self.inner.supports_prompt_caching()
    }

    fn supports_structured_output(&self) -> bool {
        self.inner.supports_structured_output()
    }

    fn ensure_structured_output_supported(
        &self,
        request: &ChatRequest,
    ) -> Result<(), InferenceError> {
        self.inner.ensure_structured_output_supported(request)
    }

    fn wants_detailed_usage(&self) -> bool {
        self.inner.wants_detailed_usage()
    }

    fn context_window(&self, model: &str) -> usize {
        self.inner.context_window(model)
    }
}
