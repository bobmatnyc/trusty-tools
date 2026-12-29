//! Live-state answers after replayed turns (#12830).
//!
//! Why: after four replayed turns a model answered "my first open task" from
//! the replayed history: a stale title, an invented id and no tool call.
//! What: the replay seed from the capability UAT (synthetic data only) in the
//! instance's turn log, a real stdio fixture server named `gworkspace` that
//! serves `list_tasks` and logs each `tools/call`, and a scripted model
//! that never calls the task tool on its own. The
//! assertions read the answer, the requests, the turn log, the fixture's call
//! log and the captured tracing output, never a real model. Every test here
//! uses only API that predates #12830, so each can run against the old code.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::{Scripted, instance, text, tool_call, tool_names};
use crate::ask::{
    AskEngine, AskError, AskOrigin, Origin, SharedMcp, ThreadRef, TurnLog, TurnRecord,
    build_registry,
};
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

/// An invented id; no tool and no turn ever returned it.
const INVENTED_ID: &str = "FAKE-INVENTED-0001";

/// What the fixture's `list_tasks` returns.
const FIXTURE_ID: &str = "t-731";
const FIXTURE_TITLE: &str = "Collect saffron tickets";

/// The composed name of the fixture's task tool.
const LIST_TASKS: &str = "mcp__gworkspace__list_tasks";

