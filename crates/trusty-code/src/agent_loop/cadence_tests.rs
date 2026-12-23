//! Unit tests for the #2346 cadence compressor. Split out of `cadence.rs`
//! per the crate's `_tests.rs` sibling-file convention (see
//! `transcript_tests.rs` precedent) to keep the production file under the
//! 500-SLOC cap.

use super::super::CompactionConfig;
use super::*;
use crate::agent_loop::with_cadence_env;
use crate::llm::{ChatMessage, FunctionCall, ToolCall};
use crate::tools::{RECALL_SESSION_TOOL_NAME, RecallSessionTool, ToolRegistry, WriteFileTool};
use std::sync::Arc;

fn project_with_settings(json: Option<&str>) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    if let Some(json) = json {
        let dir = tmp.path().join(".claude");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("settings.json"), json).expect("write settings.json");
    }
    tmp
}

/// Append one turn (an assistant tool-call + its tool result) whose
/// estimated token size is `~token_size` (via `estimate_tokens`'s chars/4
/// heuristic applied to the tool-call argument body — mirrors #2261's
/// tool-call-argument accounting).
fn push_sized_turn(t: &mut Transcript, idx: usize, token_size: usize) {
    let arguments = format!(r#"{{"content":"{}"}}"#, "x".repeat(token_size * 4));
    t.push_assistant(
        None,
        &[ToolCall {
            id: format!("call_{idx}"),
            kind: "function".into(),
            function: FunctionCall {
                name: "write_file".into(),
                arguments,
            },
        }],
    );
    t.push_tool_result(&format!("call_{idx}"), "write_file", "ok");
}

#[test]
fn default_is_sane() {
    let cfg = CadenceConfig::default();
    assert_eq!(cfg.cadence_turns, DEFAULT_CADENCE_TURNS);
    assert_eq!(
        cfg.max_overhead_fraction_pct,
        DEFAULT_MAX_OVERHEAD_FRACTION_PCT
    );
}

/// The epic's stated arithmetic: a 200K window at 40% overhead -> an 80K cap.
#[test]
fn overhead_cap_matches_epic_arithmetic() {
    let cfg = CadenceConfig::default();
    assert_eq!(cfg.overhead_cap_tokens(200_000), 80_000);
}

#[test]
fn read_settings_json_cadence_missing_file_is_not_an_error() {
    let project = project_with_settings(None);
    assert_eq!(read_settings_json_cadence(project.path()), None);
}

/// A `.trusty-code`-only project's cadence override is honoured (#5426).
///
/// Why: code-critic HIGH on PR #6980 — this reader still joined
/// `.claude/settings.json` while its sibling reader of the SAME file
/// (`mode::read_settings_json_mode`) had moved to the resolver, so a project
/// with no `.claude/` kept its mode override and silently lost its cadence
/// override. On the reviewed head this returns `None` and the assertion below
/// fails on the default `cadence_turns`.
/// What: writes only `.trusty-code/settings.json` and asserts both keys apply,
/// then adds a conflicting `.claude/settings.json` and asserts the native file
/// still wins.
/// Test: this function IS the test.
#[tokio::test]
async fn trusty_code_settings_json_sets_cadence_without_a_claude_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let native = tmp.path().join(".trusty-code");
    std::fs::create_dir_all(&native).expect("mkdir");
    std::fs::write(
        native.join("settings.json"),
        r#"{"code_harness": {"cadence_turns": 3, "max_overhead_fraction_pct": 25}}"#,
    )
    .expect("write settings.json");
    assert!(!tmp.path().join(".claude").exists());

    with_cadence_env(None, None, || {
        let cfg = resolve_cadence_config(tmp.path());
        assert_eq!(cfg.cadence_turns, 3);
        assert_eq!(cfg.max_overhead_fraction_pct, 25);
    })
    .await;

    let compat = tmp.path().join(".claude");
    std::fs::create_dir_all(&compat).expect("mkdir");
    std::fs::write(
        compat.join("settings.json"),
        r#"{"code_harness": {"cadence_turns": 9, "max_overhead_fraction_pct": 90}}"#,
    )
    .expect("write settings.json");

    with_cadence_env(None, None, || {
        let cfg = resolve_cadence_config(tmp.path());
        assert_eq!(cfg.cadence_turns, 3, ".trusty-code/settings.json must win");
        assert_eq!(cfg.max_overhead_fraction_pct, 25);
    })
    .await;
}

