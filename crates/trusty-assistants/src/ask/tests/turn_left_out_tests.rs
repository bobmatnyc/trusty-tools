//! Which plain-ask turns the turn log keeps (#13309).
//!
//! Why: a plain ask whose Slack call failed (08:43Z) was appended to
//! `ask-turns.jsonl`; replay and recall fed it into the next two Slack asks,
//! which made no tool call and copied the failure answer. A turn the claim
//! guard qualified (09:57Z) was kept the same way.
//! What: real plain asks through [`AskEngine`] with a scripted model. A turn
//! with a failed tool call, or whose answer the guard gave its no-Slack line,
//! is answered but not logged; a turn with a successful call and an answer
//! the guard left alone is logged, and so is a failed turn at an open write
//! proposal, so the owner's yes still matches it. A failure that a later call
//! of the same tool recovers does not count, and neither does the engine's
//! own connector read: only a model-issued call that stays failed does. A
//! thread turn of either kind stays in its thread file but is never replayed.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::approval::{ApprovalCtx, AskTurn, propose};
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::threads::{TurnState, thread_id};
use crate::ask::{
    ABOUT_ME_TOOL_NAME, AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef, ThreadStore,
    TurnLog, TurnRecord,
};
use crate::assistants::AssistantHome;
use crate::handoff::architect::ask_thread_id;

/// The 08:43Z archived turn (#13309): its Slack search failed with
/// `invalid_arguments`.
const FAILED_Q: &str = "Search Slack for messages about release in the last 7 days and list \
     each with its permalink.";
const FAILED_A: &str = "I can't retrieve them: Slack's search API returned `invalid_arguments` \
     for both filtered and unfiltered searches, so I have no messages or permalinks to list.";

/// The 09:57Z archived turn (#13309): a Slack count with no tool call, which
/// the claim guard qualifies.
const GUARDED_Q: &str = "Search Slack for messages containing the word update in the last 7 \
     days and tell me how many you found.";
const GUARDED_A: &str =
    "Slack search returned 0 messages containing \"update\" from the last 7 days.";

/// The claim guard's no-Slack line (#13309, pinned user text).
const NO_SLACK: &str =
    "No Slack tool ran successfully in this turn; nothing in this reply came from Slack.";

/// An `okg_search` call that fails: an empty query is an error.
fn failing_call() -> trusty_code::llm::ChatResponse {
    tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "" }))
}

/// One plain owner ask of `question` on `home`, the model replying with
/// `script`; the answer.
async fn plain_ask(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    question: &str,
    script: Vec<trusty_code::llm::ChatResponse>,
) -> String {
    AskEngine::new(home.clone(), Arc::new(Scripted::new(script)))
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(question)
        .await
        .expect("the ask answers")
}

/// The questions `home`'s turn log holds, oldest first.
fn logged(home: &AssistantHome) -> Vec<String> {
    TurnLog::for_home(home)
        .read()
        .expect("turn log")
        .into_iter()
        .map(|t| t.question)
        .collect()
}

/// Why: #13309 — the 08:43Z turn (a failed Slack call) and the 09:57Z turn
/// (no call, the guard's no-Slack line) were replayed into later Slack asks.
/// A failed call alone, with an answer the guard leaves alone, is left out
/// too. Each owner still gets the answer.
#[tokio::test]
async fn a_failed_call_or_a_slack_qualified_answer_is_not_logged() {
    let cases = [
        ("08:43Z", FAILED_Q, vec![failing_call(), text(FAILED_A)]),
        ("09:57Z", GUARDED_Q, vec![text(GUARDED_A)]),
        (
            "failed call only",
            "Find my notes about the release.",
            vec![failing_call(), text("I found no notes about the release.")],
        ),
    ];
    for (case, question, script) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let answer = plain_ask(&home, &tmp, question, script).await;
        assert!(!answer.trim().is_empty(), "{case}: no answer");
        if case == "09:57Z" {
            assert!(answer.ends_with(NO_SLACK), "{case}: {answer}");
        }
        assert!(
            logged(&home).is_empty(),
            "{case}: the turn was logged: {:?}",
            logged(&home)
        );
    }
}

/// Why: #13309 — only a failed or qualified turn is left out: a successful
/// call and an answer the guard leaves alone are logged and replayed.
#[tokio::test]
async fn a_successful_call_and_an_unqualified_answer_is_logged() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let question = "Find my notes about the release.";
    let reply = "Your notes say nothing about the release yet.";
    let script = vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "release" })),
        text(reply),
    ];
    let answer = plain_ask(&home, &tmp, question, script).await;
    assert_eq!(answer, reply);
    assert_eq!(logged(&home), [question]);
}

