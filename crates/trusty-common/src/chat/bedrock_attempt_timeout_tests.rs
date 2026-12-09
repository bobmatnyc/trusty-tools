//! Per-attempt timeout for the `chat` Bedrock client's `ConverseStream` (#12677).
//!
//! Why: #12692 bounded `inference::bedrock`'s stream attempts; this client
//! sent the same signed request with no bound, so a stalled attempt could
//! still reach Bedrock after its SigV4 signature expired.
//! What: asserts the provider carries the shared bound, and drives a stalled
//! local endpoint through re-signed retries to a clear timeout error. Fake
//! credentials only; no AWS call, and no tracing subscriber is installed, so
//! the SDK logs nothing.
//! Test: the tests below.

use std::time::Duration;

use aws_config::BehaviorVersion;
use aws_sdk_bedrockruntime::Client as BedrockClient;
use aws_sdk_bedrockruntime::config::Credentials;

use super::{BedrockProvider, DEFAULT_BEDROCK_MODEL};
use crate::ChatMessage;
use crate::bedrock_attempt::bedrock_attempt_tests::{
    GUARD, SIGNING_ATTEMPT, SIGV4_WINDOW, assert_resigned_default_attempts, proxy_env_guard,
    stalled_endpoint,
};
use crate::bedrock_attempt::{ATTEMPT_TIMEOUT, stream_attempt_override};
use crate::chat::{ChatEvent, ChatProvider};

/// A provider for `url` with fake credentials and stream bound `bound`.
///
/// The retry config is the SDK's standard default, named explicitly so an
/// `AWS_MAX_ATTEMPTS` in the environment cannot change the attempt count.
async fn provider_for(url: &str, bound: Duration) -> BedrockProvider {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .credentials_provider(Credentials::new("AKIDTEST", "secret", None, None, "test"))
        .retry_config(aws_config::retry::RetryConfig::standard())
        .endpoint_url(url)
        .load()
        .await;
    let mut provider = BedrockProvider::from_client(
        BedrockClient::new(&config),
        DEFAULT_BEDROCK_MODEL,
        "us-east-1",
    );
    provider.stream_attempt_timeout = bound;
    provider
}

/// One user message.
fn user_hi() -> Vec<ChatMessage> {
    vec![ChatMessage {
        role: "user".into(),
        content: "hi".into(),
        tool_call_id: None,
        tool_calls: None,
    }]
}

/// The provider's stream bound is the shared one, inside the SigV4 window.
///
/// Why (#12677): both Bedrock clients must apply one policy.
/// What: a provider built from a plain client carries [`ATTEMPT_TIMEOUT`],
/// below the SigV4 window, and the override it builds sets that bound.
/// Test: this test.
#[tokio::test]
async fn provider_stream_attempt_bound_is_inside_the_sigv4_window() {
    let config = aws_config::defaults(BehaviorVersion::latest())
        .region(aws_types::region::Region::new("us-east-1"))
        .no_credentials()
        .load()
        .await;
    let provider = BedrockProvider::from_client(
        BedrockClient::new(&config),
        DEFAULT_BEDROCK_MODEL,
        "us-east-1",
    );
    assert_eq!(provider.stream_attempt_timeout, ATTEMPT_TIMEOUT);
    assert!(ATTEMPT_TIMEOUT < SIGV4_WINDOW);

    let base = provider.client.config().timeout_config();
    let stream = stream_attempt_override(base, provider.stream_attempt_timeout).build();
    let attempt = stream
        .timeout_config()
        .and_then(|t| t.operation_attempt_timeout());
    assert_eq!(attempt, Some(ATTEMPT_TIMEOUT));
}

/// A stalled stream is retried with fresh signatures, then fails as a timeout.
///
/// Why (#12677): a stalled attempt must end before its signature expires,
/// be retried with a new signature, and report a timeout rather than an
/// expired signature or a credential problem.
/// What: a listener accepts and never answers. `chat_stream` must return
/// within the guard with an error naming the timeout, after exactly the
/// SDK's 3 attempts, each with its own `Authorization` header.
/// Test: this test.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // current_thread runtime; nothing it drives takes ENV_LOCK
async fn stalled_provider_stream_is_retried_with_fresh_signatures_then_times_out() {
    let _env = proxy_env_guard(); // #12965: no HTTP_PROXY export mid-dial
    let (url, heads) = stalled_endpoint().await;
    let provider = provider_for(&url, SIGNING_ATTEMPT).await;
    let (tx, _rx) = tokio::sync::mpsc::channel::<ChatEvent>(8);

    let outcome = tokio::time::timeout(GUARD, provider.chat_stream(user_hi(), vec![], tx))
        .await
        .expect("the attempt bound must end a stalled call");
    let err = outcome.expect_err("a stalled endpoint must not open a stream");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("ConverseStream timed out"),
        "a clear timeout error: {msg}"
    );
    assert!(
        !msg.contains("Ensure AWS credentials"),
        "not a credential hint: {msg}"
    );
    assert_resigned_default_attempts(&heads);
}