#[tokio::test]
async fn resolve_cadence_config_settings_json_override() {
    let project = project_with_settings(Some(
        r#"{"code_harness": {"cadence_turns": 3, "max_overhead_fraction_pct": 25}}"#,
    ));
    with_cadence_env(None, None, || {
        let cfg = resolve_cadence_config(project.path());
        assert_eq!(cfg.cadence_turns, 3);
        assert_eq!(cfg.max_overhead_fraction_pct, 25);
    })
    .await;
}

#[tokio::test]
async fn resolve_cadence_config_env_wins_over_settings_json() {
    let project = project_with_settings(Some(
        r#"{"code_harness": {"cadence_turns": 3, "max_overhead_fraction_pct": 25}}"#,
    ));
    with_cadence_env(Some("5"), Some("50"), || {
        let cfg = resolve_cadence_config(project.path());
        assert_eq!(cfg.cadence_turns, 5);
        assert_eq!(cfg.max_overhead_fraction_pct, 50);
    })
    .await;
}

/// #2350 acceptance criterion: a `.claude/settings.json` `code_harness.*`
/// override changes cadence BEHAVIOUR end-to-end, not just the resolved
/// config VALUE — extends `resolve_cadence_config_settings_json_override`
/// (which only asserts the resolved struct's fields) and
/// `task::executor::tests::settings_json_cadence_turns_override_reaches_resolver`
/// (which proves the resolver reads the same `TaskRunParams.project` path a
/// real `task.run` uses) one step further by actually driving
/// `maybe_cadence_compress` with the resolved config and observing a
/// DIFFERENT fire schedule than the built-in default would have produced.
///
/// Why: #2346 wired the settings.json -> `CadenceConfig` precedence chain;
/// this ticket (#2350) is what plugs that resolved config into the session
/// path's actual turn-boundary behaviour. Proving only that the config VALUE
/// changes would miss a wiring bug where the resolved config is computed but
/// never actually passed to `maybe_cadence_compress`.
/// What: A project's `.claude/settings.json` sets `cadence_turns: 3`. Feed
/// `resolve_cadence_config(project.path())`'s result into
/// `maybe_cadence_compress` across 4 turns: with the override, cadence must
/// have fired once (at turn 3) by turn 4. A second transcript run with the
/// BUILT-IN DEFAULT (`cadence_turns: 8`) over the same 4 turns must NOT have
/// fired at all — proving the settings.json override is what changed the
/// observed behaviour, not some incidental default.
/// Test: this test.
///
/// Hermeticity: `resolve_cadence_config` reads the process-global
/// `TCODE_CADENCE_TURNS` / `TCODE_CADENCE_MAX_OVERHEAD_FRACTION_PCT` env vars,
/// which the sibling `resolve_cadence_config_env_wins_over_settings_json` test
/// sets to `"5"`/`"50"` while it runs. This test therefore resolves under
/// `with_cadence_env(None, None, …)` — holding `CADENCE_ENV_LOCK` and forcing
/// the env vars unset — so a concurrent env-setting test cannot bleed its
/// `TCODE_CADENCE_TURNS=5` into this resolver and make the `== 3` assertion
/// observe `5` (the pre-existing flake this guards against).
#[tokio::test]
async fn settings_json_cadence_turns_override_changes_fire_schedule_end_to_end() {
    let project = project_with_settings(Some(r#"{"code_harness": {"cadence_turns": 3}}"#));
    with_cadence_env(None, None, || {
        let overridden_cfg = resolve_cadence_config(project.path());
        assert_eq!(overridden_cfg.cadence_turns, 3);

        let context_window = 1_000_000;
        let mut overridden_transcript = Transcript::seed("s", "task");
        for turn in 1..=4 {
            push_sized_turn(&mut overridden_transcript, turn, 10);
            maybe_cadence_compress(
                &mut overridden_transcript,
                &overridden_cfg,
                1,
                context_window,
            );
        }
        assert_eq!(
            overridden_transcript.cadence_fire_count(),
            1,
            "cadence_turns=3 from settings.json must have fired once by turn 4"
        );

        let default_cfg = CadenceConfig::default();
        let mut default_transcript = Transcript::seed("s", "task");
        for turn in 1..=4 {
            push_sized_turn(&mut default_transcript, turn, 10);
            maybe_cadence_compress(&mut default_transcript, &default_cfg, 1, context_window);
        }
        assert_eq!(
            default_transcript.cadence_fire_count(),
            0,
            "the built-in default (cadence_turns=8) must NOT have fired by turn 4 — \
             proving the settings.json override, not the default, drove the difference"
        );
    })
    .await;
}

/// Cadence fires exactly every N turns (N=3 override) — not on any other
/// turn.
#[test]
fn fires_every_n_turns() {
    let mut t = Transcript::seed("s", "task");
    // A generous cap so only the SCHEDULED cadence fire (never the
    // continuous-enforcement loop) drives `cadence_fire_count` in this test.
    let cfg = CadenceConfig {
        cadence_turns: 3,
        max_overhead_fraction_pct: 99,
    };
    let context_window = 1_000_000;

    // keep_last_messages=1: small enough that every scheduled fire always
    // has fresh, not-yet-compacted entries to act on (each turn adds 2
    // entries), so the schedule (`outcome.fired`) and the "did work happen"
    // counter (`cadence_fire_count`) agree in this test. A larger active
    // zone can leave a scheduled fire with nothing new to compact yet (e.g.
    // right when the transcript has grown to exactly fill the zone) — a
    // real, correct distinction between "scheduled" and "did work", not a
    // bug; this test isolates the schedule itself.
    for turn in 1..=9 {
        push_sized_turn(&mut t, turn, 10);
        let outcome = maybe_cadence_compress(&mut t, &cfg, 1, context_window);
        assert_eq!(outcome.fired, turn % 3 == 0, "turn {turn} fired mismatch");
    }
    assert_eq!(t.cadence_fire_count(), 3);
    assert_eq!(t.cadence_turn_count(), 9);
}

/// The core #2346 acceptance test: a 100-turn run of 5K-token worst-case
/// turns never triggers the threshold compactor and never exceeds the
/// overhead cap on any turn. (#2349) Also the epic #2343 success-metric
/// proof: `Transcript::compaction_events()` — the SAME counter
/// `agent_loop::AgentLoop::maybe_compact_transcript` increments in
/// production — stays `0` for the whole steady-state run.
#[test]
fn stays_under_budget_every_turn_and_threshold_never_fires() {
    let mut t = Transcript::seed("s", "task");
    let cadence_cfg = CadenceConfig::default(); // 8 turns, 40%
    let context_window = 200_000;
    let cap = cadence_cfg.overhead_cap_tokens(context_window);
    let compaction_cfg = CompactionConfig::for_context_window(context_window);
    let keep_last_messages = compaction_cfg.keep_last_messages;

    for turn in 1..=100 {
        push_sized_turn(&mut t, turn, 5_000);
        maybe_cadence_compress(&mut t, &cadence_cfg, keep_last_messages, context_window);

        // The threshold compactor is the backstop — cadence must keep the
        // transcript under its own (looser, 75%-of-window) trigger point on
        // every single turn. Mirrors the real call site's
        // `record_threshold_compaction` on every actual fire.
        if t.maybe_compact(&compaction_cfg) {
            t.record_threshold_compaction();
        }

        let estimate = estimate_total_tokens(&t.to_messages());
        assert!(
            estimate <= cap,
            "turn {turn}: estimate {estimate} exceeded overhead cap {cap}"
        );
    }

    assert_eq!(
        t.compaction_events(),
        0,
        "threshold compaction must never fire under cadence's continuous enforcement"
    );
}

/// A single pathologically large (60K-token) turn still ends under the
/// overhead cap once continuous enforcement runs, even though it falls
/// inside the protected active zone.
#[test]
fn single_oversized_turn_still_ends_under_budget() {
    let mut t = Transcript::seed("s", "task");
    for turn in 1..=5 {
        push_sized_turn(&mut t, turn, 500);
    }
    push_sized_turn(&mut t, 6, 60_000);

    let cfg = CadenceConfig {
        cadence_turns: 8, // not a scheduled-fire turn; enforcement alone must do the work
        max_overhead_fraction_pct: 40,
    };
    let context_window = 200_000;
    let cap = cfg.overhead_cap_tokens(context_window);

    let outcome = maybe_cadence_compress(&mut t, &cfg, 6, context_window);
    assert!(
        outcome.within_budget,
        "enforcement must bring a single oversized turn back under budget"
    );
    assert!(estimate_total_tokens(&t.to_messages()) <= cap);
}

/// When even full compaction of everything compactable cannot bring the
/// transcript under budget (the system/user preamble alone is oversized),
/// enforcement returns `within_budget: false` rather than panicking or
/// looping forever.
#[test]
fn floor_exceeded_warns_not_panics() {
    // A huge seeded user task: system/user entries are NEVER compacted, so
    // this alone exceeds a deliberately tiny cap.
    let mut t = Transcript::seed("s", &"x".repeat(40_000));
    let cfg = CadenceConfig {
        cadence_turns: 1,
        max_overhead_fraction_pct: 1,
    };
    let context_window = 1_000; // cap = 10 tokens — trivially exceeded by the seed alone.

    let outcome = maybe_cadence_compress(&mut t, &cfg, 6, context_window);
    assert!(!outcome.within_budget);
}

/// Cadence-compact a ten-turn transcript whose run registers `tools`, and
/// return the text of the first compaction note in the model-facing view.
fn cadence_note_text(tools: &ToolRegistry) -> String {
    let mut t = Transcript::seed("s", "task");
    t.sync_registered_tools(tools);
    for turn in 1..=10 {
        push_sized_turn(&mut t, turn, 100);
    }
    let cfg = CadenceConfig {
        cadence_turns: 1,
        max_overhead_fraction_pct: 99,
    };
    let outcome = maybe_cadence_compress(&mut t, &cfg, 2, 1_000_000);
    assert!(outcome.fired);

    t.to_messages()
        .iter()
        .filter_map(|m| m.content.clone())
        .find(|text| text.contains("[compacted"))
        .expect("a compacted summary message")
}

/// A registry holding `write_file` (the tool `push_sized_turn` calls) and,
/// when `with_recall` is set, `recall_session` (#13698).
fn registry_for_note(with_recall: bool) -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(WriteFileTool::new(std::path::Path::new("."))));
    if with_recall {
        reg.register(Arc::new(RecallSessionTool::new(
            "s-13698",
            "/nonexistent/13698.sock",
            "p",
        )));
    }
    reg
}

