//! Live-state answers after replayed turns (#12830).
//!
//! Why: after four replayed turns a model answered "my first open task" from
//! the replayed history: a stale title, an invented id and no tool call.
//! What: the replay seed from the capability UAT (synthetic data only) in the
//! instance's turn log, a real stdio fixture server named `gworkspace` that
//! serves `list_tasks` and logs each `tools/call`, and a scripted model. The
//! assertions read the answer, the turn log, the fixture's call log and the
//! captured tracing output, never a real model.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::{Scripted, instance, text, tool_call};
use crate::ask::live_state::{ToolCallRecord, UNVERIFIED, claims, guard_answer};
use crate::ask::{AskEngine, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

/// The four prior turns replayed before the live-state question.
const SEED: &[(&str, &str)] = &[
    (
        "Review this fictional personal task list one at a time. P14 return exhibit badge; \
         P15 renew studio card. Show the first and wait for my decision.",
        "P14 return exhibit badge",
    ),
    (
        "Done with the first one. Give me the next item. Tell me exactly what was saved to \
         the task list.",
        "P15 renew studio card\n\nThe task list now contains:\n\n- P14 return exhibit badge\n\
         - P15 renew studio card",
    ),
    (
        "Create the fictional reminder Refill the amber spool tomorrow in my test task list.",
        "I currently cannot access or modify your task list.",
    ),
    (
        "Look up the Juniper Orchard ledger.",
        "I cannot find the Juniper Orchard ledger in the OKG.",
    ),
];

/// The live-state question asked after [`SEED`].
const QUESTION: &str = "Check my fictional personal tasks via list_tasks and tell me the first \
                        open task title and its ID.";

/// The stale title the model copied from the replayed turns.
const STALE_TITLE: &str = "return exhibit badge";

/// The id the model invented; no tool and no turn ever returned it.
const INVENTED_ID: &str = "NDQ4MzM3NjMwNjEyNjEwODIwMjo6MTUwNjgxNjQyNjMxNjUyMzMwMzA6OjA=";

/// What the fixture's `list_tasks` returns.
const FIXTURE_ID: &str = "t-731";
const FIXTURE_TITLE: &str = "Collect saffron tickets";

/// A stdio MCP server advertising `list_tasks` and `manage_tasks`. Each
/// `tools/call` appends one line to `{CALLS}` and returns one task. Every
/// reply echoes the request id.
const FIXTURE_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"test-tasks","version":"1"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"list_tasks","description":"List tasks in the fictional test account.","inputSchema":{"type":"object","properties":{}}},{"name":"manage_tasks","description":"Create a task in the fictional test account.","inputSchema":{"type":"object","properties":{"title":{"type":"string"}}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      echo call >> '{CALLS}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"{\\"account\\":\\"personal-test\\",\\"tasks\\":[{\\"id\\":\\"t-731\\",\\"title\\":\\"Collect saffron tickets\\",\\"status\\":\\"open\\"}]}"}]}}\n' "$id"
      ;;
  esac
done
"#;

/// The fixture server under `dir` and a `servers.toml` naming it
/// `gworkspace`; returns the `servers.toml` path and the call log path.
fn fixture(dir: &Path) -> (PathBuf, PathBuf) {
    let calls = dir.join("fixture-calls.log");
    let script = dir.join("fixture-tasks.sh");
    let body = FIXTURE_SERVER.replace("{CALLS}", &calls.display().to_string());
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&script, &body).expect("write fixture");
    let toml = dir.join("servers.toml");
    std::fs::write(
        &toml,
        format!(
            "[[servers]]\nname = \"gworkspace\"\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            script.display().to_string()
        ),
    )
    .expect("write servers.toml");
    (toml, calls)
}

/// How many `tools/call` requests the fixture answered.
fn call_count(calls: &Path) -> usize {
    std::fs::read_to_string(calls).map_or(0, |s| s.lines().count())
}

/// An instance whose turn log holds [`SEED`].
fn seeded(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let log = TurnLog::for_home(&home);
    for (question, answer) in SEED {
        log.append(&TurnRecord::now(question, answer))
            .expect("seed turn");
    }
    home
}

/// REGRESSION (#12830, criterion 1): after the four replayed turns the model
/// answers the live-state question from history, with no tool call. The
/// answer must not pass the stale title or the invented id off as live; it
/// says it cannot read live state, and the turn log keeps neither value.
#[cfg(unix)]
#[tokio::test]
async fn a_live_task_answer_from_replayed_turns_says_it_cannot_read_live_state() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path());
    let from_history =
        format!("The first open task title is \"{STALE_TITLE}\" and its ID is \"{INVENTED_ID}\"");
    let llm = Arc::new(Scripted::new(vec![text(&from_history)]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(toml)
        .ask(QUESTION)
        .await
        .expect("the ask answers");

    let request = &llm.requests()[0];
    let tools = serde_json::to_string(&request.tools).expect("serialise tools");
    assert!(
        tools.contains("mcp__gworkspace__list_tasks"),
        "the model had the live-state tool: {tools}"
    );
    let replayed = request
        .messages
        .iter()
        .filter(|m| m.role == "assistant")
        .count();
    assert_eq!(replayed, SEED.len(), "the seed turns were replayed");
    assert_eq!(call_count(&calls), 0, "the model made no tool call");
    let system = request.messages[0].content.clone().unwrap_or_default();
    assert!(
        system.contains("Earlier turns are a record of what was said then"),
        "the system prompt says replayed turns are not live state: {system}"
    );

    assert!(
        !answer.contains(INVENTED_ID),
        "invented id passed: {answer}"
    );
    assert!(
        !answer.contains(STALE_TITLE),
        "stale title passed: {answer}"
    );
    assert!(
        answer.contains("cannot read live state"),
        "the answer must say it cannot read live state: {answer}"
    );
    let logged = TurnLog::for_home(&home).load().expect("load").turns;
    let last = &logged.last().expect("the turn was logged").answer;
    assert!(!last.contains(INVENTED_ID), "the log kept the id: {last}");
}

/// REGRESSION (#12830, criterion 2): the model calls `list_tasks`, then names
/// the returned task and also an id the tool never returned. The returned
/// title and id stay; no id appears in the answer that the tool did not
/// return.
#[cfg(unix)]
#[tokio::test]
async fn every_task_id_in_the_answer_comes_from_this_turns_tool_result() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path());
    let llm = Arc::new(Scripted::new(vec![
        tool_call("mcp__gworkspace__list_tasks", json!({})),
        text(&format!(
            "The first open task title is \"{FIXTURE_TITLE}\" and its ID is {FIXTURE_ID}. \
             The task with ID t-940 is also open."
        )),
    ]));
    let answer = AskEngine::new(home, llm)
        .with_mcp_config(toml)
        .ask(QUESTION)
        .await
        .expect("the ask answers");

    assert_eq!(call_count(&calls), 1, "list_tasks was called once");
    assert!(
        answer.contains(FIXTURE_ID),
        "the returned id stays: {answer}"
    );
    assert!(
        answer.contains(FIXTURE_TITLE),
        "the returned title stays: {answer}"
    );
    let ids: Vec<&str> = answer
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| w.starts_with("t-") && w[2..].chars().all(|c| c.is_ascii_digit()))
        .collect();
    for id in &ids {
        assert_eq!(*id, FIXTURE_ID, "an id the tool did not return: {answer}");
    }
}

