//! Rejected-field retry for the OpenAI-compatible transport, and the one log
//! line every field retry writes (#12518).
//!
//! Why: Bedrock already retried a request without a field the model rejects
//! (#12517, #12453), but silently, and the OpenRouter path had no retry at
//! all: a model behind OpenRouter that rejects `temperature` failed the run
//! before turn 1. A silent retry also hides which field a provider refused.
//! What: [`without_rejected_openai_field`] reads a 400/422 body, finds the
//! provider's reason, and returns the request without the field it names
//! (`temperature` or the cache markers). [`log_field_retry`] logs the field
//! and the reason with secrets and AWS account ids masked.
//! [`chat_retrying`]/[`chat_stream_retrying`] run the bounded retry loop.
//! Test: `client::retry_tests::*`.

use std::borrow::Cow;

use trusty_common::inference::{
    ChatRequest, ChatResponse, ChatStream, InferenceAdapter, InferenceError,
};

/// Most field retries one turn gets: one per field that can be dropped.
const MAX_FIELD_RETRIES: usize = 2;

/// Log one field retry: transport, model, field, and the masked reason.
///
/// Why: a retry that drops a field changes what the model is sent, so the
/// operator must see which field and why; the reason is provider text and
/// can quote a key or an account id.
/// What: one `warn` event; the reason passes through
/// `crate::task::redact_error` (ARN account ids, then secret-shaped words).
/// Test: `client::retry_tests::openrouter_temperature_rejection_retries_and_logs_masked_reason`.
pub(crate) fn log_field_retry(transport: &str, model: &str, field: &str, reason: &str) {
    let reason = crate::task::redact_error(reason.trim());
    tracing::warn!(
        transport,
        model,
        field,
        reason = %reason,
        "provider rejected request field `{field}`; retrying without it: {reason}"
    );
}

/// The provider's reason text inside an OpenAI-compatible error body.
///
/// What: for a JSON body, `error.message` plus OpenRouter's upstream
/// `error.metadata.raw` (itself often JSON); otherwise the body verbatim.
fn reason_text(body: &str) -> String {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return body.to_string();
    };
    let error = &json["error"];
    let mut parts: Vec<String> = Vec::new();
    if let Some(message) = error["message"].as_str() {
        parts.push(message.to_string());
    }
    if let Some(raw) = error["metadata"]["raw"].as_str() {
        parts.push(reason_text(raw));
    }
    if parts.is_empty() {
        body.to_string()
    } else {
        parts.join(": ")
    }
}

/// The request without the field an OpenAI-compatible 400/422 rejects.
///
/// Why: the provider names the field in its reason, so a retry without it
/// covers every model that rejects it, listed in the pair table or not.
/// What: only `InferenceError::Api` with status 400 or 422 counts. The
/// reason ([`reason_text`]) is read with the model id removed, so a slug
/// cannot match. `temperature` drops a set temperature; `cache_control` or
/// "cache control" drops every cache marker. Logs the retry. `None` when no
/// droppable field is named or the field is already gone.
/// Test: `client::retry_tests::openrouter_temperature_rejection_retries_and_logs_masked_reason`,
/// `client::retry_tests::unrelated_400_is_not_retried`.
pub(crate) fn without_rejected_openai_field(
    request: &ChatRequest,
    err: &InferenceError,
) -> Option<ChatRequest> {
    let InferenceError::Api {
        status: 400 | 422,
        body,
    } = err
    else {
        return None;
    };
    let reason = reason_text(body);
    let lower = reason
        .to_ascii_lowercase()
        .replace(&request.model.to_ascii_lowercase(), "");
    let carries_markers = request.messages.iter().any(|m| m.cache_control.is_some())
        || request
            .tools
            .iter()
            .flatten()
            .any(|t| t.function.cache_control.is_some());
    if (lower.contains("cache_control") || lower.contains("cache control")) && carries_markers {
        log_field_retry("openai-compat", &request.model, "cache_control", &reason);
        let mut stripped = request.clone();
        stripped
            .messages
            .iter_mut()
            .for_each(|m| m.cache_control = None);
        for tool in stripped.tools.iter_mut().flatten() {
            tool.function.cache_control = None;
        }
        return Some(stripped);
    }
    if lower.contains("temperature") && request.temperature.is_some() {
        log_field_retry("openai-compat", &request.model, "temperature", &reason);
        return Some(ChatRequest {
            temperature: None,
            ..request.clone()
        });
    }
    None
}

/// One blocking call through `adapter`, retried without each rejected field.
///
/// What: at most [`MAX_FIELD_RETRIES`] retries; any other outcome returns
/// unchanged.
/// Test: `client::retry_tests::openrouter_temperature_rejection_retries_and_logs_masked_reason`.
pub(crate) async fn chat_retrying<A: InferenceAdapter + ?Sized>(
    adapter: &A,
    request: &ChatRequest,
) -> Result<ChatResponse, InferenceError> {
    let mut current = Cow::Borrowed(request);
    for _ in 0..MAX_FIELD_RETRIES {
        match adapter.chat(&current).await {
            Err(err) => match without_rejected_openai_field(&current, &err) {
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
    adapter.chat(&current).await
}

/// One streaming handshake through `adapter`, retried like [`chat_retrying`].
///
/// What: a rejected field fails the handshake before any event, so nothing
/// has streamed when it retries.
/// Test: `client::retry_tests::stream_handshake_rejection_retries_without_temperature`.
pub(crate) async fn chat_stream_retrying<A: InferenceAdapter + ?Sized>(
    adapter: &A,
    request: &ChatRequest,
) -> Result<ChatStream, InferenceError> {
    let mut current = Cow::Borrowed(request);
    for _ in 0..MAX_FIELD_RETRIES {
        match adapter.chat_stream(&current).await {
            Err(err) => match without_rejected_openai_field(&current, &err) {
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
    adapter.chat_stream(&current).await
}