/// A run that does not register `recall_session` gets a compaction note that
/// names no unregistered tool (#13698).
///
/// Why: the note told the model to call `recall_session` on runs that never
/// registered it, and every such call failed with "no schema registered".
/// What: cadence-compacts a transcript synced to a registry holding only
/// `write_file`, then asserts the note keeps its turn range, names no
/// `recall_session`, and names only `write_file` as a tool.
/// Test: this test.
#[test]
fn summary_omits_recall_session_when_not_registered() {
    let tools = registry_for_note(false);
    let text = cadence_note_text(&tools);

    assert!(
        text.contains("turns 1-1"),
        "the turn-range pointer must survive: {text}"
    );
    assert!(
        !text.contains(RECALL_SESSION_TOOL_NAME),
        "the note names an unregistered tool: {text}"
    );
    assert!(
        text.contains("(write_file)") && tools.contains("write_file"),
        "the only tool the note names must be a registered one: {text}"
    );
}

/// The synthesized summary for a cadence-compacted span references the
/// durable memory turn range, and (#13698) names `recall_session` when the
/// run registers it.
#[test]
fn summary_references_turn_range() {
    let text = cadence_note_text(&registry_for_note(true));
    assert!(
        text.contains("session memory"),
        "summary must reference session memory: {text}"
    );
    assert!(
        text.contains("; use recall_session to retrieve"),
        "summary must reference recall_session: {text}"
    );
    assert!(
        text.contains("turns 1-1"),
        "summary must reference the turn range: {text}"
    );
}