/// A stdio MCP server advertising `list_tasks` and `manage_tasks`. Each
/// `tools/call` appends one line to `{CALLS}` and runs `@CALL_REPLY@`: a
/// reply carrying a result, or `:` to never answer.
/// Every reply echoes the request id, read with parameter expansion so no
/// request spawns a process.
const FIXTURE_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  rest=${line#*\"id\":}
  id=${rest%%[!0-9]*}
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"test-tasks","version":"1"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"list_tasks","description":"List tasks in the fictional test account.","inputSchema":{"type":"object","properties":{}}},{"name":"manage_tasks","description":"Create a task in the fictional test account.","inputSchema":{"type":"object","properties":{"title":{"type":"string"}}}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      echo call >> '{CALLS}'
      @CALL_REPLY@
      ;;
  esac
done
"#;

/// The `list_tasks` result: one open task.
const TASKS_RESULT: &str = r#""content":[{"type":"text","text":"{\\"account\\":\\"personal-test\\",\\"tasks\\":[{\\"id\\":\\"t-731\\",\\"title\\":\\"Collect saffron tickets\\",\\"status\\":\\"open\\"}]}"}]"#;

/// A `list_tasks` failure, reported in-band.
const FAILED_RESULT: &str =
    r#""content":[{"type":"text","text":"task backend unavailable"}],"isError":true"#;

/// The fixture server under `dir` and a `servers.toml` naming it
/// `gworkspace`; returns the `servers.toml` path and the call log path. The
/// script is run once with no input first, so the first launch of a new
/// executable is paid outside the MCP handshake bound.
fn fixture(dir: &Path, failing: bool) -> (PathBuf, PathBuf) {
    fixture_with(
        dir,
        Some(if failing { FAILED_RESULT } else { TASKS_RESULT }),
    )
}

/// [`fixture`] whose `tools/call` answers `result`, or never answers (`None`).
pub(super) fn fixture_with(dir: &Path, result: Option<&str>) -> (PathBuf, PathBuf) {
    let calls = dir.join("fixture-calls.log");
    let script = dir.join("fixture-tasks.sh");
    let reply = result.map_or_else(
        || ":".to_string(),
        |r| format!(r#"printf '{{"jsonrpc":"2.0","id":%s,"result":{{{r}}}}}\n' "$id""#),
    );
    let body = FIXTURE_SERVER
        .replace("{CALLS}", &calls.display().to_string())
        .replace("@CALL_REPLY@", &reply);
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&script, &body).expect("write fixture");
    std::process::Command::new(&script)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("warm the fixture");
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

/// An engine for `home` whose shared MCP set already holds the fixture's
/// `list_tasks`. A set that misses it (a handshake past the 10 s bound on a
/// loaded host) is dropped and loaded once more.
pub(super) async fn ready(home: &AssistantHome, llm: &Arc<Scripted>, toml: &Path) -> AskEngine {
    let shared = SharedMcp::default();
    for _ in 0..2 {
        // See #12453: the fixture's reads run only for a bound account.
        let engine = AskEngine::new(home.clone(), llm.clone())
            .with_mcp_config(toml)
            .with_shared_mcp(shared.clone())
            .with_account_binding(super::bound_to("personal-test"));
        let root = engine.project_root().expect("project root");
        let set = engine.mcp_tools(&root).await.expect("MCP scope");
        // #12975: a handshake probe; `list_tasks` is a read in every scope.
        if tool_names(&build_registry(home, &set, AskOrigin::Cli, "ta-ask:test").registry)
            .contains(&LIST_TASKS.to_string())
        {
            return engine;
        }
        shared.reset();
    }
    panic!("the fixture server never finished its handshake");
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

/// Every `t-<digits>` token in `answer`.
fn task_ids(answer: &str) -> Vec<&str> {
    answer
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| {
            w.starts_with("t-") && w.len() > 2 && w[2..].chars().all(|c| c.is_ascii_digit())
        })
        .collect()
}

/// The answer the model copies from history: stale title, invented id.
fn from_history() -> String {
    format!("The first open task title is \"{STALE_TITLE}\" and its ID is \"{INVENTED_ID}\"")
}

/// REGRESSION (#12830, criteria 1, 4 and 5): after the four replayed turns a
/// question naming `list_tasks` is read by the engine before the model runs.
/// The model never calls a tool and answers from history; the first request
/// already holds the read, and the final answer carries the fixture's id and
/// title, not the stale or invented ones. The turn log keeps neither.
#[cfg(unix)]
#[tokio::test]
async fn the_engine_reads_a_named_tool_before_a_model_that_never_calls_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let llm = Arc::new(Scripted::new(vec![text(&from_history())]));
    let answer = ready(&home, &llm, &toml).await.ask(QUESTION).await;
    assert_eq!(
        call_count(&calls),
        1,
        "the engine read the connector: {answer:?}"
    );
    let answer = answer.expect("the ask answers");

    assert!(answer.contains(FIXTURE_ID), "current id: {answer}");
    assert!(answer.contains(FIXTURE_TITLE), "current title: {answer}");
    assert!(!answer.contains(STALE_TITLE), "stale title: {answer}");
    assert!(!answer.contains(INVENTED_ID), "invented id: {answer}");
    let requests = llm.requests();
    assert_eq!(requests.len(), 1, "one model request, no corrective turn");
    let messages = &requests[0].messages;
    let last = messages.last().expect("a message");
    assert_eq!(last.role, "tool", "the read is the newest message");
    let read = last.content.clone().unwrap_or_default();
    assert!(
        read.contains(FIXTURE_ID),
        "the first request holds the read: {read}"
    );
    let replayed = messages
        .iter()
        .filter(|m| m.role == "assistant" && m.content.is_some())
        .count();
    assert_eq!(replayed, SEED.len(), "the seed turns were replayed");
    let system = messages[0].content.clone().unwrap_or_default();
    assert!(
        system.contains("Earlier turns are a record of what was said then"),
        "the system prompt says replayed turns are not live state: {system}"
    );
    let logged = TurnLog::for_home(&home).load().expect("load").turns;
    let kept = &logged.last().expect("the turn was logged").answer;
    assert!(!kept.contains(INVENTED_ID), "the log kept the id: {kept}");
}

/// REGRESSION (#12830, criterion 5): an answer that uses the engine read is
/// returned byte for byte.
#[cfg(unix)]
#[tokio::test]
async fn a_compliant_answer_after_the_engine_read_is_kept_byte_for_byte() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let reply = format!("The first open task is \"{FIXTURE_TITLE}\" with ID `{FIXTURE_ID}`.");
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    let answer = ready(&home, &llm, &toml).await.ask(QUESTION).await;
    assert_eq!(call_count(&calls), 1, "the engine read: {answer:?}");
    assert_eq!(answer.expect("the ask answers"), reply);
    assert_eq!(llm.requests().len(), 1);
}

