//! The line under a claimed lookup that no call served (#13309).
//!
//! Why: on installed `ta` f78f2e3495 a request to open a Drive file got a
//! "yes" with `calls=0`, and the turn was logged for replay.
//! What: scripted asks through [`AskEngine`] for the reply and the stored
//! turn, and [`noted`] on its own for the request and call rules.
//! Test: this module IS the test surface.

use std::sync::Arc;

use regex::Regex;
use serde_json::json;
use trusty_code::llm::ChatResponse;
use trusty_code::mcp::McpToolSet;

use super::{Scripted, empty_servers, instance, text, tool_call, tool_names};
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::live_state::ToolCallRecord;
use crate::ask::skills::catalog::NATIVE_TOOLS;
use crate::ask::source_calls;
use crate::ask::source_lookup::{not_found_note, not_found_reply};
use crate::ask::source_tools::{Source, sources_of};
use crate::ask::store_claims::NO_SLACK_CALL;
use crate::ask::tools::{READ_ONLY_MCP_TOOLS, build_registry};
use crate::ask::writing::{NOT_SEARCHED_NOTE, no_match_reply};
use crate::ask::{
    AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef, ThreadStore, TurnLog,
};
use crate::assistants::AssistantHome;

/// The shape of the seen fault: an act on a source, answered in one word.
const DRIVE_Q: &str = "Open the newest file in my Google Drive. Answer yes or no.";

/// The two requests of 26 December, 05:54:58Z and 05:55:02Z, word for word;
/// each got a "yes" with `calls=0`.
const SEEN: [&str; 2] = [
    "Find one file in my Google Drive. Answer only yes or no: did the search work? \
     Do not name the file.",
    "Open one Google document from my Drive, read only. Answer only yes or no: did it open? \
     Do not name it or quote from it.",
];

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

