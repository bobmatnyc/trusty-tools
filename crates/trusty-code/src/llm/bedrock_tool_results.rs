//! Cache-point placement after parallel tool results for Amazon Ergo (#12453).
//!
//! Why: the shared adapter merges a run of `tool` messages into one Converse
//! user message and appends a `cachePoint` after each marked result. Ergo
//! answers HTTP 400 "Cache point cannot be inserted after the preceding
//! content block" when the request ends in two or more tool results that way
//! (2 of 2 captured requests); with zero or one trailing result it accepts the
//! markers (7 of 7), and Opus accepts both shapes. The rejection names no
//! field the retry in `super::without_rejected_field` drops, so the request
//! has to be shaped right before it is sent.
//! What: [`placed_for_model`] clears the cache markers on a trailing run of
//! two or more `tool` messages when [`names_ergo`] holds; every other request
//! passes through borrowed and unchanged.
//! Test: `bedrock::tool_results_tests::*`.

use std::borrow::Cow;

use trusty_common::inference::ChatRequest;

/// Whether `model` names an Amazon Ergo model.
///
/// Why: only Ergo is seen to reject this placement, so the fix must not
/// change what any other model is sent.
/// What: strips a `bedrock/` routing prefix and an ARN's path head, then one
/// leading inference-profile region (`us.`, `eu.`, `global.`), and matches the
/// `amazon.ergo-` model family. An application-inference-profile ARN hides
/// the model and does not match.
/// Test: `bedrock::tool_results_tests::ergo_sends_no_cache_point_after_parallel_tool_results`,
/// `bedrock::tool_results_tests::opus_keeps_cache_points_after_parallel_tool_results`.
fn names_ergo(model: &str) -> bool {
    let id = model.strip_prefix("bedrock/").unwrap_or(model);
    let id = id.rsplit_once('/').map_or(id, |(_, resource)| resource);
    let id = match id.split_once('.') {
        Some((region, rest)) if region != "amazon" => rest,
        _ => id,
    };
    id.starts_with("amazon.ergo-")
}

/// `request` shaped for its model's cache-point rules.
///
/// What: for an Ergo model whose messages end in two or more `tool` messages
/// carrying a cache marker, a copy with the markers on that trailing run
/// cleared; the system-prompt and tool-list markers stay. Any other request
/// is returned borrowed.
/// Test: `bedrock::tool_results_tests::ergo_sends_no_cache_point_after_parallel_tool_results`,
/// `bedrock::tool_results_tests::ergo_keeps_cache_point_after_a_single_tool_result`,
/// `bedrock::tool_results_tests::opus_keeps_cache_points_after_parallel_tool_results`.
pub(super) fn placed_for_model(request: &ChatRequest) -> Cow<'_, ChatRequest> {
    if !names_ergo(&request.model) {
        return Cow::Borrowed(request);
    }
    let run = request
        .messages
        .iter()
        .rev()
        .take_while(|m| m.role == "tool")
        .count();
    let start = request.messages.len() - run;
    let marked = request.messages[start..]
        .iter()
        .any(|m| m.cache_control.is_some());
    if run < 2 || !marked {
        return Cow::Borrowed(request);
    }
    let mut placed = request.clone();
    for message in &mut placed.messages[start..] {
        message.cache_control = None;
    }
    Cow::Owned(placed)
}