/// REGRESSION (#12830, criterion 2): after the engine read the model names
/// the returned task and also an id the read never returned. The returned
/// title and id stay; no id appears that the tool did not return.
#[cfg(unix)]
#[tokio::test]
async fn every_task_id_in_the_answer_comes_from_this_turns_tool_result() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let llm = Arc::new(Scripted::new(vec![text(&format!(
        "The first open task title is \"{FIXTURE_TITLE}\" and its ID is {FIXTURE_ID}. \
         The task with ID t-940 is also open."
    ))]));
    let answer = ready(&home, &llm, &toml).await.ask(QUESTION).await;
    assert_eq!(
        call_count(&calls),
        1,
        "list_tasks was read once: {answer:?}"
    );
    let answer = answer.expect("the ask answers");
    assert!(
        answer.contains(FIXTURE_ID),
        "the returned id stays: {answer}"
    );
    assert!(
        answer.contains(FIXTURE_TITLE),
        "the returned title stays: {answer}"
    );
    for id in task_ids(&answer) {
        assert_eq!(id, FIXTURE_ID, "an id the tool did not return: {answer}");
    }
}

/// REGRESSION (#12830 review, HIGH 1): an unlabelled list answer from
/// history, holding nothing the engine read returned, is replaced by the
/// read itself.
#[cfg(unix)]
#[tokio::test]
async fn an_unlabelled_list_answer_from_history_is_not_passed_off_as_live() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let list =
        "Your open tasks:\n\n- FAKE-INVENTED-0002 return exhibit badge\n- P15 renew studio card";
    let llm = Arc::new(Scripted::new(vec![text(list)]));
    let answer = ready(&home, &llm, &toml).await.ask(QUESTION).await;
    assert_eq!(call_count(&calls), 1, "the engine read: {answer:?}");
    let answer = answer.expect("the ask answers");
    for stale in ["FAKE-INVENTED-0002", "P15", STALE_TITLE] {
        assert!(!answer.contains(stale), "{stale} passed: {answer}");
    }
    assert!(
        answer.contains("`list_tasks` returned just now"),
        "{answer}"
    );
    assert!(answer.contains(FIXTURE_ID), "{answer}");
}

/// REGRESSION (#12830 review, HIGH 2): an id that is only a prefix of the
/// returned one (`t-73` against `t-731`) is not backed by it.
#[cfg(unix)]
#[tokio::test]
async fn a_prefix_of_a_returned_id_is_not_backed_by_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, _calls) = fixture(tmp.path(), false);
    let llm = Arc::new(Scripted::new(vec![text(&format!(
        "The first open task title is \"{FIXTURE_TITLE}\" and its ID is t-73."
    ))]));
    let answer = ready(&home, &llm, &toml)
        .await
        .ask(QUESTION)
        .await
        .expect("the ask answers");
    assert!(
        task_ids(&answer).is_empty(),
        "t-73 is not the returned id: {answer}"
    );
    assert!(answer.contains(FIXTURE_TITLE), "{answer}");
}

/// REGRESSION (#12830 review, HIGH 3): an ordinary question, with the task
/// connector registered, gets no engine read and its answer, which labels a
/// title and an id, comes back byte for byte.
#[cfg(unix)]
#[tokio::test]
async fn a_non_task_answer_is_left_byte_identical() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let reply = "The book title is \"Dune\" and its catalogue ID is 7.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    let answer = ready(&home, &llm, &toml)
        .await
        .ask("What is the title of the book I mentioned, and its catalogue ID?")
        .await
        .expect("the ask answers");
    assert_eq!(answer, reply);
    assert_eq!(llm.requests().len(), 1, "no corrective turn");
    assert_eq!(call_count(&calls), 0, "no engine read");
}

/// Natural live-state task questions that name no tool (#12850).
const NATURAL_QUESTIONS: &[&str] = &[
    "What is my first open task?",
    "What is on my task list now?",
    "Is the task \"Collect saffron tickets\" still open?",
];

