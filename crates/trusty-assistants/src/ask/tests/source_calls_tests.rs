//! The line under an answer to a source request that no call served (#13309).
//!
//! Why: on installed `ta` f78f2e3495 a request to open a Drive file got a
//! "yes" with `calls=0`, and the turn was logged for replay.
//! What: scripted asks through [`AskEngine`] for the reply and the stored
//! turn, and [`noted`] on its own for the request and call rules.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;
use trusty_code::llm::ChatResponse;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::live_state::ToolCallRecord;
use crate::ask::source_calls::noted;
use crate::ask::store_claims::NO_SLACK_CALL;
use crate::ask::{
    AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef, ThreadStore, TurnLog,
};
use crate::assistants::AssistantHome;

/// The shape of the seen fault: an act on a source, answered in one word.
const DRIVE_Q: &str = "Open the newest file in my Google Drive. Answer yes or no.";

/// The reply the owner must get in place of a bare "yes".
const DRIVE_NOTED: &str = "yes\n\nNo Drive lookup ran in this turn.";

/// A document request, which `okg_search` serves.
const DOCUMENT_Q: &str = "Find the document about the release. Answer yes or no.";

/// A call record of `name`, `ok` or failed.
fn call(name: &str, ok: bool) -> ToolCallRecord {
    ToolCallRecord {
        name: name.to_string(),
        server: "fixture".to_string(),
        ok,
        text: String::from(if ok { "[]" } else { "error" }),
    }
}

/// An engine for `home` with no MCP server, replying with `script`.
fn engine(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    script: Vec<ChatResponse>,
) -> (AskEngine, Arc<Scripted>) {
    let llm = Arc::new(Scripted::new(script));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli));
    (engine, llm)
}

/// The answers `home`'s turn log holds, oldest first.
fn logged(home: &AssistantHome) -> Vec<String> {
    TurnLog::for_home(home)
        .read()
        .expect("turn log")
        .into_iter()
        .map(|t| t.answer)
        .collect()
}

/// Why: #13309 — the seen fault: `calls=0`, reply "yes". The owner reads the
/// line, the turn log holds it, and the next ask replays it.
#[tokio::test]
async fn an_unbacked_yes_is_returned_logged_and_replayed_with_the_line() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (first, _) = engine(&home, &tmp, vec![text("yes")]);
    let answer = first.ask(DRIVE_Q).await.expect("the ask answers");
    assert_eq!(answer, DRIVE_NOTED);
    assert_eq!(logged(&home), [DRIVE_NOTED]);

    let (next, llm) = engine(&home, &tmp, vec![text("Yes, 7 is prime.")]);
    next.ask("Is 7 prime?").await.expect("the ask answers");
    let requests = llm.requests();
    let replayed: Vec<&str> = requests[0]
        .messages
        .iter()
        .filter_map(|m| m.content.as_deref())
        .collect();
    assert!(
        replayed
            .iter()
            .any(|c| c.contains("No Drive lookup ran in this turn.")),
        "{replayed:?}"
    );
    assert!(!replayed.contains(&"yes"), "a bare yes was replayed");
}

/// Why: #13309 — a thread keeps its own turns, which it replays as well.
#[tokio::test]
async fn a_thread_ask_stores_the_line() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "d-1".into(),
    };
    let (engine, _) = engine(&home, &tmp, vec![text("yes")]);
    let engine = engine.with_thread(Some(thread.clone()));
    let answer = engine.ask(DRIVE_Q).await.expect("the ask answers");
    assert_eq!(answer, DRIVE_NOTED);
    let stored = ThreadStore::for_home(&home)
        .load(&thread)
        .expect("thread store")
        .expect("thread file");
    let stored = serde_json::to_string(&stored).expect("thread JSON");
    assert!(
        stored.contains("No Drive lookup ran in this turn."),
        "{stored}"
    );
}

/// Why: #13309 false alarm — a turn whose lookup succeeded is unchanged, and
/// a lookup that failed is no lookup but did run.
#[tokio::test]
async fn a_turn_whose_lookup_succeeded_is_unchanged_and_a_failed_one_is_not() {
    for (query, expected) in [
        ("release", "yes"),
        ("", "yes\n\nNo document lookup succeeded in this turn."),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": query }));
        let (engine, llm) = engine(&home, &tmp, vec![search, text("yes")]);
        let answer = engine.ask(DOCUMENT_Q).await.expect("the ask answers");
        assert_eq!(answer, expected, "query {query:?}");
        assert_eq!(llm.requests().len(), 2, "the call ran");
    }
}

/// Why: #13309 — the text of an event is data, not a request.
#[tokio::test]
async fn event_text_is_no_request() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (engine, _) = engine(&home, &tmp, vec![text("yes")]);
    let engine = engine.with_origin(Some(AskOrigin::Event));
    let answer = engine.ask(DRIVE_Q).await.expect("the ask answers");
    assert_eq!(answer, "yes");
}

