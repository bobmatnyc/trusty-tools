//! The `ConverseStream` per-attempt timeout policy shared by both Bedrock
//! clients (#12677).
//!
//! Why: a stalled `ConverseStream` attempt with no timeout reached Bedrock
//! after its SigV4 signature expired and failed with a non-retryable 403. The
//! crate has two Bedrock clients behind two independent features —
//! `inference::bedrock::BedrockAdapter` (`bedrock-client`) and
//! `chat::bedrock_impl::BedrockProvider` (`bedrock`) — so the policy lives
//! here, compiled under either feature, and both clients call it.
//! What: [`ATTEMPT_TIMEOUT`], [`stream_attempt_override`] and
//! [`is_attempt_timeout`].
//! Test: `crate::inference::bedrock::attempt_timeout_tests`,
//! `crate::chat::bedrock_impl::attempt_timeout_tests`.

use std::time::Duration;

use aws_config::timeout::TimeoutConfig;
use aws_sdk_bedrockruntime::config::Builder as BedrockConfigBuilder;
use aws_sdk_bedrockruntime::error::SdkError;

/// Per-attempt bound: 60 s inside SigV4's 300 s validity window, for clock skew.
pub(crate) const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(240);

/// Per-operation config override that bounds each `ConverseStream` attempt.
///
/// Why (#12677): with no timeout set, one stalled `ConverseStream` attempt
/// reached Bedrock 598 s after it was signed, and Bedrock refused the expired
/// signature with a non-retryable 403. Unary `Converse` stays unbounded: its
/// response arrives only after the whole generation, which can outlast any
/// bound inside the SigV4 window.
/// What: an override carrying `base` with its operation-attempt timeout set
/// to `attempt_timeout` (the override replaces the client's timeout config,
/// so `base` keeps its connect timeout). Retries keep the SDK default of 3
/// attempts, and the SDK signs inside each attempt, so a retry is re-signed.
/// The bound ends when `send()` returns, which for `ConverseStream` is when
/// the response headers arrive; the event stream after that is not bounded.
/// Test: `crate::inference::bedrock::attempt_timeout_tests::only_the_stream_operation_carries_the_attempt_bound`,
/// `crate::inference::bedrock::attempt_timeout_tests::stalled_stream_is_retried_with_fresh_signatures_then_times_out`,
/// `crate::inference::bedrock::attempt_timeout_tests::stalled_stream_attempt_is_retried_and_second_attempt_streams`,
/// `crate::inference::bedrock::attempt_timeout_tests::stalled_unary_call_has_no_attempt_bound`,
/// `crate::inference::bedrock::attempt_timeout_tests::open_stream_outlives_the_attempt_bound`,
/// `crate::chat::bedrock_impl::attempt_timeout_tests::provider_stream_attempt_bound_is_inside_the_sigv4_window`,
/// `crate::chat::bedrock_impl::attempt_timeout_tests::stalled_provider_stream_is_retried_with_fresh_signatures_then_times_out`.
pub(crate) fn stream_attempt_override(
    base: Option<&TimeoutConfig>,
    attempt_timeout: Duration,
) -> BedrockConfigBuilder {
    let mut timeouts = TimeoutConfig::builder()
        .operation_attempt_timeout(attempt_timeout)
        .build();
    if let Some(base) = base {
        timeouts.take_defaults_from(base);
    }
    BedrockConfigBuilder::default().timeout_config(timeouts)
}

/// Whether a failed Bedrock call ended on a timeout.
///
/// Why (#12677): both clients must report a timed-out attempt as a timeout,
/// not as a credential or transport failure.
/// What: `true` for `SdkError::TimeoutError` and for a dispatch failure the
/// connector marks as a timeout.
/// Test: `crate::inference::bedrock::send_error_tests::send_error_timeouts_map_to_timeout`,
/// `crate::chat::bedrock_impl::attempt_timeout_tests::stalled_provider_stream_is_retried_with_fresh_signatures_then_times_out`.
pub(crate) fn is_attempt_timeout<E, R>(err: &SdkError<E, R>) -> bool {
    match err {
        SdkError::TimeoutError(_) => true,
        SdkError::DispatchFailure(d) => d.is_timeout(),
        _ => false,
    }
}

// #12677: the stalled-endpoint harness both clients' timeout tests share.
#[cfg(test)]
#[path = "bedrock_attempt_tests.rs"]
pub(crate) mod bedrock_attempt_tests;