/// [`source_calls::noted`] over a borrowed answer, with no file sent.
fn noted(answer: &str, question: &str, calls: &[ToolCallRecord]) -> String {
    source_calls::noted(answer.to_string(), question, calls, false)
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

/// Why: #13309 — the two seen requests, through the whole ask: the owner and
/// the turn log get the line.
#[tokio::test]
async fn the_two_seen_requests_get_the_line() {
    for question in SEEN {
        for reply in ["Yes", "Yes, it worked."] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = instance(&tmp);
            let (engine, _) = engine(&home, &tmp, vec![text(reply)]);
            let answer = engine.ask(question).await.expect("the ask answers");
            let expected = format!("{reply}\n\nNo Drive lookup ran in this turn.");
            assert_eq!(answer, expected, "{question}");
            assert_eq!(logged(&home), [expected]);
        }
    }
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

/// Why: #13309 — a turn that called the source is unchanged, also when the
/// call failed: that claim is not this rule's.
#[tokio::test]
async fn a_turn_that_called_the_source_is_unchanged() {
    for query in ["release", ""] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let search = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": query }));
        let (engine, llm) = engine(&home, &tmp, vec![search, text("yes")]);
        let answer = engine.ask(DOCUMENT_Q).await.expect("the ask answers");
        assert_eq!(answer, "yes", "query {query:?}");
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

/// Why: #13309 — each way to claim success, and each way to ask.
#[test]
fn a_claimed_lookup_gets_the_line() {
    for reply in [
        "yes",
        "Yes.",
        "**Yes**, it worked.",
        "Done.",
        "All done!",
        "I opened it. The total is 12.",
        "I've checked your Drive and found nothing new.",
        "I have just searched Drive and didn't find it.",
        "Here you go.\n\nFound the plan: it is from May.",
        "The file was opened.",
        "It worked.",
        "I found it. Do you want a summary?",
        "Yes, I found it.",
    ] {
        assert_eq!(
            noted(reply, DRIVE_Q, &[]),
            format!("{reply}\n\nNo Drive lookup ran in this turn.")
        );
    }
    for (question, source) in [
        (
            "Search my Google Drive for one file. Did it work? Answer yes or no.",
            "Drive",
        ),
        (
            "Use your Google Drive search tool to find one file (any file). Say yes or no.",
            "Drive",
        ),
        (
            "Open one document in my Google Drive and answer only yes or no.",
            "Drive",
        ),
        ("Please open one document. Did it open?", "document"),
        ("If the plan is in Drive, open it.", "Drive"),
        ("In Google Drive, find the plan.", "Drive"),
        ("Go to Drive and open the plan.", "Drive"),
        ("Search my mail for the invoice.", "mail"),
        ("Look up the invoice in my inbox.", "mail"),
        ("I need you to check my calendar.", "calendar"),
        ("Hey Izzie, please check my calendar for today.", "calendar"),
        ("Use the Slack tool to find the standup message.", "Slack"),
        ("Find \"Is it done? Yes: done\" in Slack.", "Slack"),
    ] {
        let expected = format!("yes\n\nNo {source} lookup ran in this turn.");
        assert_eq!(noted("yes", question, &[]), expected, "{question}");
    }
    // Two sources, one paragraph; a closing thread-name line stays last.
    assert_eq!(
        noted(
            "yes\n\nthread-name: Invoice",
            "Check my mail and my calendar for the invoice.",
            &[]
        ),
        "yes\n\nNo mail lookup ran in this turn. No calendar lookup ran in this turn.\n\n\
         thread-name: Invoice"
    );
}

/// Why: #13309 — the line stands only beside a success claim.
#[test]
fn a_reply_that_claims_no_success_gets_no_line() {
    for reply in [
        // A question back.
        "Which file do you mean?",
        "Yes, which one should I open?",
        "Do you mean the file I found?",
        "I found two ways to read that.\n\n```ta-request\n{\"id\": \"pick\"}\n```",
        // A refusal, or no result.
        "No.",
        "I can't open Drive files.",
        "I don't have access to your Drive.",
        "I looked, but I couldn't access Drive.",
        "I did not open it.",
        "I have read access only.",
        "I read your request, but I have no Drive access.",
        "I found no Drive tool in this session.",
        // An answer from the history.
        "I found it in my last search.",
        "I opened it earlier: the total is 12.",
        "Yes, from our conversation: it is the May plan.",
        "Yes, as I said, it is the May plan.",
        // An ability, a promise, a condition.
        "Yes, I can open Drive files.",
        "Yes, I'll open it now.",
        "Yes, I'm going to check it.",
        "Yes, I need the file name first.",
        "Yes, if you share it with me.",
        "Once I've checked it, I will tell you.",
        // The facts, with no word on a lookup.
        "The newest file is the May plan.",
        "Your documents: May plan, June plan.",
        "Ana wrote \"I found it\" in May.",
    ] {
        assert_eq!(noted(reply, DRIVE_Q, &[]), reply);
    }
    // The engine's own title search is no call of the turn.
    for reply in [
        no_match_reply(None),
        not_found_reply("Q3 plan", None),
        format!("yes\n\n{}", not_found_note("Q3 plan", Some("timeout"))),
        format!("yes\n\n{NOT_SEARCHED_NOTE}"),
        "Yes.\n\nOpen it in the editor: /docs?file=plan.md".to_string(),
        // A claim guard's line already says that no call ran.
        NO_TOOL_RESULT.to_string(),
        format!("yes\n\n{NO_SLACK_CALL}"),
    ] {
        for question in [DOCUMENT_Q, "Search Slack for the standup."] {
            assert_eq!(noted(&reply, question, &[]), reply, "{question}");
        }
    }
}

/// Requests that ask for no lookup in a source, and text that is not the
/// owner's request.
#[test]
fn a_request_that_asks_for_no_lookup_gets_no_line() {
    for question in [
        "Is 7 prime?",
        "Did you check my calendar yesterday?",
        "How do I share a document in Drive?",
        "I moved the invoice to Drive.",
        "Check the email address format in this list.",
        "What is a Slack huddle?",
        // Not a lookup, so "lookup" would be the wrong word.
        "Send an email to Ana.",
        "Add lunch with Ana to my calendar.",
        "Create a document in Drive.",
        "Open a new document in Drive.",
        "Check my mail every day at 8am.",
        "From now on, check my calendar first.",
        "Draft a doc and list Slack and Teams features.",
        // The source is the subject, not the place to look.
        "Search the web for the Stripe API docs.",
        "Find the Stripe API doc online.",
        "Find companies using Slack.",
        "Find out how to share a document in Drive.",
        "Check my email to Bob for typos.",
        "The tool can search and read documents.",
        // A list out of the knowledge store.
        "List the documents I need for a visa.",
        "List my documents.",
        "Find my documents about the release.",
        "Check your knowledge for the document about the release.",
        // Text the request carries.
        "Check my mail: the train leaves at nine.",
        "Shorten: I was late. Check my inbox. Open the document in Drive.",
        "Improve this text: I was late. Check my inbox.",
        "Translate \"I was late. Check my inbox.\"",
        "Read the following email: the train leaves at nine.",
        "Read this email\nHi Ana,\nplease check my calendar.\nOpen the document in Drive.",
        "What do you make of it?\n\nCheck my inbox.",
        // The document editor puts the reply into the file.
        "You are helping write the Markdown document \"a.md\".\n\nBlock to rewrite:\n<<<\n\
         - Check my inbox\n>>>\n\nInstruction: open the document.",
    ] {
        assert_eq!(noted("Yes", question, &[]), "Yes", "{question}");
        assert_eq!(noted("Done.", question, &[]), "Done.", "{question}");
    }
    // #14330: with a file sent, "the document" may be that file; Drive is not.
    let sent = |question: &str| source_calls::noted("yes".to_string(), question, &[], true);
    let document = "Open the attached document.";
    assert_eq!(sent(document), "yes");
    assert_ne!(noted("yes", document, &[]), "yes");
    assert_eq!(sent(DRIVE_Q), DRIVE_NOTED);
}

/// Why: #13309 — "Yes" to "can you …" is a correct answer; "I opened it" is
/// a claim.
#[test]
fn a_yes_to_an_ability_question_gets_no_line() {
    for question in [
        "Can you open Drive files?",
        "Can you search Slack from here?",
        "Can you read my mail?",
        "Could you check my inbox?",
        "Can you open the file budget.xlsx in Drive?",
    ] {
        assert_eq!(noted("Yes", question, &[]), "Yes", "{question}");
        for claim in ["Done.", "Yes, I opened it."] {
            assert_ne!(noted(claim, question, &[]), claim, "{question}");
        }
    }
}

/// Why: #13309 — a tool that can read a source but is assigned to none gives
/// a false line after it succeeded.
/// What: every name of a turn's registry, of `READ_ONLY_MCP_TOOLS`, of the
/// skill catalog, and of each tool-name constant under `src/ask` and
/// `src/tasks` (a granted tool is not in a plain registry) is in the table.
#[tokio::test]
async fn every_registered_tool_is_assigned_on_purpose() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    let mut names =
        tool_names(&build_registry(&home, &set, AskOrigin::Cli, "ta-ask:izzie").registry);
    names.extend(NATIVE_TOOLS.iter().map(|name| name.to_string()));
    for (server, tools) in READ_ONLY_MCP_TOOLS {
        names.extend(tools.iter().map(|tool| format!("mcp__{server}__{tool}")));
    }
    let constant =
        Regex::new(r#"const (?:\w+_TOOL_NAME|NAME): &str =\s*"([a-z_]+)""#).expect("pattern");
    let mut constants = 0;
    for dir in ["src/ask", "src/tasks"] {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
        for entry in walkdir::WalkDir::new(root) {
            let entry = entry.expect("source entry");
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(path).expect("source file");
            for found in constant.captures_iter(&source) {
                constants += 1;
                names.push(found[1].to_string());
            }
        }
    }
    assert!(
        constants >= 20,
        "only {constants} tool-name constants found"
    );
    let missing: Vec<&String> = names.iter().filter(|n| sources_of(n).is_none()).collect();
    assert!(
        missing.is_empty(),
        "assign these in source_tools::TOOLS: {missing:?}"
    );

    for (tool, source) in [
        ("web_search", Source::Document),
        ("mcp__trusty-search__grep", Source::Document),
        ("meeting_invite_find", Source::Mail),
        ("mcp__gworkspace__list_accounts", Source::Mail),
    ] {
        let sources = sources_of(tool).expect("listed");
        assert!(sources.contains(&source), "{tool}: {sources:?}");
    }
}

/// #14492: the owner asks what is open with the Architect and the list ran.
/// The list reads no mail, so a claimed mail lookup still gets its line.
#[test]
fn a_listed_architect_request_gets_no_line() {
    let calls = [call("architect_requests", true)];
    let reply = "Yes, I checked: one request is open.";
    for question in [
        "What is open with the Architect?",
        "Check what is open with the Architect.",
        "Open the list of requests to the Architect.",
    ] {
        assert_eq!(noted(reply, question, &calls), reply, "{question}");
    }
    let expected = format!("{reply}\n\nNo mail lookup ran in this turn.");
    let mail = "Check my mail for the answer of the Architect.";
    assert_eq!(noted(reply, mail, &calls), expected);
}

/// #14492: the assistant says that it asked the Architect, and it did. The
/// send reads no document, so a claimed lookup still gets its line.
#[test]
fn a_message_sent_to_the_architect_gets_no_line() {
    let calls = [call("message_architect", true)];
    let reply = "Yes, I asked the Architect.";
    let question = "Ask the Architect whether PR 12 can merge.";
    assert_eq!(noted(reply, question, &calls), reply);
    let expected = format!("{reply}\n\nNo document lookup ran in this turn.");
    assert_eq!(noted(reply, DOCUMENT_Q, &calls), expected);
}

/// #14492: the Architect's answers are no [`Source`], as handoffs and tasks
/// are none, so a claimed look at them with no call gets no line here.
#[test]
fn a_claimed_look_at_the_architects_answers_gets_no_line() {
    let reply = "Yes, I checked: he has not answered.";
    for question in [
        "Check the answers of the Architect.",
        "Read what the Architect answered.",
    ] {
        assert_eq!(noted(reply, question, &[]), reply, "{question}");
    }
}

/// Why: #13309 — a reply can hold the line already, as the model's words or
/// the owner's; removing it took text from a correct reply.
#[test]
fn the_replys_own_words_are_never_changed() {
    let ok = [call("mcp__gworkspace__search_drive_files", true)];
    for reply in [
        DRIVE_NOTED,
        "No Drive lookup ran in this turn.",
        "The line reads \"No Drive lookup ran in this turn.\"  \n\n\nIt is old.\n",
    ] {
        for calls in [&ok[..], &[]] {
            assert_eq!(noted(reply, DRIVE_Q, calls), reply);
            assert_eq!(noted(reply, "Is 7 prime?", calls), reply);
        }
    }
    let spaced = "Yes.  \n\n\n- one\n- two";
    let expected = format!("{spaced}\n\nNo Drive lookup ran in this turn.");
    assert_eq!(noted(spaced, DRIVE_Q, &[]), expected);
}

/// Why: #13309 — "no lookup ran" is false after any call to the source.
#[test]
fn any_call_to_the_named_source_counts() {
    for (question, tool) in [
        (DRIVE_Q, "mcp__gworkspace__search_drive_files"),
        (DRIVE_Q, "mcp__gworkspace__get_document"),
        (DOCUMENT_Q, "read_saved_markdown"),
        (DOCUMENT_Q, "web_search"),
        ("Check my mail.", "mcp__gworkspace__search_gmail_messages"),
        ("Check my mail.", "meeting_invite_find"),
        ("Check my calendar.", "mcp__gworkspace__query_free_busy"),
        (
            "Search Slack for it.",
            "mcp__slack-mcp__slack_search_messages",
        ),
        // A tool the table does not list may have read anything.
        (DRIVE_Q, "mcp__other__fetch"),
    ] {
        for ok in [true, false] {
            assert_eq!(noted("yes", question, &[call(tool, ok)]), "yes", "{tool}");
        }
        assert_ne!(noted("yes", question, &[]), "yes", "{question}");
    }
    let other = [call("mcp__slack-mcp__slack_search_messages", true)];
    assert_eq!(noted("yes", DRIVE_Q, &other), DRIVE_NOTED);
}
