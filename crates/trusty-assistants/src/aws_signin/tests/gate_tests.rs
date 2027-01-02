//! The inference gate: "sign-in needed" before any model call, SDK SSO
//! failures told apart, and recovery (Db3).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use chrono::Duration;
use trusty_code::agent_loop::AgentLoopError;
use trusty_code::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use trusty_common::inference::{BedrockError, ProviderCapabilities, ProviderId, capabilities};

use super::{Fixture, grant, t0, token};
use crate::ask::AskError;
use crate::aws_signin::board::{BoardStore, PendingFlow};
use crate::aws_signin::channel::FlowOutcome;
use crate::aws_signin::gate::{is_sdk_sso_failure, is_sign_in_needed, wrap, wrap_with};
use crate::aws_signin::settings::{SelfStart, SignInSettings};

const BEDROCK_MODEL: &str = "bedrock/us.anthropic.claude-sonnet-4-6";
const SSO_EXPIRED: &str = "Converse call failed (model=m, region=r): dispatch failure: \
    the SSO token has expired and cannot be refreshed";

/// Counts calls; answers with `error` when set, else with no choices.
pub(crate) struct Inner {
    calls: AtomicU32,
    error: Option<InferenceError>,
}

impl Inner {
    pub(crate) fn ok() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicU32::new(0),
            error: None,
        })
    }

    fn failing(error: InferenceError) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicU32::new(0),
            error: Some(error),
        })
    }

    pub(crate) fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl InferenceAdapter for Inner {
    fn name(&self) -> &str {
        "inner"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenRouter)
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.error {
            Some(InferenceError::Bedrock(e)) => Err(InferenceError::Bedrock(e.clone())),
            Some(_) => Err(InferenceError::Provider("inner".into())),
            None => serde_json::from_value(serde_json::json!({"id": "r", "choices": []}))
                .map_err(|e| InferenceError::Provider(e.to_string())),
        }
    }
}

pub(crate) fn request(model: &str) -> ChatRequest {
    ChatRequest::new(model, Vec::new())
}

#[test]
fn with_no_settings_the_adapter_is_unchanged() {
    // The crate's test HOME has no `[aws_signin]` section.
    let inner: Arc<dyn InferenceAdapter> = Inner::ok();
    let wrapped = wrap(Arc::clone(&inner));
    assert!(Arc::ptr_eq(&inner, &wrapped));
}

#[tokio::test]
async fn a_lapsed_sign_in_refuses_before_the_model() {
    let fx = Fixture::new(SelfStart::Off);
    let inner = Inner::ok();
    let gated = wrap_with(inner.clone(), Ok(fx.keeper()));

    let err = gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect_err("no sign-in is cached");

    assert!(is_sign_in_needed(&err), "{err}");
    assert!(!err.is_retryable(), "the loop must not retry it");
    assert_eq!(inner.calls(), 0, "no model call");
    let ask = AskError::from(AgentLoopError::Llm(err));
    assert!(matches!(ask, AskError::SignInNeeded(_)), "{ask:?}");
}

#[tokio::test]
async fn a_non_bedrock_model_passes_untouched() {
    let fx = Fixture::new(SelfStart::Off);
    let inner = Inner::ok();
    let gated = wrap_with(inner.clone(), Ok(fx.keeper()));

    gated
        .chat(&request("anthropic/claude-sonnet-4-6"))
        .await
        .expect("not a Bedrock call");

    assert_eq!(inner.calls(), 1);
}

#[tokio::test]
async fn an_unisolated_process_refuses_every_bedrock_call() {
    let inner = Inner::ok();
    let gated = wrap_with(
        inner.clone(),
        Err("AWS sign-in isolation refused: test".into()),
    );

    let err = gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect_err("refused");

    assert!(is_sign_in_needed(&err), "{err}");
    assert_eq!(inner.calls(), 0);
}

#[test]
fn sdk_sso_failures_are_told_apart() {
    let sso = InferenceError::from(BedrockError::MissingCredential(SSO_EXPIRED.into()));
    let generic = InferenceError::from(BedrockError::MissingCredential(
        "Converse call failed: no providers in chain provided credentials".into(),
    ));
    let throttle = InferenceError::from(BedrockError::Api {
        status: 429,
        code: Some("ThrottlingException".into()),
        message: "the SSO token has expired".into(),
    });
    assert!(is_sdk_sso_failure(&sso));
    assert!(!is_sdk_sso_failure(&generic));
    assert!(!is_sdk_sso_failure(&throttle));
    assert!(
        !is_sign_in_needed(&sso),
        "an SDK failure is not the gate's refusal"
    );
}

#[tokio::test]
async fn an_sdk_sso_failure_lapses_once() {
    let fx = Fixture::new(SelfStart::Notify);
    fx.seed(&token(t0() + Duration::hours(1), false));
    let inner = Inner::failing(InferenceError::from(BedrockError::MissingCredential(
        SSO_EXPIRED.into(),
    )));
    let gated = wrap_with(inner.clone(), Ok(fx.keeper()));

    let first = gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect_err("AWS refused it");
    let second = gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect_err("now refused here");

    assert!(is_sdk_sso_failure(&first), "{first}");
    assert!(is_sign_in_needed(&second), "{second}");
    assert_eq!(inner.calls(), 1, "the second ask made no model call");
    assert_eq!(fx.channel.kinds(), vec!["sign_in_needed"]);
}