/// Why: #13309 — leaving a turn out must not move a write proposal's
/// owner-turn position. The proposing turn and the turn right after it are
/// logged even when a call failed, so the owner's next yes still matches.
#[tokio::test]
async fn a_failed_turn_at_an_open_proposal_is_still_logged() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let hook_home = home.clone();
    let reply = text("The draft is ready for your approval.");
    let llm = Scripted::new(vec![failing_call(), reply]).on_call(move || {
        let ctx = ApprovalCtx {
            home: hook_home.path().to_path_buf(),
            instance: hook_home.id().as_str().to_string(),
            turn: AskTurn::current_or(ask_thread_id(hook_home.id())),
            account: "ada@example.com".to_string(),
        };
        let payload = json!({ "to": ["bob@example.com"], "subject": "Lunch" });
        propose(&ctx, SEND_MAIL_KIND, &payload).expect("proposed in the turn");
    });
    let proposing = "Email bob about lunch";
    AskEngine::new(home.clone(), Arc::new(llm))
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(proposing)
        .await
        .expect("the ask answers");
    assert_eq!(logged(&home), [proposing]);

    let interrupting = "Find my notes about the release.";
    let script = vec![failing_call(), text("I found no notes about the release.")];
    plain_ask(&home, &tmp, interrupting, script).await;
    assert_eq!(logged(&home), [proposing, interrupting]);
}

/// Why: #13309 — a failed call that a later call of the same tool recovers
/// leaves the answer built on that later success, so the turn is logged; a
/// failure no later call of that tool recovers still leaves it out, whatever
/// other tool succeeded after it.
#[tokio::test]
async fn a_failure_recovered_by_the_same_tool_is_logged() {
    let question = "Find my notes about the release.";
    let reply = "Your notes say nothing about the release yet.";
    let recovered = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "release" }));
    let other = tool_call(ABOUT_ME_TOOL_NAME, json!({}));
    let cases = [
        ("same tool recovers", recovered, true),
        ("another tool succeeds", other, false),
    ];
    for (case, then, kept) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let script = vec![failing_call(), then, text(reply)];
        let answer = plain_ask(&home, &tmp, question, script).await;
        assert!(!answer.trim().is_empty(), "{case}: no answer");
        let expected: Vec<&str> = if kept { vec![question] } else { vec![] };
        assert_eq!(logged(&home), expected, "{case}");
    }
}

/// Why: #13309 criterion 2 — a log written before this fix still holds the
/// 08:43Z failed turn and the 09:57Z qualified turn, and replay feeds both
/// to the next ask. An answer that copies the replayed failure with no call
/// gets the no-Slack line and is not logged, so the history does not grow;
/// a tool the model calls after the same replay is offered and runs.
/// What: a fixture history of both archived turns, then two plain asks.
#[tokio::test]
async fn a_replayed_failed_turn_adds_no_turn_and_suppresses_no_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let log = TurnLog::for_home(&home);
    for (question, answer) in [(FAILED_Q, FAILED_A), (GUARDED_Q, GUARDED_A)] {
        log.append(&TurnRecord::now(question, answer))
            .expect("fixture turn");
    }

    // The model copies the replayed failure and makes no call.
    let copied = plain_ask(&home, &tmp, GUARDED_Q, vec![text(FAILED_A)]).await;
    assert!(copied.contains("invalid_arguments"), "{copied}");
    assert!(copied.ends_with(NO_SLACK), "{copied}");
    assert_eq!(logged(&home), [FAILED_Q, GUARDED_Q]);

    // After the same replay the model calls an offered tool, and it runs.
    let question = "Find my notes about the release.";
    let reply = "Your notes say nothing about the release yet.";
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "release" })),
        text(reply),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(question)
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let first = &requests[0];
    assert!(
        first
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains("invalid_arguments")),
        "the failed turn was replayed"
    );
    assert!(
        first
            .tools
            .iter()
            .flatten()
            .any(|t| t.function.name == OKG_SEARCH_TOOL_NAME),
        "the tool was offered"
    );
    assert_eq!(
        requests.len(),
        2,
        "the call ran and its result reached the model"
    );
    assert_eq!(answer, reply);
    assert_eq!(logged(&home), [FAILED_Q, GUARDED_Q, question]);
}

/// The Architect thread of `key`.
fn architect(key: &str) -> ThreadRef {
    ThreadRef {
        origin: Origin::Architect,
        key: key.into(),
    }
}

