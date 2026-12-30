//! The printed answer is the final assistant message, and an engine notice
//! appears only when what it describes happened (#13526).
//!
//! Why: three live `ta ask` runs printed the model's text from its tool-use
//! turns ahead of the answer, and closed with a no-Slack line on a turn that
//! had no Slack in it.
//! What: scripted asks through [`AskEngine`], and the two notice guards
//! ([`checked_for`], [`guard_answer`]) on their own. Each notice has one test
//! where it is suppressed and one where it is shown in its place: the last
//! paragraph, before a closing `thread-name:` line, or for the no-Slack line
//! the whole answer (#13309).
//! Test: this module IS the test surface.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::llm::ChatResponse;
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::live_state::{ToolCallRecord, Turn, UNVERIFIED, UNVERIFIED_NOTE, guard_answer};
use crate::ask::slack_read::{SEARCH_MESSAGES, SLACK_SERVER};
use crate::ask::store_claims::{NO_SLACK_CALL, checked_for, slack_offered};
use crate::ask::{AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME};

/// Interim text from the 2026-12-14 live runs, written beside a tool call.
const INTERIM_READ: &str =
    "I have 25 messages from each account. Let me read a sample of the most promising threads.";
/// The second interim text of those runs, also beside a tool call.
const INTERIM_DIGEST: &str = "Based on what I've read, here's the digest:";
/// A final answer opening on the heading a skill asked for.
const FINAL: &str = "## Digest\n\n- The launch thread agreed to ship on Friday.";
/// A question that names Slack, as the thread summarizer's did.
const SLACK_Q: &str = "Summarize my email and Slack threads from this week.";

/// A reply calling `okg_search`, with `interim` as its text.
fn tool_turn(interim: &str) -> ChatResponse {
    let mut reply = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "launch" }));
    reply.choices[0].message.content = Some(interim.to_string());
    reply
}

/// One plain owner ask of `question`, the model replying with `script`.
async fn ask(question: &str, script: Vec<ChatResponse>) -> String {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    AskEngine::new(home, Arc::new(Scripted::new(script)))
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(question)
        .await
        .expect("the ask answers")
}

/// Why: #13526 criterion 1 — the printed answer began with the model's text
/// from its tool-use turns.
#[tokio::test]
async fn a_tool_turn_then_an_answer_prints_only_the_final_message() {
    let script = vec![
        tool_turn(INTERIM_READ),
        tool_turn(INTERIM_DIGEST),
        text(FINAL),
    ];
    let answer = ask("Summarize this week's launch threads.", script).await;
    assert!(!answer.contains(INTERIM_READ), "{answer}");
    assert!(!answer.contains(INTERIM_DIGEST), "{answer}");
    assert_eq!(answer, FINAL);
}

/// Why: #13526 criterion 2 — the interim text leaves the answer, not the log.
#[tokio::test]
async fn the_interim_text_is_in_the_debug_log() {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("trusty_assistants=debug")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // See `ask_timing_tests::capture`: keeps a sibling test's cache honest.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();

    let script = vec![tool_turn(INTERIM_READ), text(FINAL)];
    let answer = ask("Summarize this week's launch threads.", script).await;
    assert_eq!(answer, FINAL);
    let log = capture.contents();
    let line = log
        .lines()
        .find(|l| l.contains("interim model text"))
        .unwrap_or_else(|| panic!("no interim line in: {log}"));
    assert!(line.contains("DEBUG"), "{line}");
    assert!(line.contains(INTERIM_READ), "{line}");
}

/// Why: #13526 criterion 3 — a turn with no Slack tool offered and none
/// called closed with the no-Slack line, because the question named Slack
/// and the answer held a message count.
#[tokio::test]
async fn the_no_slack_line_needs_a_slack_tool_offered_or_called() {
    let reply = "I have 25 messages from each account.";
    let answer = ask(SLACK_Q, vec![text(reply)]).await;
    assert!(!answer.contains(NO_SLACK_CALL), "{answer}");
    assert_eq!(answer, reply);
}

/// Why: #13526 criterion 3 — in a turn that offered Slack, the same count is
/// still a Slack claim. #13309: the answer is replaced by the no-Slack line,
/// and the name line written beside the count goes with it.
#[test]
fn a_slack_turn_count_is_replaced_name_line_and_all() {
    let reply = "I have 25 messages from each account.\n\nthread-name: Weekly digest";
    let answer = checked_for(reply, SLACK_Q, &[]);
    assert!(!answer.contains("25 messages"), "{answer}");
    assert_eq!(answer, NO_SLACK_CALL);
}

/// A stand-in tool that only has a name.
struct Named(String);

#[async_trait]
impl ToolExecutor for Named {
    fn name(&self) -> &str {
        &self.0
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.0, "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok(String::new())
    }
}

/// Why: #13526 — the no-Slack line reads whether the turn offered Slack from
/// the registry the model is given.
#[test]
fn a_registry_offers_slack_only_with_a_slack_mcp_tool() {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Named(OKG_SEARCH_TOOL_NAME.to_string())));
    assert!(!slack_offered(&registry));
    let search = composed_name(SLACK_SERVER, SEARCH_MESSAGES);
    registry.register(Arc::new(Named(search)));
    assert!(slack_offered(&registry));
}

/// A turn whose one live read returned task `t-1`.
fn read_turn() -> Turn {
    let read = ToolCallRecord {
        name: "mcp__gworkspace__list_tasks".into(),
        server: "gworkspace".into(),
        ok: true,
        text: r#"{"tasks":[{"id":"t-1","title":"Ship the launch"}]}"#.into(),
    };
    Turn {
        calls: vec![read],
        ..Turn::default()
    }
}

/// Why: #13526 criterion 3 — the live-state note describes `[unverified]`
/// items, so an answer holding none gets no note.
#[test]
fn the_unverified_note_needs_an_unverified_item() {
    let answer = "Its ID is t-1.\n\nthread-name: Tasks";
    let guarded = guard_answer(answer, &read_turn(), "", "");
    assert!(!guarded.contains(UNVERIFIED_NOTE), "{guarded}");
    assert_eq!(guarded, answer);
}

/// Why: #13526 criterion 3 — with an `[unverified]` item the note is shown,
/// as the last paragraph before the name line.
#[test]
fn an_unverified_item_gets_the_note_before_the_name_line() {
    let answer = "Its ID is t-9.\n\nthread-name: Tasks";
    let guarded = guard_answer(answer, &read_turn(), "", "");
    let want = format!("Its ID is {UNVERIFIED}.\n\n{UNVERIFIED_NOTE}\n\nthread-name: Tasks");
    assert_eq!(guarded, want);
}
