//! #12518: where the agent loop puts cache markers for Ergo and Opus on
//! Bedrock, with and without a forced placement.
//!
//! Test: this module.

use trusty_common::inference::{ChatMessage, FunctionDefinition, ToolDefinition};

use super::cache_placement::{BEDROCK_MAX_CACHE_POINTS, drop_unsendable, place, placement_for};
use crate::mode::HarnessMode;
use crate::provider::request_overrides::DroppedMarkers;
use crate::provider::{CachePlacement, RequestOverrides};

const ERGO: &str = "bedrock/us.amazon.ergo-1.0";
const OPUS: &str = "bedrock/us.anthropic.claude-opus-5-5";

/// Overrides forcing `placement`.
fn forced(placement: &str) -> RequestOverrides {
    RequestOverrides {
        cache_placement: Some(placement.parse().expect("a known placement")),
        ..RequestOverrides::default()
    }
}

/// A turn's transcript (system, task, assistant tool call, tool result) and
/// two tools, marked for `placement`. Returns which of the four messages,
/// then which of the two tools, carry a marker.
fn marked(placement: CachePlacement) -> Vec<bool> {
    let mut messages = vec![
        ChatMessage::system("You are the PM."),
        ChatMessage::user("do the thing"),
        ChatMessage::assistant("calling bash"),
        ChatMessage::tool_result("call_1", "bash", "ok"),
    ];
    let tool = |name: &str| {
        ToolDefinition::function(FunctionDefinition {
            name: name.into(),
            description: None,
            parameters: None,
            cache_control: None,
        })
    };
    let mut tools = vec![tool("read"), tool("bash")];
    place(placement, &mut messages, Some(&mut tools));
    messages
        .iter()
        .map(|m| m.cache_control.is_some())
        .chain(tools.iter().map(|t| t.function.cache_control.is_some()))
        .collect()
}

/// Why (#12518): with no override, today's placement must not change: Opus
/// caches system, tools and history; Ergo the system prompt only (#12699);
/// Parity never caches.
/// What: `placement_for` under default overrides for each pair and mode.
/// Test: this test.
#[test]
fn default_placement_follows_the_pair_table() {
    let unset = RequestOverrides::default();
    assert_eq!(
        placement_for(OPUS, HarnessMode::DailyDriver, &unset),
        CachePlacement::DEFAULT_ON
    );
    assert_eq!(
        placement_for(ERGO, HarnessMode::DailyDriver, &unset),
        CachePlacement::SYSTEM
    );
    assert_eq!(
        placement_for(ERGO, HarnessMode::Parity, &unset),
        CachePlacement::NONE
    );
    assert_eq!(
        placement_for(OPUS, HarnessMode::Parity, &unset),
        CachePlacement::NONE
    );
    assert_eq!(
        marked(CachePlacement::DEFAULT_ON),
        vec![true, false, true, true, false, true]
    );
}

/// Why (#12518): the probe forces a placement on Ergo, whose table row says
/// it does not cache, and `none` must turn Opus caching off.
/// What: a forced placement is returned for both pairs in both modes.
/// Test: this test.
#[test]
fn forced_placement_applies_to_every_pair_and_mode() {
    for model in [ERGO, OPUS] {
        for mode in [HarnessMode::DailyDriver, HarnessMode::Parity] {
            assert_eq!(
                placement_for(model, mode, &forced("system")),
                CachePlacement {
                    system: true,
                    ..CachePlacement::NONE
                },
                "{model} in {mode:?}"
            );
        }
    }
    assert_eq!(
        placement_for(OPUS, HarnessMode::DailyDriver, &forced("none")),
        CachePlacement::NONE
    );
}

/// Why (#12518): each placement must put markers where it says and nowhere
/// else, for Ergo and Opus alike.
/// What: for each spelling, the forced placement for each model marks the
/// expected messages (system, task, assistant, tool result) and tools.
/// Test: this test.
#[test]
fn each_placement_marks_only_its_blocks() {
    let cases: [(&str, [bool; 6]); 7] = [
        ("none", [false, false, false, false, false, false]),
        ("system", [true, false, false, false, false, false]),
        ("tools", [false, false, false, false, false, true]),
        ("messages", [false, false, true, true, false, false]),
        ("user", [false, true, false, false, false, false]),
        ("system,tools", [true, false, false, false, false, true]),
        ("all", [true, false, true, true, false, true]),
    ];
    for model in [ERGO, OPUS] {
        for (spelling, expected) in cases {
            let placement = placement_for(model, HarnessMode::DailyDriver, &forced(spelling));
            assert_eq!(marked(placement), expected, "{model} with `{spelling}`");
        }
    }
}