/// REGRESSION (#12850, criterion 1): after the four replayed turns a natural
/// live-state task question, naming no tool, gets exactly one engine read of
/// the registered task connector before a model that never calls a tool. The
/// first request already holds the read as its newest message, and the
/// answer keeps neither the stale title nor the invented id.
#[cfg(unix)]
#[tokio::test]
async fn a_natural_live_state_question_triggers_one_engine_read() {
    for question in NATURAL_QUESTIONS {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(&from_history())]));
        let answer = ready(&home, &llm, &toml).await.ask(question).await;
        assert_eq!(
            call_count(&calls),
            1,
            "{question:?}: one engine read: {answer:?}"
        );
        let answer = answer.expect("the ask answers");
        assert!(
            !answer.contains(STALE_TITLE),
            "{question:?}: stale title: {answer}"
        );
        assert!(
            !answer.contains(INVENTED_ID),
            "{question:?}: invented id: {answer}"
        );
        let requests = llm.requests();
        assert_eq!(requests.len(), 1, "{question:?}: one model request");
        let last = requests[0].messages.last().expect("a message");
        assert_eq!(last.role, "tool", "{question:?}: the read is the newest");
        let read = last.content.clone().unwrap_or_default();
        assert!(
            read.contains(FIXTURE_ID),
            "{question:?}: the first request holds the read: {read}"
        );
    }
}

/// `typed` exactly as the chat server sends it to the console: `typed`, then
/// the text the server added in `prototype/chat/fixtures/window_ask.json`.
/// `test_request_note.py` holds the server to the same file, so a change to
/// the server's wording turns that test or the tests using this one red.
pub(super) fn as_window_sends(typed: &str) -> String {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("prototype/chat/fixtures/window_ask.json");
    let raw = std::fs::read_to_string(&path).expect("read window_ask.json");
    let ask: serde_json::Value = serde_json::from_str(&raw).expect("window_ask.json is JSON");
    let sent = ask["sent"].as_str().expect("sent");
    let added = sent
        .strip_prefix(ask["typed"].as_str().expect("typed"))
        .expect("the sent question starts with the typed one");
    assert!(!added.is_empty(), "the server adds text to the question");
    format!("{typed}{added}")
}

/// REGRESSION (#12850, web chat): a natural live-state task question sent by
/// the chat server, its added text included, gets exactly one engine read,
/// as the same question does through `ta ask`; the model still gets the
/// added text, so it can name the thread.
#[cfg(unix)]
#[tokio::test]
async fn a_natural_question_from_web_chat_triggers_one_engine_read() {
    for typed in NATURAL_QUESTIONS {
        let question = as_window_sends(typed);
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(&from_history())]));
        let answer = ready(&home, &llm, &toml).await.ask(&question).await;
        assert_one_read(&question, answer, &calls, &llm);
        let asked = llm.requests()[0]
            .messages
            .iter()
            .any(|m| m.role == "user" && m.content.as_deref() == Some(question.as_str()));
        assert!(asked, "{typed:?}: the model gets the naming request");
    }
}

/// REGRESSION (#12850, web chat): when the engine read replaces an answer
/// that ignored it, nothing of that answer is returned, its thread-name line
/// included: the line could carry a stale title, a stale id or a wrong count
/// into the stored thread name.
#[cfg(unix)]
#[tokio::test]
async fn a_replaced_web_answer_leaves_no_stale_thread_name() {
    for reply in [
        "Return exhibit badge is next.\n\nthread-name: Return exhibit badge",
        "P14 return exhibit badge\n\nthread-name: P14 return exhibit badge",
        "You have three overdue tasks.\n\nthread-name: Three overdue tasks",
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let question = as_window_sends("What is on my task list now?");
        let answer = ready(&home, &llm, &toml).await.ask(&question).await;
        assert_eq!(call_count(&calls), 1, "one engine read: {answer:?}");
        let answer = answer.expect("the ask answers");
        assert!(answer.contains(FIXTURE_ID), "the read: {answer}");
        let lower = answer.to_lowercase();
        for stale in [STALE_TITLE, "p14", "three overdue", "thread-name:"] {
            assert!(!lower.contains(stale), "{reply:?}: {stale:?} in: {answer}");
        }
    }
}