/// Adversarial case: a cadence-triggered cutoff landing mid multi-tool-call
/// group is pulled forward atomically instead of splitting it (#2278,
/// reused verbatim by the cadence path via `Transcript::compact_span_tagged`).
#[test]
fn cadence_boundary_never_splits_a_tool_call_group() {
    let mut t = Transcript::seed("s", "task");
    for i in 0..5 {
        t.push_assistant(Some(format!("turn {i}")), &[]);
        t.push_tool_result(&format!("c{i}"), "bash", "output");
    }
    t.push_assistant(
        None,
        &[
            ToolCall {
                id: "multi_1".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "get_weather".into(),
                    arguments: "{}".into(),
                },
            },
            ToolCall {
                id: "multi_2".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "get_time".into(),
                    arguments: "{}".into(),
                },
            },
        ],
    );
    t.push_tool_result("multi_1", "get_weather", "72F");
    t.push_tool_result("multi_2", "get_time", "12:00 UTC");
    assert_eq!(t.messages().len(), 15);

    // keep_last_messages=2 lands the naive cutoff strictly between the
    // multi-call assistant entry (index 12) and its second answer (14) —
    // see `transcript::tests::maybe_compact_pulls_whole_multi_tool_call_group_forward`
    // for the exact index arithmetic this mirrors.
    let cfg = CadenceConfig {
        cadence_turns: 1,
        max_overhead_fraction_pct: 99,
    };
    let outcome = maybe_cadence_compress(&mut t, &cfg, 2, 1_000_000);
    assert!(outcome.fired);

    let view = t.to_messages();
    assert_view_pairing_intact(&view);
    assert!(
        view.iter()
            .any(|m| m.tool_calls.as_ref().is_some_and(|c| c.len() == 2)),
        "the multi-tool-call assistant entry must survive uncompacted: {view:?}"
    );
}

