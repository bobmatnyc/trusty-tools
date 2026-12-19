//! Where the agent loop puts cache markers (#12518).
//!
//! Why: the Stage 1 probe must choose the placement per run, including on a
//! pair whose table row says it does not cache (Ergo on Bedrock), while a
//! run with no override keeps today's markers.
//! What: [`placement_for`] answers the placement for a model and mode;
//! [`place`] marks a request's messages and tools for it; [`drop_unsendable`]
//! removes forced markers Bedrock would not honour.
//! Test: `agent_loop::cache_placement_tests::*`.

use trusty_common::inference::{CacheControl, ChatMessage, ToolDefinition};

use crate::mode::HarnessMode;
use crate::provider::RouteProvider::Bedrock;
use crate::provider::request_overrides::DroppedMarkers;
use crate::provider::{CachePlacement, RequestOverrides};

/// The cache placement for `model` in `mode` under `overrides`.
///
/// What: a forced placement wins in every mode, since an operator set it for
/// this run. With none, the pair table's placement
/// (`crate::provider::PairCapabilities::cache`), except in `Parity`, which gets
/// [`CachePlacement::NONE`] (the #2156 gate).
/// Test: `agent_loop::cache_placement_tests::default_placement_follows_the_pair_table`,
/// `agent_loop::cache_placement_tests::forced_placement_applies_to_every_pair_and_mode`,
/// `task::micro_tests::micro_requests_are_cached_like_daily_driver_ones`.
pub(crate) fn placement_for(
    model: &str,
    mode: HarnessMode,
    overrides: &RequestOverrides,
) -> CachePlacement {
    if let Some(forced) = overrides.cache_placement {
        return forced;
    }
    // #12699: the row's placement, so Ergo gets its one system cache point.
    if mode != HarnessMode::Parity {
        crate::provider::pair_capabilities(model).cache
    } else {
        CachePlacement::NONE
    }
}

/// Mark `messages` and `tools` for `placement`.
///
/// What: `tools` marks the last tool; `system` the system prompt; `messages`
/// the last two non-system messages; `user` the last `user`-role message.
/// Test: `agent_loop::cache_placement_tests::each_placement_marks_only_its_blocks`.
pub(crate) fn place(
    placement: CachePlacement,
    messages: &mut [ChatMessage],
    tools: Option<&mut Vec<ToolDefinition>>,
) {
    if placement.tools
        && let Some(tools) = tools
    {
        mark_cache_breakpoint_on_tools(tools);
    }
    if placement.system {
        mark_cache_breakpoint_on_system(messages);
    }
    if placement.messages {
        mark_cache_breakpoint_on_history(messages);
    }
    if placement.user
        && let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == "user")
    {
        last_user.cache_control = Some(CacheControl::ephemeral());
    }
}

/// Mark the LAST tool definition with an ephemeral prompt-cache breakpoint
/// (#2156).
///
/// Why: Anthropic caches everything up to and including a `cache_control`
/// breakpoint as one prefix; tools render first on the wire, so marking only
/// the last tool caches the entire (byte-stable) tools array as a unit —
/// matching `block/goose`'s verified OpenRouter provider.
/// What: No-op on an empty slice; otherwise sets
/// `schemas.last_mut().function.cache_control = Some(CacheControl::ephemeral())`.
/// Test: `agent_loop::tests::daily_driver_anthropic_model_marks_cache_breakpoints`.
fn mark_cache_breakpoint_on_tools(schemas: &mut [ToolDefinition]) {
    if let Some(last) = schemas.last_mut() {
        last.function.cache_control = Some(CacheControl::ephemeral());
    }
}

/// Mark the system-role message with an ephemeral prompt-cache breakpoint
/// (#2156).
///
/// Why: The system prompt is the second (and, combined with the tools
/// breakpoint, final) segment of the byte-stable prefix `build_request`
/// resends every turn; marking it caches tools+system together as OpenRouter
/// renders tools before the system message on the wire.
/// What: Finds the first `role == "system"` entry (there is always exactly
/// one, from `Transcript::seed`) and sets its `cache_control`; no-op if none
/// is found.
/// Test: `agent_loop::tests::daily_driver_anthropic_model_marks_cache_breakpoints`.
fn mark_cache_breakpoint_on_system(messages: &mut [ChatMessage]) {
    if let Some(system) = messages.iter_mut().find(|m| m.role == "system") {
        system.cache_control = Some(CacheControl::ephemeral());
    }
}