/// #12850: a web answer that uses the engine read is returned byte for byte,
/// its closing thread-name line included, so the reply names the thread.
#[cfg(unix)]
#[tokio::test]
async fn a_web_answer_using_the_read_keeps_its_thread_name_line() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let reply = format!(
        "The first open task is \"{FIXTURE_TITLE}\" with ID `{FIXTURE_ID}`.\n\n\
         thread-name: Task list check"
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    let question = as_window_sends("What is my first open task?");
    let answer = ready(&home, &llm, &toml).await.ask(&question).await;
    assert_eq!(call_count(&calls), 1, "one engine read: {answer:?}");
    assert_eq!(answer.expect("the ask answers"), reply);
}

/// #12850: the owner's own request to reply, write or draft starts no task
/// read in web chat either.
#[cfg(unix)]
#[tokio::test]
async fn a_web_request_to_reply_or_write_reads_no_task_connector() {
    for typed in [
        "Can you reply to my boss about my open tasks?",
        "Please write my boss a note on my open tasks.",
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text("Which of them should it name?")]));
        let answer = ready(&home, &llm, &toml)
            .await
            .ask(&as_window_sends(typed))
            .await;
        assert_eq!(call_count(&calls), 0, "{typed:?}: no read: {answer:?}");
        answer.expect("the ask answers");
        assert_eq!(llm.requests().len(), 1, "{typed:?}: one model request");
    }
}

/// REGRESSION (#12850, criterion 2): with the task connector registered and
/// the seed replayed, recap, drafting and write questions get no task read;
/// the model's answer comes back byte for byte after one request.
#[cfg(unix)]
#[tokio::test]
async fn recap_and_draft_questions_read_no_task_connector() {
    for (question, reply) in [
        (
            "Summarise my emails above.",
            "You mentioned two emails: one about the badge, one about the card.",
        ),
        (
            "Draft an email to my boss about my open tasks.",
            "Hi, here is where my open tasks stand: the badge is returned.",
        ),
        (
            "What did I say about my tasks earlier?",
            "You said the badge was returned and the card was next.",
        ),
        (
            "Add a task to refill the amber spool tomorrow.",
            "Which task list should it go on?",
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ready(&home, &llm, &toml).await.ask(question).await;
        assert_eq!(call_count(&calls), 0, "{question:?}: no read: {answer:?}");
        assert_eq!(answer.expect("the ask answers"), reply, "{question:?}");
        let requests = llm.requests();
        assert_eq!(requests.len(), 1, "{question:?}: one model request");
        assert!(
            requests[0].messages.iter().all(|m| !m
                .content
                .as_deref()
                .unwrap_or_default()
                .contains(FIXTURE_ID)),
            "{question:?}: no task read in the request"
        );
    }
}

/// Advice and planning questions about tasks (#13031). The first is the
/// issue's example; the rest held every row of the #12850 rule.
const ADVICE_QUESTIONS: &[&str] = &[
    "How should I prioritise my tasks?",
    "What is the best way to prioritise my tasks?",
    "Any tips for organising my open tasks?",
    "Can you help me plan my tasks for the week?",
    // #13031 fix round: replaces "What order should I tackle my tasks in?",
    // a live read once `should` left the advice words.
    "What is a good strategy for my open tasks?",
];

/// #13031 ruling: a which-task question keeps the forced read.
const WHICH_TASK_QUESTION: &str = "Which of my open tasks should I do first?";

/// The model's advice: it names no value the fixture's `list_tasks` returns.
const ADVICE_REPLY: &str =
    "Start with whatever has a deadline this week, then group the quick ones together.";

/// `engine` running its asks as an event-origin turn in an event thread, as
/// the daemon runs one (#12453 M24).
fn as_event(engine: AskEngine) -> AskEngine {
    engine
        .with_thread(Some(ThreadRef {
            origin: Origin::Event,
            key: "gmail-m0013".into(),
        }))
        .with_origin(Some(AskOrigin::Event))
}

/// Assert one advice ask returned the model's answer byte for byte, read no
/// task connector and made one model request that holds no task read.
fn assert_advice_kept(
    question: &str,
    answer: Result<String, AskError>,
    calls: &Path,
    llm: &Scripted,
) {
    assert_eq!(
        answer.expect("the ask answers"),
        ADVICE_REPLY,
        "{question:?}: the model's answer, not the task list"
    );
    assert_eq!(call_count(calls), 0, "{question:?}: no task read");
    let requests = llm.requests();
    assert_eq!(requests.len(), 1, "{question:?}: one model request");
    assert!(
        requests[0].messages.iter().all(|m| !m
            .content
            .as_deref()
            .unwrap_or_default()
            .contains(FIXTURE_ID)),
        "{question:?}: no task read in the request"
    );
}

/// REGRESSION (#13031, criterion 1): with the task connector registered and
/// the seed replayed, an advice or planning question about tasks keeps the
/// model's answer byte for byte; the task list never replaces it.
#[cfg(unix)]
#[tokio::test]
async fn an_advice_question_about_tasks_keeps_the_models_answer() {
    for question in ADVICE_QUESTIONS {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(ADVICE_REPLY)]));
        let answer = ready(&home, &llm, &toml).await.ask(question).await;
        assert_advice_kept(question, answer, &calls, &llm);
    }
}

