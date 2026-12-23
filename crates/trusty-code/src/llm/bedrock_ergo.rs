//! Request shaping for Amazon Ergo on Bedrock (#12453).
//!
//! Why: Ergo answers HTTP 400 to every `cachePoint` ("This model doesn't
//! support the cachePoint field") and to every `temperature` ("... the
//! temperature field"). A cache point inside a merged Converse user message —
//! after one of several tool results, or after a tool result followed by a
//! user message — gets a third answer, "Cache point cannot be inserted after
//! the preceding content block for this model", which AWS checks first. In
//! MB1786 every accepted Ergo call cost two rejected attempts (the cachePoint
//! and temperature retries in `super::without_rejected_field`), and slot 20
//! failed on the placement answer. Opus and Nova accept all three.
//! #12699: the Stage 1 study (#12518) found Ergo now takes one cache point
//! after the system prompt, on tool-result turns too (~1,000 requests, 0
//! errors), so that one is kept.
//! What: [`placed_for_model`] sends an Ergo request with no temperature and
//! no cache marker except the system prompt's, so the first request is the
//! accepted one; every other request passes through borrowed and unchanged.
//! Test: `bedrock::ergo_tests::*`.

use std::borrow::Cow;

use trusty_common::inference::ChatRequest;

use crate::provider::RequestOverrides;

/// Whether `model` names an Amazon Ergo model.
///
/// Why: only Ergo is seen to reject these fields, so the fix must not
/// change what any other model is sent.
/// What: strips a `bedrock/` routing prefix and an ARN's path head, then one
/// leading inference-profile region (`us.`, `eu.`, `global.`), and matches the
/// `amazon.ergo-` model family. An application-inference-profile ARN hides
/// the model and does not match; the retry in `super::without_rejected_field`
/// covers it.
/// Test: `bedrock::ergo_tests::names_ergo_matches_every_ergo_spelling_and_nothing_else`.
pub(super) fn names_ergo(model: &str) -> bool {
    let id = model.strip_prefix("bedrock/").unwrap_or(model);
    let id = id.rsplit_once('/').map_or(id, |(_, resource)| resource);
    let id = match id.split_once('.') {
        Some((region, rest)) if region != "amazon" => rest,
        _ => id,
    };
    id.starts_with("amazon.ergo-")
}

/// `request` shaped for the fields its model accepts.
///
/// What: for an Ergo model carrying a history or tool-list cache marker, or
/// a temperature, a copy with those markers and the temperature cleared; the
/// system prompt's marker is kept (#12699). Any other request is returned
/// borrowed.
/// (#12518) Under a forced cache placement the markers are kept and only the
/// temperature is cleared.
/// Test: `bedrock::ergo_tests::ergo_slot20_tool_then_user_turn_is_one_accepted_request`,
/// `bedrock::ergo_tests::ergo_sends_no_cache_point_after_parallel_tool_results`,
/// `bedrock::ergo_tests::ergo_sends_no_cache_point_after_a_single_tool_result`,
/// `bedrock::ergo_tests::opus_and_nova_keep_cache_points_and_temperature`,
/// `bedrock::ergo_tests::forced_placement_keeps_ergo_cache_markers`.
pub(super) fn placed_for_model<'a>(
    request: &'a ChatRequest,
    overrides: &RequestOverrides,
) -> Cow<'a, ChatRequest> {
    // #12453: Ergo rejects a cachePoint after a tool result and every
    // temperature (MB1786 slot 20), so send neither rather than spend two
    // rejected attempts. #12699: the system prompt's cache point is kept.
    // #12518: a forced placement is the probe, so its markers go as placed.
    let strip_cache = !overrides.cache_forced() && carries_non_system_markers(request);
    let shaped = names_ergo(&request.model) && (strip_cache || request.temperature.is_some());
    if !shaped {
        return Cow::Borrowed(request);
    }
    let mut placed = request.clone();
    if strip_cache {
        for message in placed.messages.iter_mut().filter(|m| m.role != "system") {
            message.cache_control = None;
        }
        for tool in placed.tools.iter_mut().flatten() {
            tool.function.cache_control = None;
        }
    }
    placed.temperature = None;
    Cow::Owned(placed)
}

/// Whether a history message or a tool carries a cache marker — every
/// source of a `cachePoint` except the system prompt.
pub(super) fn carries_non_system_markers(request: &ChatRequest) -> bool {
    request
        .messages
        .iter()
        .any(|m| m.role != "system" && m.cache_control.is_some())
        || request
            .tools
            .iter()
            .flatten()
            .any(|t| t.function.cache_control.is_some())
}