#[test]
fn a_source_request_with_no_call_gets_the_line() {
    let cases = [
        (DRIVE_Q, "Drive"),
        ("Can you open the file budget.xlsx in Drive?", "Drive"),
        ("If the plan is in Drive, open it.", "Drive"),
        ("Open the document in Drive.", "Drive"),
        (
            "Open the onboarding document and say yes or no.",
            "document",
        ),
        (
            "Search my mail for the invoice and write a summary.",
            "mail",
        ),
        ("Can you check my inbox?", "mail"),
        ("Add lunch with Ana to my calendar.", "calendar"),
        ("Use the Slack tool to find the standup message.", "Slack"),
        ("I need you to look at my calendar.", "calendar"),
    ];
    for (question, source) in cases {
        let expected = format!("yes\n\nNo {source} lookup ran in this turn.");
        assert_eq!(noted("yes", question, &[], false), expected, "{question}");
    }
    // The answer's wording is not read: the line is true under a question too.
    assert_eq!(
        noted("Which file do you mean?", DRIVE_Q, &[], false),
        "Which file do you mean?\n\nNo Drive lookup ran in this turn."
    );
    // Two sources, one paragraph; a closing thread-name line stays last.
    assert_eq!(
        noted(
            "yes\n\nthread-name: Invoice",
            "Check my mail and my calendar for the invoice.",
            &[],
            false
        ),
        "yes\n\nNo mail lookup ran in this turn. No calendar lookup ran in this turn.\n\n\
         thread-name: Invoice"
    );
}

/// Why: the chat reads an owner-request form only at the end of a reply.
#[test]
fn the_line_goes_before_an_owner_request_form() {
    let form = "```ta-request\n{\"id\": \"pick\"}\n```";
    let line = "No Drive lookup ran in this turn.";
    assert_eq!(
        noted(&format!("Which file?\n\n{form}"), DRIVE_Q, &[], false),
        format!("Which file?\n\n{line}\n\n{form}")
    );
    assert_eq!(
        noted(form, DRIVE_Q, &[], false),
        format!("{line}\n\n{form}")
    );
}

/// The two false alarms without a call, and other requests that ask for none.
#[test]
fn a_request_that_asks_for_no_act_gets_no_line() {
    for question in [
        "Is 7 prime?",
        "Can you open Drive files?",
        "Did you check my calendar yesterday?",
        "How do I share a document in Drive?",
        "I moved the invoice to Drive.",
        "Check the email address format in this list.",
        "Read the following email: the train leaves at nine.",
        "What is a Slack huddle?",
    ] {
        assert_eq!(noted("Yes", question, &[], false), "Yes", "{question}");
    }
    // The document editor puts the reply into the file.
    let edit = "Block to rewrite:\n<<<\n- Check my inbox\n>>>\n\nInstruction: add a line to the \
                document.";
    assert_eq!(noted("- Done", edit, &[], false), "- Done");
    // #14330: with a file sent, "the document" may be that file; Drive is not.
    let document = "Open the attached document.";
    assert_eq!(noted("yes", document, &[], true), "yes");
    assert_ne!(noted("yes", document, &[], false), "yes");
    assert_eq!(noted("yes", DRIVE_Q, &[], true), DRIVE_NOTED);
}

#[test]
fn only_a_successful_call_to_the_named_source_counts() {
    let served = [
        (DRIVE_Q, "mcp__gworkspace__search_drive_files"),
        (DRIVE_Q, "mcp__gworkspace__get_document"),
        (DOCUMENT_Q, "read_saved_markdown"),
        ("Check my mail.", "mcp__gworkspace__search_gmail_messages"),
        ("Check my calendar.", "mcp__gworkspace__query_free_busy"),
        ("Search Slack for it.", "mcp__slack__slack_search_messages"),
    ];
    for (question, tool) in served {
        let ok = [call(tool, false), call(tool, true)];
        assert_eq!(noted("yes", question, &ok, false), "yes", "{tool}");
        let failed = noted("yes", question, &ok[..1], false).into_owned();
        assert!(
            failed.ends_with("lookup succeeded in this turn."),
            "{tool}: {failed}"
        );
    }
    let other = [call("mcp__slack__slack_search_messages", true)];
    assert_eq!(noted("yes", DRIVE_Q, &other, false), DRIVE_NOTED);
}

#[test]
fn an_answer_that_says_so_gets_no_second_line() {
    assert_eq!(noted(DRIVE_NOTED, DRIVE_Q, &[], false), DRIVE_NOTED);
    assert_eq!(noted(NO_TOOL_RESULT, DRIVE_Q, &[], false), NO_TOOL_RESULT);
    let slack = "Search Slack for the standup.";
    assert_eq!(noted(NO_SLACK_CALL, slack, &[], false), NO_SLACK_CALL);
}