#[tokio::test]
async fn a_new_sign_in_lets_calls_pass_again() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc
        .script_polls(vec![Ok(grant("new-access", Some("new-refresh")))]);
    let keeper = fx.keeper();
    let inner = Inner::ok();
    let gated = wrap_with(inner.clone(), Ok(Arc::clone(&keeper)));

    let refused = gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect_err("lapsed");
    assert!(is_sign_in_needed(&refused), "{refused}");
    let outcome = keeper.take_flow().expect("a flow").await.expect("task");
    assert_eq!(outcome.expect("the flow"), FlowOutcome::SignedIn);

    gated
        .chat(&request(BEDROCK_MODEL))
        .await
        .expect("signed in again");
    assert_eq!(inner.calls(), 1);
}

#[tokio::test]
async fn status_text_names_no_secret() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    let mut seeded = token(t0() + Duration::hours(1), true);
    seeded.access_token = "SECRET-ACCESS".into();
    seeded.refresh_token = Some("SECRET-REFRESH".into());
    seeded.client_secret = Some("SECRET-CLIENT".into());
    fx.seed(&seeded);
    let keeper = fx.keeper();
    keeper.ensure_fresh().await.expect("fresh");
    let text = crate::aws_signin::cli::status_text(&keeper, &status_settings()).expect("status");

    assert!(text.contains("state: signed in"), "{text}");
    assert!(text.contains("self_start: StartDeviceCode"), "{text}");
    assert!(!text.contains("SECRET"), "{text}");
    assert!(!text.contains("portal.example.invalid"), "{text}");
}

fn status_settings() -> SignInSettings {
    SignInSettings {
        config_file: "/isolated/config".into(),
        credentials_file: "/isolated/credentials".into(),
        profile: "assistants".into(),
        session_hours: 168,
        self_start: SelfStart::StartDeviceCode,
        key_profile: None,
        role_name: None,
        sso_profile: None,
        models: Vec::new(),
    }
}

/// #14805: "signed in" needs a valid, unexpired cached token; a pending
/// code shows only while its flow's process is alive and its code unexpired.
#[tokio::test]
async fn status_needs_a_valid_token_and_a_live_flow() {
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    let keeper = fx.keeper();
    let status =
        || crate::aws_signin::cli::status_text(&keeper, &status_settings()).expect("status");

    // A fresh board is not lapsed, but nothing is cached.
    assert!(status().contains("state: sign-in needed"), "{}", status());
    fx.seed(&token(t0() - Duration::minutes(1), true));
    assert!(
        status().contains("state: sign-in needed"),
        "expired: {}",
        status()
    );
    fx.seed(&token(t0() + Duration::hours(1), true));
    assert!(status().contains("state: signed in"), "{}", status());

    let flow = |pid: u32| PendingFlow {
        pid,
        lapse: 1,
        user_code: Some("WXYZ-1234".into()),
        verification_uri: Some("https://device.example.invalid".into()),
        expires_at: t0() + Duration::minutes(10),
    };
    let board = BoardStore::in_dir(&fx.board_dir);
    board
        .update(|b| b.flow = Some(flow(u32::MAX)))
        .expect("a dead flow");
    assert!(!status().contains("pending:"), "dead flow: {}", status());
    board
        .update(|b| b.flow = Some(flow(std::process::id())))
        .expect("a live flow");
    assert!(status().contains("approve code WXYZ-1234"), "{}", status());
    fx.clock.advance(11 * 60);
    assert!(!status().contains("pending:"), "expired code: {}", status());
}

/// #15016: a token cache file that exists but cannot be read (unparsable,
/// or mode 000) makes `status` an error naming the file, never `signed in`.
#[test]
fn status_with_an_unreadable_token_is_an_error_not_signed_in() {
    use std::os::unix::fs::PermissionsExt as _;

    let fx = Fixture::new(SelfStart::StartDeviceCode);
    let keeper = fx.keeper();
    let status = || crate::aws_signin::cli::status_text(&keeper, &status_settings());
    let file = fx.cache_file.display().to_string();

    std::fs::write(&fx.cache_file, "not a token").expect("write");
    std::fs::set_permissions(&fx.cache_file, std::fs::Permissions::from_mode(0o600))
        .expect("chmod");
    let err = status().expect_err("an unparsable token is not signed in");
    assert!(
        matches!(err, crate::aws_signin::SignInError::Cache { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains(&file), "{err}");

    if unsafe { libc::geteuid() } == 0 {
        return; // root ignores the mode the rest relies on
    }
    fx.seed(&token(t0() + Duration::hours(1), true));
    assert!(status().expect("status").contains("state: signed in"));
    std::fs::set_permissions(&fx.cache_file, std::fs::Permissions::from_mode(0o000))
        .expect("chmod");
    let err = status().expect_err("an unreadable token is not signed in");
    std::fs::set_permissions(&fx.cache_file, std::fs::Permissions::from_mode(0o600))
        .expect("chmod");
    assert!(
        matches!(
            &err,
            crate::aws_signin::SignInError::Io { source, .. }
                if source.kind() == std::io::ErrorKind::PermissionDenied
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains(&file), "{err}");
}
