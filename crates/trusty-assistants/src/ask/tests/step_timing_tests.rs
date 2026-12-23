//! The per-step timing of a thread ask (#13419), offline.
//!
//! Why: a phone turn waited 36 s after the last model reply and no log line
//! said where. A slow ask must name its slowest step in one warn line.
//! What: the clock over a fake millisecond source; then whole thread asks and
//! a logged tool call under tokio's paused clock, which the step clock reads,
//! so a 62 s ask takes no wall time.
//! Test: this module IS the test surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::ask_timing_tests::capture;
use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::step_timing::{self, Clock, SLOW_ASK_MS, StepClock};
use crate::ask::{AskEngine, AskOrigin, Origin, SAVE_MARKDOWN_TOOL_NAME, ThreadRef, live_state};

/// The step line's prefix; the debug step list uses another.
const LINE: &str = "ask steps:";

/// A clock that reads the milliseconds a test sets.
struct Fake(Arc<AtomicU64>);

impl Clock for Fake {
    fn now_ms(&self) -> u128 {
        u128::from(self.0.load(Ordering::SeqCst))
    }
}

/// A step clock over a fake source, and the handle that sets its time.
fn fake_clock() -> (Arc<StepClock>, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(0));
    let clock = Arc::new(StepClock::new(Box::new(Fake(Arc::clone(&now)))));
    (clock, now)
}

/// Record mcp_load (2 s), a model loop (8 s of its own) around a 40 s tool
/// call, then open_done ending at `end_ms`.
fn record_an_ask(clock: &Arc<StepClock>, now: &AtomicU64, end_ms: u64) {
    let step = clock.open("mcp_load");
    now.store(2_000, Ordering::SeqCst);
    drop(step);
    let model = clock.open("model_loop");
    now.store(3_000, Ordering::SeqCst);
    let tool = clock.open("tool:slow");
    now.store(43_000, Ordering::SeqCst);
    drop(tool);
    now.store(50_000, Ordering::SeqCst);
    drop(model);
    let done = clock.open("open_done");
    now.store(end_ms, Ordering::SeqCst);
    drop(done);
}

/// Why: #13419 — over 60 s the slowest step is named with its own time, and
/// the model loop does not also count the tool call it ran.
#[test]
fn the_clock_names_the_slowest_step_over_sixty_seconds() {
    let (clock, now) = fake_clock();
    record_an_ask(&clock, &now, 61_000);

    let steps = clock.steps();
    let named: Vec<(&str, u128)> = steps.iter().map(|(n, ms)| (n.as_str(), *ms)).collect();
    assert_eq!(
        named,
        [
            ("mcp_load", 2_000),
            ("tool:slow", 40_000),
            ("model_loop", 8_000),
            ("open_done", 11_000),
        ]
    );
    assert_eq!(
        clock.slow_line().as_deref(),
        Some("ask steps: total_ms=61000 slowest=tool:slow ms=40000")
    );
}

/// Why: #13419 — an ask of 60 s or less logs no step line.
#[test]
fn the_clock_is_silent_at_sixty_seconds_or_less() {
    assert_eq!(SLOW_ASK_MS, 60_000);
    let (clock, now) = fake_clock();
    record_an_ask(&clock, &now, 60_000);
    assert_eq!(clock.slow_line(), None);
}

/// A thread for `key`, on the owner origin.
fn thread(key: &str) -> ThreadRef {
    ThreadRef {
        origin: Origin::Owner,
        key: key.into(),
    }
}

/// Run a thread ask that saves a teaser, each model request taking `delay`,
/// and return the captured log.
async fn thread_ask_with_a_save(delay: Duration) -> String {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(
        Scripted::new(vec![
            tool_call(
                SAVE_MARKDOWN_TOOL_NAME,
                json!({ "content": "# Lantern teaser\n", "title": "teaser" }),
            ),
            text("Saved the lantern teaser."),
        ])
        .delayed(delay),
    );
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_thread(Some(thread("teaser-1")))
        // #12975: `save_markdown` is an owner-turn tool; no origin reads only.
        .with_origin(Some(AskOrigin::Cli))
        .ask("write a lantern teaser")
        .await
        .unwrap();
    assert!(answer.contains("teaser.md"), "{answer}");
    capture.contents()
}

/// Why: #13419 — a thread ask with a save that runs 62 s logs exactly one
/// warn line naming its slowest step, with no question or reply text.
#[tokio::test(start_paused = true)]
async fn a_slow_thread_ask_with_a_save_logs_its_slowest_step_once() {
    let out = thread_ask_with_a_save(Duration::from_secs(31)).await;
    let lines: Vec<&str> = out.lines().filter(|l| l.contains(LINE)).collect();
    assert_eq!(lines.len(), 1, "{out}");
    let line = lines[0];
    assert!(line.contains("WARN"), "{line}");
    assert!(
        line.contains("total_ms=62000 slowest=model_loop ms=62000"),
        "{line}"
    );
    assert!(!line.to_lowercase().contains("lantern"), "{line}");
}

/// Why: #13419 — a thread ask of exactly 60 s logs no step line.
#[tokio::test(start_paused = true)]
async fn a_thread_ask_of_sixty_seconds_logs_no_step_line() {
    let out = thread_ask_with_a_save(Duration::from_secs(30)).await;
    assert!(!out.contains(LINE), "{out}");
}

/// A tool that takes 61 s on tokio's clock.
struct SlowStub;

#[async_trait]
impl ToolExecutor for SlowStub {
    fn name(&self) -> &str {
        "slow_stub"
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": "slow_stub", "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        tokio::time::sleep(Duration::from_secs(61)).await;
        ToolResult::ok("done")
    }
}

/// Why: #13419 — a slow tool call through the ask's logged registry is its
/// own step, named in the line.
#[tokio::test(start_paused = true)]
async fn a_slow_tool_call_is_named_as_the_slowest_step() {
    let (capture, _guard, _second) = capture();
    let mut inner = ToolRegistry::new();
    inner.register(Arc::new(SlowStub));
    let (registry, calls) = live_state::logged(inner);
    let call = registry.dispatch("slow_stub", json!({}));
    let result = step_timing::recorded(call).await;
    assert!(matches!(result, ToolResult::Success { .. }));
    assert_eq!(calls.snapshot().len(), 1);

    let out = capture.contents();
    let lines: Vec<&str> = out.lines().filter(|l| l.contains(LINE)).collect();
    assert_eq!(lines.len(), 1, "{out}");
    assert!(
        lines[0].contains("total_ms=61000 slowest=tool:slow_stub ms=61000"),
        "{}",
        lines[0]
    );
}