// ── #12518: forced markers Bedrock would not honour ─────────────────────────

/// A transcript (system, task, assistant, tool result) and two tools whose
/// system prompt and tool description are `system_chars` and `tool_chars`
/// long, marked for `placement` and then passed through `drop_unsendable`.
/// Returns the marker vector (as `marked`) and the dropped notes.
fn sent(
    model: &str,
    overrides: &RequestOverrides,
    placement: CachePlacement,
    system_chars: usize,
    tool_chars: usize,
) -> (Vec<bool>, Vec<String>) {
    let mut messages = vec![
        ChatMessage::system("s".repeat(system_chars)),
        ChatMessage::user("do the thing"),
        ChatMessage::assistant("calling bash"),
        ChatMessage::tool_result("call_1", "bash", "ok"),
    ];
    let mut tools = vec![ToolDefinition::function(FunctionDefinition {
        name: "bash".into(),
        description: Some("t".repeat(tool_chars)),
        parameters: None,
        cache_control: None,
    })];
    place(placement, &mut messages, Some(&mut tools));
    let dropped = DroppedMarkers::default();
    drop_unsendable(model, overrides, &mut messages, Some(&mut tools), &dropped);
    let markers = messages
        .iter()
        .map(|m| m.cache_control.is_some())
        .chain(tools.iter().map(|t| t.function.cache_control.is_some()))
        .collect();
    (markers, dropped.list())
}

/// Characters comfortably over the ~1024-token (chars/4) floor.
const LARGE: usize = 8_000;

/// Why (#12518): the shared adapter skips a system or tools cache point under
/// its ~1024-token floor; a forced one must be reported, not lost silently.
/// What: on Opus and Ergo, a forced `system,tools` placement with a small
/// prompt and tool list drops both markers and records both; large ones
/// keep both and record nothing.
/// Test: this test.
#[test]
fn forced_markers_under_the_floor_are_dropped_and_recorded() {
    let overrides = forced("system,tools");
    let placement = overrides.cache_placement.expect("forced");
    for model in [OPUS, ERGO] {
        let (markers, dropped) = sent(model, &overrides, placement, 40, 40);
        assert_eq!(markers, vec![false; 5], "{model}");
        assert_eq!(dropped, vec!["system (floor)", "tools (floor)"], "{model}");

        let (markers, dropped) = sent(model, &overrides, placement, LARGE, LARGE);
        assert_eq!(markers, vec![true, false, false, false, true], "{model}");
        assert!(dropped.is_empty(), "{model}: {dropped:?}");
    }
}

/// Why (#12518): Bedrock rejects a fifth cache point; a forced list that
/// yields five must not read as a rejected placement.
/// What: `all+user` with a large prompt and tools yields five markers; the
/// earliest marked message (the task) loses its marker, four remain, and
/// the drop is recorded.
/// Test: this test.
#[test]
fn forced_markers_over_the_limit_are_capped_at_four() {
    let overrides = forced("all+user");
    let placement = overrides.cache_placement.expect("forced");
    let (markers, dropped) = sent(OPUS, &overrides, placement, LARGE, LARGE);
    assert_eq!(markers, vec![true, false, true, true, true]);
    assert_eq!(
        markers.iter().filter(|m| **m).count(),
        BEDROCK_MAX_CACHE_POINTS
    );
    assert_eq!(dropped, vec!["message:user (limit)"]);
}

/// Why (#12518): with no forced placement, or off Bedrock, nothing changes.
/// What: Opus's default placement with a small prompt keeps its markers
/// (the adapter's floor applies as before), and a forced placement on an
/// OpenRouter slug is untouched.
/// Test: this test.
#[test]
fn unforced_or_non_bedrock_requests_are_untouched() {
    let unset = RequestOverrides::default();
    let (markers, dropped) = sent(OPUS, &unset, CachePlacement::DEFAULT_ON, 40, 40);
    assert_eq!(markers, vec![true, false, true, true, true]);
    assert!(dropped.is_empty());

    let overrides = forced("system,tools");
    let placement = overrides.cache_placement.expect("forced");
    let (markers, dropped) = sent("anthropic/claude-opus-4", &overrides, placement, 40, 40);
    assert_eq!(markers, vec![true, false, false, false, true]);
    assert!(dropped.is_empty());
}