/// Mark the last two non-system messages with an ephemeral prompt-cache
/// breakpoint, rolling the cached prefix forward each turn (Bedrock
/// history-cache follow-up to #2260).
///
/// Why: The tools+system prefix `mark_cache_breakpoint_on_tools`/
/// `mark_cache_breakpoint_on_system` mark is small and static — the growing
/// transcript is the dominant token cost. A live cost-proof of #2260
/// as-merged showed cache_read staying 0 and ~452K fresh tokens/run on L1
/// because nothing ever marked the history: every turn re-sent the full
/// conversation as fresh input. Marking the LAST TWO non-system messages
/// (rather than just the last one) mirrors opencode's verified
/// `final.slice(-2)` pattern and guards against a single turn appending more
/// content blocks than Bedrock's ~20-block cache lookback window covers — if
/// only the very last message were marked and it alone exceeded that window,
/// the previous turn's cache write would fall outside it and never hit.
/// Uses breakpoint slots 3+4 of Bedrock's 4-per-request cachePoint budget
/// (slots 1+2 are tools + system).
/// Caveat: the OpenRouter/Anthropic-passthrough serializer
/// (`llm::message::ChatMessage::serialize`) drops `cache_control` when a
/// message has `content: None` (e.g. an assistant turn that is only
/// `tool_calls`). Marking the last two messages already mitigates this in
/// practice (at least one of the two usually carries text content); the
/// Bedrock Converse path (`llm::bedrock::convert`) does not go through that
/// serializer and is unaffected.
/// What: Collects the indices of all non-system messages, then sets
/// `cache_control` on the last (up to) two of them, in original order.
/// No-op when there are zero or one non-system messages (the loop still
/// marks whatever is present).
/// Test: `agent_loop::tests::daily_driver_bedrock_model_marks_cache_breakpoints`.
fn mark_cache_breakpoint_on_history(messages: &mut [ChatMessage]) {
    let idxs: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role != "system")
        .map(|(i, _)| i)
        .collect();
    for &i in idxs.iter().rev().take(2) {
        messages[i].cache_control = Some(CacheControl::ephemeral());
    }
}

/// Bedrock's limit on cache points in one request.
pub(crate) const BEDROCK_MAX_CACHE_POINTS: usize = 4;

/// Drop the forced cache markers Bedrock would not honour, and record them.
///
/// Why (#12518): the shared adapter silently skips a system or tools cache
/// point below its ~1024-token floor, and Bedrock rejects a fifth cache
/// point; either would let the probe misread a forced placement ("accepted,
/// cache read 0", or a false rejection).
/// What: only for a forced placement on a Bedrock route. A marked system
/// prompt or tool list whose estimate is under
/// `trusty_common::inference::bedrock::MIN_CACHEABLE_TOKENS` loses its marker
/// (`system (floor)` / `tools (floor)`); then, while more than
/// [`BEDROCK_MAX_CACHE_POINTS`] markers remain, the earliest marked message
/// loses its marker (`message:<role> (limit)`). Each drop is logged at warn
/// and noted in `dropped`. The floor itself is unchanged.
/// Test: `agent_loop::cache_placement_tests::forced_markers_under_the_floor_are_dropped_and_recorded`,
/// `agent_loop::cache_placement_tests::forced_markers_over_the_limit_are_capped_at_four`,
/// `agent_loop::cache_placement_tests::unforced_or_non_bedrock_requests_are_untouched`.
pub(crate) fn drop_unsendable(
    model: &str,
    overrides: &RequestOverrides,
    messages: &mut [ChatMessage],
    tools: Option<&mut Vec<ToolDefinition>>,
    dropped: &DroppedMarkers,
) {
    use trusty_common::inference::bedrock::{
        MIN_CACHEABLE_TOKENS, estimate_tokens, estimate_tools_tokens,
    };
    if !overrides.cache_forced() || crate::provider::pair::routed_provider(model) != Bedrock {
        return;
    }
    let drop = |name: String, detail: String| {
        tracing::warn!(model, marker = %name, "forced cache marker not sent: {detail}");
        dropped.note(name);
    };
    if let Some(system) = messages
        .iter_mut()
        .find(|m| m.role == "system" && m.cache_control.is_some())
    {
        let tokens = estimate_tokens(system.content.as_deref().unwrap_or_default());
        if tokens < MIN_CACHEABLE_TOKENS {
            system.cache_control = None;
            let detail = format!("~{tokens} estimated tokens, under {MIN_CACHEABLE_TOKENS}");
            drop("system (floor)".into(), detail);
        }
    }
    let mut tools_marked = false;
    if let Some(tools) = tools
        && let Some(last) = tools.last_mut()
        && last.function.cache_control.is_some()
    {
        let tokens = estimate_tools_tokens(tools);
        if tokens < MIN_CACHEABLE_TOKENS {
            if let Some(last) = tools.last_mut() {
                last.function.cache_control = None;
            }
            let detail = format!("~{tokens} estimated tokens, under {MIN_CACHEABLE_TOKENS}");
            drop("tools (floor)".into(), detail);
        } else {
            tools_marked = true;
        }
    }
    let marked = messages
        .iter()
        .filter(|m| m.cache_control.is_some())
        .count();
    let mut excess = (marked + usize::from(tools_marked)).saturating_sub(BEDROCK_MAX_CACHE_POINTS);
    for message in messages.iter_mut().filter(|m| m.role != "system") {
        if excess == 0 {
            break;
        }
        if message.cache_control.take().is_some() {
            excess -= 1;
            let detail = format!("more than {BEDROCK_MAX_CACHE_POINTS} cache points");
            drop(format!("message:{} (limit)", message.role), detail);
        }
    }
}