/// Why: #13309 — a thread turn whose call failed, or whose reply got the
/// no-Slack line, settled `done` and was replayed into the thread's later
/// turns. It stays in the thread file with its reply, but no later turn
/// replays it; a turn the guard left alone is replayed as before.
/// What: one thread ask, then a fixture `failed` second turn appended to the
/// file so `begin` re-runs it with history; the re-run's first model request
/// holds the first question only when the first turn was kept.
#[tokio::test]
async fn a_left_out_thread_turn_is_shown_but_never_replayed() {
    let kept_q = "Find my notes about the release.";
    let kept = vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "release" })),
        text("Your notes say nothing about the release yet."),
    ];
    let cases = [
        (
            "08:43Z",
            FAILED_Q,
            vec![failing_call(), text(FAILED_A)],
            false,
        ),
        ("09:57Z", GUARDED_Q, vec![text(GUARDED_A)], false),
        ("kept", kept_q, kept, true),
    ];
    let next = "Unblock the deploy.";
    for (case, question, script, replayed) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let thread = architect("d-13309");
        let first = AskEngine::new(home.clone(), Arc::new(Scripted::new(script)))
            .with_mcp_config(empty_servers(&tmp))
            .with_thread(Some(thread.clone()))
            .ask(question)
            .await
            .expect("the first turn answers");
        let store = ThreadStore::for_home(&home);
        let shown = store.load(&thread).expect("thread").expect("thread file");
        assert_eq!(shown.turns[0].state, TurnState::Done, "{case}");
        assert_eq!(
            shown.turns[0].reply.as_deref(),
            Some(first.as_str()),
            "{case}: the reply is still shown"
        );

        // Fixture: a second turn left `failed`, which `begin` re-runs.
        let path = store.path_of(&thread_id(thread.origin, &thread.key));
        let raw = std::fs::read(&path).expect("thread file");
        let mut file: serde_json::Value = serde_json::from_slice(&raw).expect("thread json");
        file["turns"].as_array_mut().expect("turns").push(json!({
            "turn_id": "turn_2",
            "text": next,
            "at": "2026-12-11T09:58:00Z",
            "reply": null,
            "state": "failed",
            "error": "fixture",
        }));
        let body = serde_json::to_vec_pretty(&file).expect("encode");
        std::fs::write(&path, body).expect("fixture turn");

        let llm = Arc::new(Scripted::new(vec![text(
            "Blocker: the deploy key expired.",
        )]));
        AskEngine::new(home.clone(), llm.clone())
            .with_mcp_config(empty_servers(&tmp))
            .with_thread(Some(thread.clone()))
            .ask(next)
            .await
            .expect("the second turn answers");
        let requests = llm.requests();
        let saw = requests[0]
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains(question));
        assert_eq!(saw, replayed, "{case}: the first turn replayed: {saw}");
    }
}

/// What a failing fixture `list_tasks` returns, in-band.
#[cfg(unix)]
const TASKS_FAILED: &str =
    r#""content":[{"type":"text","text":"task backend unavailable"}],"isError":true"#;

/// Why: #13309 — the engine's own `list_tasks` read is not a model call. When
/// it fails no model runs and the answer is the engine's fixed
/// `failed_reply`, which states only that this turn's read failed, so the
/// turn is logged. The same failed `list_tasks` issued by the model still
/// leaves its turn out.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_engine_read_alone_is_logged_but_a_failed_model_call_is_not() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (toml, _calls) = super::live_state_tests::fixture_with(tmp.path(), Some(TASKS_FAILED));
    let llm = Arc::new(Scripted::new(vec![]));
    let engine = super::live_state_tests::ready(&home, &llm, &toml).await;
    let read = "Check my tasks via list_tasks and tell me the first open task.";
    let answer = engine.ask(read).await.expect("the ask answers");
    assert!(answer.contains("cannot read live state"), "{answer}");
    assert_eq!(llm.requests().len(), 0, "no model request");
    assert_eq!(logged(&home), [read]);

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (toml, _calls) = super::live_state_tests::fixture_with(tmp.path(), Some(TASKS_FAILED));
    let llm = Arc::new(Scripted::new(vec![
        tool_call("mcp__gworkspace__list_tasks", json!({})),
        text("I found no notes about the release."),
    ]));
    let engine = super::live_state_tests::ready(&home, &llm, &toml).await;
    let model = "Find my notes about the release.";
    engine.ask(model).await.expect("the ask answers");
    assert_eq!(llm.requests().len(), 2, "the model called the tool");
    assert!(logged(&home).is_empty(), "{:?}", logged(&home));
}