/// Same pairing-intact invariant `transcript_tests.rs` checks for the
/// threshold path — every `tool` entry's issuing assistant entry (and vice
/// versa) must be present in the same rendered view.
fn assert_view_pairing_intact(view: &[ChatMessage]) {
    let mut introduced: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut answered: std::collections::HashSet<String> = std::collections::HashSet::new();
    for msg in view {
        if let Some(calls) = &msg.tool_calls {
            for call in calls {
                introduced.insert(call.id.clone());
            }
        }
        if msg.role == "tool" {
            let id = msg.tool_call_id.clone().unwrap_or_default();
            assert!(
                introduced.contains(&id),
                "orphaned tool entry {id:?}: {view:?}"
            );
            answered.insert(id);
        }
    }
    for id in &introduced {
        assert!(
            answered.contains(id),
            "unanswered tool_calls id {id:?}: {view:?}"
        );
    }
}

// ── Epic #2343: measured overhead + the ratio helpers a UI renders ─────────────

/// `CadenceOutcome.overhead_tokens` must be the REAL post-enforcement
/// measurement of the model-facing transcript, not a projection.
///
/// Why: this is the number a UI's working-context indicator renders. If it
/// drifted from what `estimate_total_tokens` actually reports for the
/// transcript the loop is about to send, the indicator would lie about the
/// Infinite Sessions guarantee it exists to make visible.
/// What: build a transcript, run one cadence turn well under budget, and
/// assert the reported `overhead_tokens` equals an INDEPENDENT
/// `estimate_total_tokens` of the same transcript afterwards.
/// Test: this test.
#[test]
fn outcome_reports_measured_overhead_tokens() {
    let mut t = Transcript::seed("system", "task");
    for i in 0..4 {
        push_sized_turn(&mut t, i, 50);
    }
    let cfg = CadenceConfig::default();
    let outcome = maybe_cadence_compress(
        &mut t,
        &cfg,
        CompactionConfig::default().keep_last_messages,
        200_000,
    );

    assert!(outcome.within_budget, "well under a 80K cap");
    assert_eq!(
        outcome.overhead_tokens,
        estimate_total_tokens(&t.to_messages()),
        "reported overhead must match an independent measurement of the same transcript"
    );
    assert!(
        outcome.overhead_tokens > 0,
        "a seeded transcript costs tokens"
    );
}