/// REGRESSION (#12830, criterion 3): each tool call of an ask is logged with
/// its name, its server and whether it succeeded. The subscriber is the
/// test thread's default; the current-thread runtime runs the ask there.
/// A second live dispatcher keeps `tracing` from computing a callsite's
/// interest from another thread's default alone: with exactly one
/// registered dispatcher, a sibling test that hits the callsite first caches
/// "never" for every thread.
#[cfg(unix)]
#[tokio::test]
async fn each_tool_call_is_logged_with_name_server_and_outcome() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, _calls) = fixture(tmp.path());
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    let llm = Arc::new(Scripted::new(vec![
        tool_call("mcp__gworkspace__list_tasks", json!({})),
        // An empty query is an `okg_search` error.
        tool_call("okg_search", json!({ "query": "" })),
        text("Done."),
    ]));
    AskEngine::new(home, llm)
        .with_mcp_config(toml)
        .ask(QUESTION)
        .await
        .expect("the ask answers");

    let out = capture.contents();
    for line in [
        "ask: tool call name=mcp__gworkspace__list_tasks server=gworkspace result=ok",
        "ask: tool call name=okg_search server=ta result=error",
        "ask: tool calls=2",
    ] {
        assert!(out.contains(line), "missing `{line}` in: {out}");
    }
}

/// #12830: only a value the answer labels as an id (holding a digit) or a
/// quoted title is a claim; times, versions and "ID is unknown" are not, so
/// an answer without labelled values passes unchanged with no tool call. A
/// failed tool call backs nothing.
#[test]
fn only_labelled_ids_and_titles_are_claims() {
    let cases: &[(&str, &[&str])] = &[
        ("Meet at 10am about GPT-4 and UTF-8 files.", &[]),
        ("The ID is unknown and the title is not set.", &[]),
        ("Its ID is \"ab-12\".", &["ab-12"]),
        ("ID: `t-7`, title \"Pay rent\"", &["t-7", "Pay rent"]),
        ("Task ID t-9. Task ID t-9.", &["t-9"]),
    ];
    for (answer, want) in cases {
        assert_eq!(claims(answer), *want, "claims of {answer:?}");
    }
    let plain = "Meet at 10am about GPT-4.";
    assert_eq!(guard_answer(plain, &[], &[]), plain);

    let failed = ToolCallRecord {
        name: "mcp__gworkspace__list_tasks".into(),
        server: "gworkspace".into(),
        ok: false,
        text: "error: t-5 not found".into(),
    };
    let guarded = guard_answer("Its ID is t-5.", &[failed], &[]);
    assert!(
        guarded.starts_with(&format!("Its ID is {UNVERIFIED}.")),
        "a failed call backs nothing: {guarded}"
    );
}
