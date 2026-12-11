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
//! proposal, so the owner's yes still matches it.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::approval::{ApprovalCtx, AskTurn, propose};
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::{AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, TurnLog};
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
