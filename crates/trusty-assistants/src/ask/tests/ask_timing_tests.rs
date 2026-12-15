//! The ask timing spans (#12453 M48), offline.
//!
//! Each test installs its own capturing subscriber as the test thread's
//! default; the current-thread runtime runs the ask there. A second live
//! dispatcher and `rebuild_interest_cache` keep a sibling test from caching
//! "never" for these callsites (see `crate::test_env::CaptureWriter`).
//! Test: this module IS the test surface.

use std::sync::Arc;

use futures::StreamExt as _;
use serde_json::json;
use trusty_code::llm::{ChatMessage, ChatRequest};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::ask_timing::{AskClock, timing_line, wrap};
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME};
use crate::assistants::AssistantInstanceId;

/// Install an info-level capture as this thread's default subscriber.
pub(crate) fn capture() -> (
    crate::test_env::CaptureWriter,
    tracing::subscriber::DefaultGuard,
    tracing::Dispatch,
) {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    (capture, guard, second)
}

/// The index of the first line of `lines` holding every one of `needles`,
/// at or after `from`, and that line's `ms=` value (0 for a non-timing line).
fn find(lines: &[&str], from: usize, needles: &[&str]) -> (usize, u128) {
    let index = lines
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, l)| needles.iter().all(|n| l.contains(n)))
        .map(|(i, _)| i)
        .unwrap_or_else(|| panic!("no line with {needles:?} after line {from} in: {lines:#?}"));
    let ms = lines[index]
        .split_whitespace()
        .find_map(|f| f.strip_prefix("ms="))
        .map_or(0, |v| v.parse().expect("ms is a number"));
    (index, ms)
}

#[test]
fn the_timing_line_has_one_grepable_shape() {
    assert_eq!(
        timing_line("izzie", "request_sent", 42, "request=0 mode=non_streaming"),
        "ask timing: instance=izzie phase=request_sent ms=42 request=0 mode=non_streaming"
    );
    assert_eq!(
        timing_line("izzie", "memory_recall_start", 0, ""),
        "ask timing: instance=izzie phase=memory_recall_start ms=0"
    );
}

/// A non-streaming mocked ask logs every phase between the unchanged start
/// and end lines, in order, with `ms` never going backwards.
#[tokio::test]
async fn a_mocked_ask_logs_each_phase_in_order() {
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
        text("Here it is."),
    ]));
    let answer = AskEngine::new(home, llm)
        .with_mcp_config(empty_servers(&tmp))
        .ask("Find x")
        .await
        .expect("the ask answers");
    assert_eq!(answer, "Here it is.");

    let out = capture.contents();
    let lines: Vec<&str> = out.lines().collect();
    let (start, _) = find(&lines, 0, &["ask: instance=izzie kind=ask"]);
    let mut at = start;
    let mut last_ms = 0;
    for needles in [
        &["phase=memory_recall_start", "source=turn_log"][..],
        &["phase=memory_recall_done", "source=turn_log", "took_ms="],
        &["phase=request_sent", "request=0", "mode=non_streaming"],
        &["phase=first_byte", "request=0", "mode=non_streaming"],
        &["phase=first_token", "request=0", "same_as=first_byte"],
        &["phase=request_sent", "request=1"],
        &["phase=first_byte", "request=1"],
        &["phase=first_token", "request=1"],
    ] {
        let (next, ms) = find(&lines, at + 1, needles);
        assert!(ms >= last_ms, "ms went backwards at {needles:?}: {out}");
        assert!(
            lines[next].contains("ask timing: instance=izzie "),
            "{needles:?}: {out}"
        );
        (at, last_ms) = (next, ms);
    }
    // The end line is unchanged and comes last.
    find(&lines, at + 1, &["ask: tool calls="]);
}

/// A streaming request marks `first_byte` when the stream opens and
/// `first_token` once, at the first text delta.
#[tokio::test]
async fn a_streamed_request_marks_first_byte_then_first_token() {
    let (capture, _guard, _second) = capture();
    let id = AssistantInstanceId::new("izzie").expect("valid id");
    let inner = Arc::new(Scripted::new(vec![text("streamed")]));
    let llm = wrap(inner, AskClock::start(&id));
    let request = ChatRequest::new("m", vec![ChatMessage::user("hi")]);

    let events: Vec<_> = llm
        .chat_stream(&request)
        .await
        .expect("stream opens")
        .collect()
        .await;
    assert!(events.iter().all(Result::is_ok));

    let out = capture.contents();
    let lines: Vec<&str> = out.lines().collect();
    let (sent, sent_ms) = find(&lines, 0, &["phase=request_sent", "mode=streaming"]);
    let (byte, byte_ms) = find(&lines, sent + 1, &["phase=first_byte", "mode=streaming"]);
    let (_, token_ms) = find(&lines, byte + 1, &["phase=first_token", "mode=streaming"]);
    assert!(sent_ms <= byte_ms && byte_ms <= token_ms, "{out}");
    assert_eq!(out.matches("phase=first_token").count(), 1, "{out}");
}

/// #12798: each model request logs, at info, one line naming the tools it
/// offers: the count and the sorted names the adapter received, an MCP tool
/// included, and no description or schema text.
#[cfg(unix)]
#[tokio::test]
async fn each_request_logs_the_offered_tool_names_only() {
    use super::connector_scope_tests::{define_things, fixture, global, home, things_tools};
    let (capture, _guard, _second) = capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let own = fixture(tmp.path(), "own", &things_tools());
    let servers = global(tmp.path(), &[]);
    let a = home(tmp.path(), "izzie");
    define_things(&a, &own.script);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
        text("Done."),
    ]));
    AskEngine::new(a, llm.clone())
        .with_mcp_config(&servers)
        .ask("Find x")
        .await
        .expect("the ask answers");

    let out = capture.contents();
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("ask tools: instance=izzie"))
        .collect();
    let requests = llm.requests();
    assert_eq!(lines.len(), requests.len(), "one line per request: {out}");
    for (index, request) in requests.iter().enumerate() {
        let mut names: Vec<String> = request
            .tools
            .iter()
            .flatten()
            .map(|t| t.function.name.clone())
            .collect();
        names.sort();
        let want = format!(
            "request={index} offered={} names={}",
            names.len(),
            names.join(",")
        );
        assert!(
            lines[index].ends_with(&want),
            "{}\nwant: {want}",
            lines[index]
        );
    }
    let first = lines[0];
    assert!(
        first.contains("mcp__trusty-things__devices_list"),
        "{first}"
    );
    for leak in ["fixture tool", "inputSchema", "properties", "\"query\""] {
        assert!(!first.contains(leak), "{leak} in {first}");
    }
}