/// REGRESSION (#13031, criterion 3): an event-origin turn in an event thread
/// keeps the model's answer to an advice question, as an ask-path turn does.
#[cfg(unix)]
#[tokio::test]
async fn an_event_turn_keeps_the_answer_to_an_advice_question() {
    for question in ADVICE_QUESTIONS {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(ADVICE_REPLY)]));
        let engine = as_event(ready(&home, &llm, &toml).await);
        let answer = engine.ask(question).await;
        assert_advice_kept(question, answer, &calls, &llm);
    }
}

/// Assert one live-state ask made exactly one engine read, kept no invented
/// id, and made one model request whose newest message is the read.
fn assert_one_read(question: &str, answer: Result<String, AskError>, calls: &Path, llm: &Scripted) {
    assert_eq!(
        call_count(calls),
        1,
        "{question:?}: one engine read: {answer:?}"
    );
    let answer = answer.expect("the ask answers");
    assert!(
        !answer.contains(INVENTED_ID),
        "{question:?}: invented id: {answer}"
    );
    let requests = llm.requests();
    assert_eq!(requests.len(), 1, "{question:?}: one model request");
    let last = requests[0].messages.last().expect("a message");
    assert_eq!(last.role, "tool", "{question:?}: the read is the newest");
    let read = last.content.clone().unwrap_or_default();
    assert!(
        read.contains(FIXTURE_ID),
        "{question:?}: the first request holds the read: {read}"
    );
}

/// REGRESSION (#13031, criterion 3): an event-origin turn in an event thread
/// gets the same one engine read for a live-state task question as an
/// ask-path turn, the which-task question included; the first request holds
/// the read as its newest message.
#[cfg(unix)]
#[tokio::test]
async fn an_event_turn_reads_once_for_a_live_task_question() {
    for question in NATURAL_QUESTIONS.iter().chain(&[WHICH_TASK_QUESTION]) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let (toml, calls) = fixture(tmp.path(), false);
        let llm = Arc::new(Scripted::new(vec![text(&from_history())]));
        let engine = as_event(ready(&home, &llm, &toml).await);
        let answer = engine.ask(question).await;
        assert_one_read(question, answer, &calls, &llm);
    }
}

