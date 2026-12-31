//! One INFO line per Bedrock `send()` (#14745).
//!
//! Why: an operator must be able to tell, per call, which model, region and
//! AWS profile it used, and quote the AWS request id when asking AWS about it.
//! What: [`BedrockAdapter::finish_send`] reads the request id off the raw send
//! result, classifies a failure, and emits [`CallLog`] as one
//! `tracing::info!` event on [`TARGET`]. The line takes no request or response
//! body, so no prompt, message, system or answer text can reach it.
//! Test: `super::call_log_tests`.

use std::time::Instant;

use aws_sdk_bedrockruntime::config::http::HttpResponse;
use aws_sdk_bedrockruntime::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_bedrockruntime::operation::RequestId;

use super::arn::mask_account_ids;
use super::{BedrockAdapter, bedrock_model_id, send_error};
use crate::inference::error::{BedrockError, InferenceError};

/// The `tracing` target of the per-call line.
pub(crate) const TARGET: &str = "trusty_common::bedrock";

/// The fields of one Bedrock call's log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallLog<'a> {
    /// `Converse` or `ConverseStream`.
    pub(crate) operation: &'a str,
    /// The model or inference-profile id sent, ARN account ids masked (#9200).
    pub(crate) model_id: String,
    pub(crate) region: &'a str,
    /// The declared AWS profile name; `None` is the SDK default chain.
    pub(crate) aws_profile: Option<&'a str>,
    /// The AWS request id; `None` when AWS was not reached.
    pub(crate) request_id: Option<String>,
    /// `ok`, or the [`status_of`] kind of the failure.
    pub(crate) status: &'static str,
    pub(crate) latency_ms: u64,
}

impl CallLog<'_> {
    /// Emit the line; an absent profile or request id is logged as `-`.
    ///
    /// Values are `Display`ed, so the default formatter writes them unquoted.
    /// Test: `emit_writes_every_field`.
    pub(crate) fn emit(&self) {
        tracing::info!(
            target: TARGET,
            operation = %self.operation,
            model_id = %self.model_id,
            region = %self.region,
            aws_profile = %self.aws_profile.unwrap_or("-"),
            request_id = %self.request_id.as_deref().unwrap_or("-"),
            status = %self.status,
            latency_ms = self.latency_ms,
            "bedrock call"
        );
    }
}

/// `ok` for success, else the failure's [`BedrockError`] variant in snake case.
///
/// Test: `status_names_ok_or_the_error_kind`.
pub(crate) fn status_of(err: Option<&BedrockError>) -> &'static str {
    match err {
        None => "ok",
        Some(BedrockError::Api { .. }) => "api",
        Some(BedrockError::Transport(_)) => "transport",
        Some(BedrockError::MissingCredential(_)) => "missing_credential",
        Some(BedrockError::Timeout(_)) => "timeout",
        Some(BedrockError::Other(_)) => "other",
    }
}

/// The AWS request id of a send result: the output's on success, the error
/// response's `x-amzn-requestid` header on failure.
///
/// Test: `request_id_is_read_from_a_service_error_response`.
pub(crate) fn request_id_of<O, E>(sent: &Result<O, SdkError<E, HttpResponse>>) -> Option<String>
where
    O: RequestId,
{
    sent.request_id().map(str::to_owned)
}

impl BedrockAdapter {
    /// Log one `send()` of `operation` and map its failure to [`InferenceError`].
    ///
    /// Why (#14745): both send sites must log the same fields the same way.
    /// What: builds a [`CallLog`] from the result, the adapter's region and
    /// profile, and the time since `started`; emits it; returns the output or
    /// the error [`send_error::classify_send_error`] picks (#10892).
    /// Test: `each_send_logs_one_line_with_no_prompt_text`.
    pub(crate) fn finish_send<O, E>(
        &self,
        operation: &'static str,
        model: &str,
        started: Instant,
        sent: Result<O, SdkError<E, HttpResponse>>,
    ) -> Result<O, InferenceError>
    where
        O: RequestId,
        E: ProvideErrorMetadata + std::error::Error + 'static,
    {
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let request_id = request_id_of(&sent);
        let sent =
            sent.map_err(|e| send_error::classify_send_error(operation, model, &self.region, &e));
        CallLog {
            operation,
            model_id: mask_account_ids(bedrock_model_id(model)).into_owned(),
            region: &self.region,
            aws_profile: self.profile(),
            request_id,
            status: status_of(sent.as_ref().err()),
            latency_ms,
        }
        .emit();
        sent.map_err(InferenceError::Bedrock)
    }
}