/// `overhead_pct` is the overhead's share of the window; `working_context_pct`
/// is its complement.
///
/// Why: the epic states the guarantee as a ratio ("overhead <= 40%, working
/// context >= 60%"); these helpers are the one place that arithmetic lives, so
/// every consumer's meter agrees.
/// What: a synthetic outcome at exactly 25% of the window.
/// Test: this test.
#[test]
fn overhead_pct_is_ratio_of_window() {
    let o = CadenceOutcome {
        fired: false,
        rounds: 0,
        within_budget: true,
        overhead_tokens: 50_000,
    };
    assert_eq!(o.overhead_pct(200_000), 25);
    assert_eq!(o.working_context_pct(200_000), 75);
}

/// The two percentages must always sum to 100, at any measurement.
#[test]
fn working_and_overhead_pct_sum_to_100() {
    for overhead_tokens in [0, 1, 7_919, 80_000, 199_999, 200_000] {
        let o = CadenceOutcome {
            fired: false,
            rounds: 0,
            within_budget: true,
            overhead_tokens,
        };
        assert_eq!(
            o.overhead_pct(200_000) as usize + o.working_context_pct(200_000) as usize,
            100,
            "percentages must sum to 100 at overhead_tokens={overhead_tokens}"
        );
    }
}

/// The ratio helpers must saturate rather than overflow, and must never
/// divide by zero.
///
/// Why: `overhead_tokens` can legitimately exceed the window on cadence's
/// documented floor (pinned content alone over budget), and a context window
/// of 0 is what an unresolved model would yield — a panicking budget helper
/// would take down the PM's turn boundary to report telemetry.
/// What: an over-window measurement clamps to 100/0; a zero window reads as
/// fully consumed (the conservative interpretation) instead of panicking.
/// Test: this test.
#[test]
fn pct_helpers_saturate_and_never_divide_by_zero() {
    let over = CadenceOutcome {
        fired: false,
        rounds: 0,
        within_budget: false,
        overhead_tokens: 500_000,
    };
    assert_eq!(over.overhead_pct(200_000), 100, "clamps, never wraps");
    assert_eq!(over.working_context_pct(200_000), 0);

    let unknown_window = CadenceOutcome {
        fired: false,
        rounds: 0,
        within_budget: true,
        overhead_tokens: 10,
    };
    assert_eq!(
        unknown_window.overhead_pct(0),
        100,
        "zero window must not panic"
    );
    assert_eq!(unknown_window.working_context_pct(0), 0);
}