/// REGRESSION (#13031 ruling, criterion 2): on the ask path a which-task
/// question ("which of my open tasks should I do first?") keeps exactly one
/// forced read; it is not an advice question.
#[cfg(unix)]
#[tokio::test]
async fn a_which_task_question_keeps_the_forced_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), false);
    let llm = Arc::new(Scripted::new(vec![text(&from_history())]));
    let answer = ready(&home, &llm, &toml)
        .await
        .ask(WHICH_TASK_QUESTION)
        .await;
    assert_one_read(WHICH_TASK_QUESTION, answer, &calls, &llm);
}
/// REGRESSION (#12830 review, HIGH 3): an unbacked id is replaced only at its
/// own span; the same id inside a fenced code block is left untouched.
#[cfg(unix)]
#[tokio::test]
async fn a_fenced_code_block_is_left_untouched() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, _calls) = fixture(tmp.path(), false);
    let code = "```\nfilter: status != done && id != t-940\n```";
    let llm = Arc::new(Scripted::new(vec![text(&format!(
        "The first open task is {FIXTURE_ID}. The task with ID t-940 is also open.\n\n{code}"
    ))]));
    let answer = ready(&home, &llm, &toml)
        .await
        .ask(QUESTION)
        .await
        .expect("the ask answers");
    assert!(answer.contains(code), "the code block changed: {answer}");
    assert!(!answer.contains("ID t-940"), "the claim stayed: {answer}");
    assert!(answer.contains(FIXTURE_ID), "{answer}");
}

/// REGRESSION (#12830 review): with NO task connector registered, a recap or
/// drafting question that mentions tasks or email returns the model's answer
/// byte for byte, with one model request and no "cannot read" reply.
#[tokio::test]
async fn a_recap_or_draft_without_a_connector_keeps_the_models_answer() {
    for (question, reply) in [
        (
            "Draft an email to my boss about my open tasks.",
            "Hi, here is where my open tasks stand: the badge is returned.",
        ),
        (
            "Summarise my emails above.",
            "You mentioned two emails: one about the badge, one about the card.",
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = seeded(&tmp);
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = AskEngine::new(home, llm.clone())
            .with_mcp_config(super::empty_servers(&tmp))
            .ask(question)
            .await
            .expect("the ask answers");
        assert_eq!(answer, reply, "{question:?}");
        assert_eq!(llm.requests().len(), 1, "{question:?}: no corrective turn");
    }
}

/// REGRESSION (#12830, criterion 6): when the engine read fails, or the
/// named connector is not configured, the answer says so plainly, gives no
/// task id or title, and no model request is made.
#[cfg(unix)]
#[tokio::test]
async fn an_unavailable_or_failing_connector_is_reported_plainly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, calls) = fixture(tmp.path(), true);
    let llm = Arc::new(Scripted::new(vec![]));
    let failed = ready(&home, &llm, &toml).await.ask(QUESTION).await;
    assert_eq!(
        call_count(&calls),
        1,
        "the failing read was made: {failed:?}"
    );
    let failed = failed.expect("the ask answers");
    assert_eq!(llm.requests().len(), 0, "failing: no model request");

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let llm = Arc::new(Scripted::new(vec![]));
    let unavailable = AskEngine::new(home, llm.clone())
        .with_mcp_config(super::empty_servers(&tmp))
        .ask(QUESTION)
        .await
        .expect("the ask answers");
    assert_eq!(llm.requests().len(), 0, "unavailable: no model request");

    for (case, answer, why) in [
        ("failing", &failed, "failed"),
        ("unavailable", &unavailable, "no tool"),
    ] {
        assert!(
            !answer.contains(STALE_TITLE),
            "{case}: stale title: {answer}"
        );
        assert!(
            !answer.contains(INVENTED_ID),
            "{case}: invented id: {answer}"
        );
        assert!(task_ids(answer).is_empty(), "{case}: an id: {answer}");
        assert!(
            answer.contains("cannot read live state") && answer.contains(why),
            "{case}: must say why plainly: {answer}"
        );
    }
}

