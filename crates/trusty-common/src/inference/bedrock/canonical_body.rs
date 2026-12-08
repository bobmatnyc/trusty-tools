//! Byte-stable Bedrock request bodies: every JSON object key sorted (#12661).
//!
//! Why: a prompt cache keys on the request bytes, and Ergo's hashes the tool
//! block ahead of `system`. The SDK models tool schemas, tool-use inputs and
//! `additionalModelRequestFields` as `aws_smithy_types::Document::Object`, a
//! `HashMap` with a per-instance random hasher, and its serializer writes keys
//! in map order. Each build of the same logical request therefore sent the
//! keys in a new order, and the cache never hit. The hasher cannot be chosen,
//! so order is fixed where the bytes are final: on the serialized body.
//! What: [`CanonicalJsonBody`] is an SDK interceptor. At
//! `modify_before_retry_loop` — after serialization, before the retry
//! checkpoint and before signing — it rewrites the in-memory JSON body with
//! every object's keys in byte order and resets `Content-Length`. Scalars
//! (strings, numbers, literals) are copied verbatim from the SDK's own output,
//! so no value is re-encoded; only key order changes. A body that is not
//! in-memory JSON passes through unchanged, with a warning.
//! Test: `super::canonical_body_tests::converse_body_is_byte_identical_across_builds`,
//! `super::canonical_body_tests::converse_stream_body_is_byte_identical_across_builds`,
//! `super::canonical_body_tests::canonical_json_sorts_nested_keys_and_keeps_scalars_verbatim`,
//! `super::canonical_body_tests::non_json_body_passes_through_untouched_with_a_warning`,
//! `super::canonical_body_tests::streaming_body_passes_through_untouched_with_a_warning`.

use std::collections::BTreeMap;

use aws_sdk_bedrockruntime::config::http::HttpRequest;
use aws_sdk_bedrockruntime::config::interceptors::BeforeTransmitInterceptorContextMut;
use aws_sdk_bedrockruntime::config::{ConfigBag, Intercept, RuntimeComponents};
use aws_smithy_types::body::SdkBody;
use serde_json::value::RawValue;

/// Sorts every JSON object key in an outgoing Bedrock request body (#12661).
///
/// Why/What: see the module doc. Attached per operation in
/// `BedrockAdapter::chat_with_fields`/`chat_stream_with_fields`, so an
/// injected client (`BedrockAdapter::with_client`) gets it too.
/// Test: `super::canonical_body_tests::converse_body_is_byte_identical_across_builds`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct CanonicalJsonBody;

impl Intercept for CanonicalJsonBody {
    fn name(&self) -> &'static str {
        "CanonicalJsonBody"
    }

    fn modify_before_retry_loop(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime_components: &RuntimeComponents,
        _cfg: &mut ConfigBag,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        canonicalize_request(context.request_mut())
    }
}

/// Rewrite `request`'s body with sorted keys and reset `Content-Length`.
///
/// A body with no in-memory bytes, or one that is not JSON, is left as is
/// (headers too) and a warning is logged: the request still goes out, only
/// unsorted.
/// Test: `super::canonical_body_tests::non_json_body_passes_through_untouched_with_a_warning`,
/// `super::canonical_body_tests::streaming_body_passes_through_untouched_with_a_warning`.
pub(crate) fn canonicalize_request(
    request: &mut HttpRequest,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(bytes) = request.body().bytes() else {
        tracing::warn!("bedrock request body is not in memory; key order left as sent");
        return Ok(());
    };
    let canonical = match canonical_json(bytes) {
        Ok(canonical) => canonical,
        Err(e) => {
            tracing::warn!(error = %e, "bedrock request body is not JSON; key order left as sent");
            return Ok(());
        }
    };
    // #12661: the body length can change (key re-escaping), and both the
    // header and the SigV4 payload hash must describe the bytes sent.
    request
        .headers_mut()
        .try_insert("content-length", canonical.len().to_string())?;
    *request.body_mut() = SdkBody::from(canonical);
    Ok(())
}

/// Re-emit `bytes` as compact JSON with every object's keys sorted by byte
/// order, copying every scalar's original text verbatim.
///
/// Errors when `bytes` is not one valid JSON value. A duplicate key keeps its
/// last value; the SDK serializes from a map, so it never emits one.
/// Test: `super::canonical_body_tests::canonical_json_sorts_nested_keys_and_keeps_scalars_verbatim`.
pub(crate) fn canonical_json(bytes: &[u8]) -> Result<Vec<u8>, serde_json::Error> {
    let root: &RawValue = serde_json::from_slice(bytes)?;
    let mut out = Vec::with_capacity(bytes.len());
    write_sorted(root, &mut out)?;
    Ok(out)
}

/// Append `raw` to `out`, sorting object keys at every depth.
///
/// Depth is bounded by serde_json's own recursion limit on the parse.
fn write_sorted(raw: &RawValue, out: &mut Vec<u8>) -> Result<(), serde_json::Error> {
    let text = raw.get().trim();
    match text.as_bytes().first() {
        Some(b'{') => {
            let map: BTreeMap<String, &RawValue> = serde_json::from_str(text)?;
            out.push(b'{');
            for (i, (key, value)) in map.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, &key)?;
                out.push(b':');
                write_sorted(value, out)?;
            }
            out.push(b'}');
        }
        Some(b'[') => {
            let items: Vec<&RawValue> = serde_json::from_str(text)?;
            out.push(b'[');
            for (i, item) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_sorted(item, out)?;
            }
            out.push(b']');
        }
        _ => out.extend_from_slice(text.as_bytes()),
    }
    Ok(())
}