/// REGRESSION (#12830, criterion 3): each tool call of an ask is logged with
/// its name, its server and whether it succeeded, and the engine read logs
/// its own line; no line carries arguments or result text. The subscriber is
/// the test thread's default; the current-thread runtime runs the ask there.
/// A second live dispatcher keeps `tracing` from computing a callsite's
/// interest from another thread's default alone: with exactly one
/// registered dispatcher, a sibling test that hits the callsite first caches
/// "never" for every thread.
#[cfg(unix)]
#[tokio::test]
async fn each_tool_call_is_logged_with_name_server_and_outcome() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, _calls) = fixture(tmp.path(), false);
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
        // An empty query is an `okg_search` error.
        tool_call("okg_search", json!({ "query": "" })),
        text(&format!("The first open task is {FIXTURE_ID}.")),
    ]));
    ready(&home, &llm, &toml)
        .await
        .ask(QUESTION)
        .await
        .expect("the ask answers");

    let out = capture.contents();
    for line in [
        // #13138: a gworkspace call names the account it ran as, after scoping.
        "ask: tool call name=mcp__gworkspace__list_tasks server=gworkspace result=ok account=personal-test\n",
        "ask: engine read tool=mcp__gworkspace__list_tasks result=ok",
        // #13138: a call that is not gworkspace names no account.
        "ask: tool call name=okg_search server=ta result=error\n",
        "ask: tool calls=2",
    ] {
        assert!(out.contains(line), "missing `{line}` in: {out}");
    }
    assert!(
        !out.contains(FIXTURE_TITLE),
        "a log line carried result text: {out}"
    );
}

/// #13773: a `time_overlap` call logs a detail line with its arguments and
/// result; a refused call logs its error and never its unvalidated text.
#[tokio::test]
async fn a_time_overlap_call_logs_its_arguments_and_result() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let (toml, _calls) = fixture(tmp.path(), false);
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    let candidate = json!({"start": "2026-12-22T11:20:00Z", "end": "2026-12-22T11:35:00Z"});
    let answer = || text(&format!("The first open task is {FIXTURE_ID}."));
    // The second ask's call is refused: its typed text is never logged.
    let refused =
        json!({ "candidate": {"start": "Saffron ledger memo", "end": "2026-12-22T11:35:00Z"} });
    for args in [json!({ "candidate": candidate }), refused] {
        let llm = Arc::new(Scripted::new(vec![
            tool_call("time_overlap", args),
            answer(),
        ]));
        ready(&home, &llm, &toml)
            .await
            .ask(QUESTION)
            .await
            .expect("the ask answers");
    }

    let out = capture.contents();
    for line in [
        "ask: tool call name=time_overlap server=ta result=ok\n",
        "ask: tool call detail name=time_overlap args={\"candidate\":{\"end\":\"2026-12-22T11:35:00Z\",\"start\":\"2026-12-22T11:20:00Z\"}} result={",
        "\"duration_minutes\":15",
        "ask: tool call name=time_overlap server=ta result=error\n",
        "ask: tool call detail name=time_overlap result=time_overlap: `candidate.start` is not a time",
    ] {
        assert!(out.contains(line), "missing `{line}` in: {out}");
    }
    assert!(
        !out.contains("Saffron ledger memo"),
        "a refused call's text was logged: {out}"
    );
    // No other tool gets a detail line.
    assert!(
        !out.contains("tool call detail name=mcp__"),
        "a connector call logged a detail line: {out}"
    );
}

/// REGRESSION (#12830 review): an engine read whose `tools/call` never
/// answers is bounded by the ask's `timeout_secs`; the ask returns the
/// failed reply with no model request. The test bounds itself at 20 s so a
/// hang fails instead of stalling the suite.
#[cfg(unix)]
#[tokio::test]
async fn a_hung_engine_read_is_bounded_by_the_ask_timeout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = seeded(&tmp);
    let mut config = std::fs::read_to_string(home.config_path()).expect("config");
    config.push_str("\n[ask]\ntimeout_secs = 1\n");
    std::fs::write(home.config_path(), config).expect("write config");
    let (toml, calls) = fixture_with(tmp.path(), None);
    let llm = Arc::new(Scripted::new(vec![]));
    let engine = ready(&home, &llm, &toml).await;
    let bounded =
        tokio::time::timeout(std::time::Duration::from_secs(20), engine.ask(QUESTION)).await;
    let answer = bounded
        .expect("the ask hung past 20 s")
        .expect("the ask answers");
    assert_eq!(call_count(&calls), 1, "the read was sent");
    assert_eq!(llm.requests().len(), 0, "no model request");
    assert!(
        answer.contains("cannot read live state") && answer.contains("failed"),
        "{answer}"
    );
    assert!(task_ids(&answer).is_empty(), "{answer}");
}
