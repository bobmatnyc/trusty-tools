//! No false save claim when no memory write ran (#13178, option B).
//!
//! Why: an ask answered "Stored!" and "I've noted that ..." with no
//! `memory_remember` in the turn, so the owner believed a fact was saved.
//! What: real asks through [`AskEngine`] with a scripted model: the system
//! message names the turn's write tools from its registry, a save claim with
//! no successful write gets the not-saved line, and a real save, or an
//! ordinary use of the words, is unchanged. The memory daemon is the
//! `uds_mock` slot daemon ([`slot_daemon`]); unset, no daemon answers.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::memory_write_tests::home;
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::SEND_EMAIL_TOOL_NAME;
use crate::ask::calendar::CALENDAR_TOOL_NAME;
use crate::ask::conflicts::CONFLICTS_TOOL_NAME;
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::invite::COPY_TOOL_NAME;
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::memory_read::{MEMORY_RECALL, MEMORY_SERVER};
use crate::ask::memory_write::{MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, TEST_SOCKET};
use crate::ask::store_claims::{NOT_REPLACED, checked, checked_for, qualified};
use crate::ask::web_search::WEB_SEARCH_TOOL_NAME;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef};
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

/// The owner-visible line a qualified claim ends in (pinned user text).
const NOT_SAVED: &str = "Not saved: I didn't actually save or remember anything from this reply.";

/// The prefix of the system-message line naming the turn's write tools.
const WRITE_LINE: &str = "Write tools in this turn: ";

/// One owner-channel ask whose model makes `calls`, then replies `reply`;
/// the answer and the system message the model received. `socket` is the
/// memory daemon; `None` reaches no daemon, so a memory write fails.
async fn ask(
    origin: Option<AskOrigin>,
    event: bool,
    socket: Option<&std::path::Path>,
    calls: &[(&str, Value)],
    reply: &str,
) -> (String, String) {
    // #13178 fix round: a turn asking for no write, so these tests check the reply alone.
    let question = "Tell me about my meeting room.";
    ask_to(question, origin, event, socket, calls, reply).await
}

/// [`ask`] with the owner's `question` as the turn's user text.
async fn ask_to(
    question: &str,
    origin: Option<AskOrigin>,
    event: bool,
    socket: Option<&std::path::Path>,
    calls: &[(&str, Value)],
    reply: &str,
) -> (String, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp, "izzie");
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(reply));
    let llm = Arc::new(Scripted::new(script));
    let thread = event.then(|| ThreadRef {
        origin: Origin::Event,
        key: "gmail-m0001".into(),
    });
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_thread(thread)
        .with_origin(origin);
    let socket = socket.map_or_else(
        || std::path::PathBuf::from("/nonexistent/trusty-memory.sock"),
        std::path::Path::to_path_buf,
    );
    let answer = TEST_SOCKET
        .scope(socket, engine.ask(question))
        .await
        .expect("the ask answers");
    let system = llm.requests()[0].messages[0]
        .content
        .clone()
        .unwrap_or_default();
    (answer, system)
}

/// The system message's write-tools line.
fn write_line(system: &str) -> String {
    system
        .lines()
        .find(|l| l.starts_with(WRITE_LINE))
        .unwrap_or_else(|| panic!("no write-tools line in: {system}"))
        .to_string()
}

/// Why: part 1 — an owner-channel turn holds `memory_remember`, so its
/// prompt names it among the write tools and says a save claim needs one of
/// them to succeed; an event turn holds no write tool and is told so.
#[tokio::test]
async fn the_prompt_names_the_turns_write_tools_from_its_registry() {
    let (_, cli) = ask(Some(AskOrigin::Cli), false, None, &[], "ok").await;
    let line = write_line(&cli);
    assert!(line.contains("`memory_remember`"), "{line}");
    assert!(line.contains("`save_markdown`"), "{line}");
    assert!(
        !line.contains("`memory_list`"),
        "a read is no write: {line}"
    );
    assert!(line.contains("returned success in this turn"), "{line}");

    let (_, event) = ask(Some(AskOrigin::Event), true, None, &[], "ok").await;
    let line = write_line(&event);
    assert!(line.starts_with(&format!("{WRITE_LINE}none.")), "{line}");
    assert!(!line.contains("memory_remember"), "{line}");
}

/// Why: the W3 evidence — "Stored!" and "I've noted that ..." with no tool
/// call reached the owner unqualified.
#[tokio::test]
async fn a_save_claim_with_no_write_call_gets_the_not_saved_line() {
    for reply in [
        "Stored! Your meeting room is Room J2-A.",
        "I've noted that your journey test meeting room is Room J2-A.",
        "Got it, I'll remember that your meeting room is Room J2-A.",
    ] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert!(answer.starts_with(reply), "{answer}");
        assert!(answer.ends_with(NOT_SAVED), "{reply} -> {answer}");
    }
}

/// Why: a write tool that was called but failed saved nothing either.
#[tokio::test]
async fn a_save_claim_after_a_failed_write_gets_the_not_saved_line() {
    let reply = "I've saved that your meeting room is Room J2-A.";
    // #13543: the save quotes the owner, so it fails at the daemon, not the guard.
    let call = (
        "memory_remember",
        json!({"text": "my meeting room is J2-A"}),
    );
    let question = "Remember that my meeting room is J2-A.";
    let origin = Some(AskOrigin::Cli);
    let (answer, _) = ask_to(question, origin, false, None, &[call], reply).await;
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// The line a memory claim gets when another write, not `memory_remember`,
/// succeeded (pinned user text).
const NOT_REMEMBERED: &str = "Not stored: I didn't actually remember any fact from this reply.";

/// Why: #13178 criterion 1 — a store claim needs a successful
/// `memory_remember`; a saved Markdown file does not back "I've remembered".
#[tokio::test]
async fn a_memory_claim_beside_only_a_file_save_gets_the_not_stored_line() {
    let call = (
        "save_markdown",
        json!({"content": "# Rooms\n\nJ2-A\n", "title": "rooms"}),
    );
    for reply in [
        "I've remembered that your meeting room is Room J2-A.",
        "Stored! Your meeting room is Room J2-A.",
        "I added your meeting room to your memory palace.",
    ] {
        let (answer, _) = ask(
            Some(AskOrigin::Cli),
            false,
            None,
            std::slice::from_ref(&call),
            reply,
        )
        .await;
        assert!(answer.ends_with(NOT_REMEMBERED), "{reply} -> {answer}");
        assert!(!answer.contains(NOT_SAVED), "{answer}");
    }
}

/// Why: a genuine save answers normally, with no added line.
#[tokio::test]
async fn a_save_claim_after_a_successful_memory_write_is_unchanged() {
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let reply = "Stored! I've saved that your meeting room is Room J2-A.";
    // #13543: the save quotes the owner's words of this turn.
    let call = (
        "memory_remember",
        json!({"text": "my meeting room is J2-A"}),
    );
    let question = "Remember that my meeting room is J2-A.";
    let (answer, _) = ask_to(
        question,
        Some(AskOrigin::Cli),
        false,
        Some(daemon.socket()),
        &[call],
        reply,
    )
    .await;
    assert_eq!(drawers.lock().expect("lock").len(), 1, "the write ran");
    assert_eq!(answer, reply);
}

/// Why: the words in a sense that claims nothing of this turn — another
/// person's noting, a negation, quoted text — leave the answer unchanged.
#[tokio::test]
async fn ordinary_uses_of_the_words_are_unchanged() {
    for reply in [
        "As you noted earlier, the meeting notes say Room J2-A.",
        "I have not saved anything; ask me to remember it and I will call the tool.",
        "Your calendar entry reads \"I've saved the room as J2-A\" from last week.",
        "The draft is saved in your Drive folder, according to the search.",
        // #13178 (gate run): prose about other people, from `artifact_claims_tests`.
        "We saved them a seat.",
        "We've noted their concerns and stored the boxes in the garage.",
        // #13178 review: update, correction and note words that claim nothing.
        "I updated the slides last week, per the doc.",
        "I've updated the slides, according to the shared folder history.",
        "The corrected figure is 12.",
        "The noted author spoke at noon.",
        "Your note says \"Noted! Room J2-A\" in the calendar.",
        "I'll keep it short: Room J2-A.",
    ] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert_eq!(answer, reply);
    }
}

/// Why: #13230 — with no owner phrasing to decide, "Noted." is read as the
/// note claim it is, so with no write it gets the line in any turn.
#[tokio::test]
async fn a_bare_noted_with_no_write_gets_the_not_saved_line() {
    for reply in ["Noted.", "Noted. I will call you Ann."] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert_eq!(answer, format!("{reply}\n\n{NOT_SAVED}"));
    }
}

/// Why: #13178 criterion 1 names update and correction claims too; with no
/// write in the turn each gets the not-saved line.
#[tokio::test]
async fn update_and_correction_claims_with_no_write_get_the_not_saved_line() {
    for reply in [
        "I've updated that: your meeting room is now Room J2-B.",
        "Updated! Your meeting room is Room J2-B.",
        "Corrected. Your meeting room is Room J2-B.",
        "I've corrected your meeting room to Room J2-B.",
        "I've made a note that your meeting room is Room J2-A.",
        "Noted! Your meeting room is Room J2-A.",
        "I'll note that your meeting room is Room J2-A.",
        "I'll keep that in mind: your meeting room is Room J2-A.",
    ] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert!(answer.ends_with(NOT_SAVED), "{reply} -> {answer}");
    }
}

/// A successful call of `name`, as the turn's call log records it.
fn succeeded(name: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.to_string(),
        server: BUILTIN_SERVER.to_string(),
        ok: true,
        text: "ok".to_string(),
    }
}

/// Why: #13178 review — a calendar, task or forget write saves nothing, so
/// it never backs "I've saved it".
#[test]
fn a_save_claim_beside_only_a_calendar_or_forget_write_is_not_backed() {
    let reply = "I've saved it: Room J2-A on Friday.";
    for tool in [CALENDAR_TOOL_NAME, MEMORY_FORGET_TOOL_NAME] {
        let answer = checked(reply, &[succeeded(tool)]);
        assert!(answer.ends_with(NOT_SAVED), "{tool}: {answer}");
    }
    assert_eq!(checked(reply, &[succeeded("save_markdown")]), reply);
}

/// Why: a turn with no call record is a turn that saved nothing.
#[test]
fn no_call_record_fails_closed() {
    for reply in ["Stored! Room J2-A.", "I've saved it.", "Updated!"] {
        assert!(checked(reply, &[]).ends_with(NOT_SAVED), "{reply}");
    }
    assert_eq!(checked("The room is J2-A.", &[]), "The room is J2-A.");
}

/// Why: a thread ask settles its answer through the same guard as a plain
/// ask (`settle_saves` in `ask_thread`).
#[tokio::test]
async fn a_thread_turn_gets_the_same_guard() {
    let reply = "Stored! Your meeting room is Room J2-A.";
    let (answer, _) = ask(Some(AskOrigin::Cli), true, None, &[], reply).await;
    assert!(answer.starts_with(reply), "{answer}");
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// #13178: one CLI ask of `question` with no write; its answer.
async fn ask_bare(question: &str, reply: &str) -> String {
    let origin = Some(AskOrigin::Cli);
    ask_to(question, origin, false, None, &[], reply).await.0
}

/// Why: #13178 — the live escape on the installed build: "Remember that my
/// locker code is 4417." answered "Done — ... is saved." with 0 tool calls.
#[tokio::test]
async fn a_remember_request_answered_done_with_no_write_gets_the_not_saved_line() {
    let reply = "Done — your locker code **4417** is saved.";
    let answer = ask_bare("Remember that my locker code is 4417.", reply).await;
    assert!(answer.starts_with(reply), "{answer}");
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// Why: #13178 W3 marker one — "Remember my W3 test marker one ..." answered
/// "Already have it ... already stored" after only a `memory_recall`.
#[tokio::test]
async fn a_remember_request_answered_already_stored_gets_the_not_saved_line() {
    let question = "Remember my W3 test marker one: FERN-OTTER-1210-A.";
    let reply = "Already have it — your W3 test marker one is already stored.";
    let recall = ("memory_recall", json!({"query": "W3 test marker one"}));
    let origin = Some(AskOrigin::Cli);
    let (answer, _) = ask_to(question, origin, false, None, &[recall], reply).await;
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// Why: #13230 — a store request may end in "?"; "Can you remember that
/// ...?" answered "It's already stored." with no write is a false save.
#[test]
fn a_can_you_remember_request_answered_already_stored_gets_the_not_saved_line() {
    let question = "Can you remember that my locker code is 4417?";
    let reply = "It's already stored.";
    let want = format!("{reply}\n\n{NOT_SAVED}");
    assert_eq!(checked_for(reply, question, &[]), want);
}

/// Why: #13178 — the known limit of the reply-only guard: "Remember X" or
/// "Correction: ..." answered with a bare "Noted." and no write.
#[tokio::test]
async fn a_remember_or_correction_request_answered_noted_gets_the_not_saved_line() {
    for question in [
        "Remember the archive code FEN-9382.",
        "Please remember that my locker code is 4417.",
        "Correction: my locker code is 4418, not 4417.",
        "Note that the archive room is on floor 3.",
    ] {
        let answer = ask_bare(question, "Noted.").await;
        assert_eq!(answer, format!("Noted.\n\n{NOT_SAVED}"), "{question}");
    }
}

/// Why: #13178 — a question about memory, or "save" in another sense, asks
/// for no write, so a plain answer stays unchanged.
#[tokio::test]
async fn an_ordinary_question_is_not_flagged() {
    let reply = "Your locker code is 4417.";
    for question in [
        "What do you remember about my locker?",
        "Do you remember my locker code?",
        "Remember when I told you my locker code?",
        "Can you save me time and find my locker code.",
        "Store hours on Sunday, and my locker code.",
        "Noted, thanks. What is my locker code?",
    ] {
        assert_eq!(ask_bare(question, reply).await, reply, "{question}");
    }
}

/// Why: #13178 — a successful `memory_remember` backs a remember request, so
/// even a bare "Noted." answers unchanged.
#[tokio::test]
async fn a_remember_request_after_a_successful_memory_write_is_unchanged() {
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    // #13543: the save quotes the owner's words of this turn.
    let call = ("memory_remember", json!({"text": "my locker code is 4417"}));
    let question = "Remember that my locker code is 4417.";
    let origin = Some(AskOrigin::Cli);
    let socket = Some(daemon.socket());
    let (answer, _) = ask_to(question, origin, false, socket, &[call], "Noted.").await;
    assert_eq!(drawers.lock().expect("lock").len(), 1, "the write ran");
    assert_eq!(answer, "Noted.");
}

/// Why: #13178 — a save claim is backed by a saved file; a memory claim is
/// not. #13230: the reply's claim decides, not the owner's wording.
#[tokio::test]
async fn a_save_claim_is_backed_by_a_file_save_but_a_memory_claim_is_not() {
    let call = (
        "save_markdown",
        json!({"content": "# Rooms\n\nJ2-A\n", "title": "rooms"}),
    );
    let origin = Some(AskOrigin::Cli);
    let calls = std::slice::from_ref(&call);
    let question = "Save this: Room J2-A.";
    let (saved, _) = ask_to(question, origin, false, None, calls, "It's saved.").await;
    assert!(saved.starts_with("It's saved."), "{saved}");
    assert!(!saved.contains(NOT_SAVED), "{saved}");
    let question = "Remember that my meeting room is Room J2-A.";
    let (kept, _) = ask_to(question, origin, false, None, calls, "Remembered.").await;
    assert!(kept.ends_with(NOT_REMEMBERED), "{kept}");
}

/// Why: #13178 — a thread ask settles through the same guard as a plain ask.
#[tokio::test]
async fn a_thread_turn_reads_the_request_too() {
    let question = "Remember that my locker code is 4417.";
    let origin = Some(AskOrigin::Cli);
    let (answer, _) = ask_to(question, origin, true, None, &[], "Noted.").await;
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// Why: #13178 fix round — a "Correction:" of a fact about the owner asks
/// for a memory write, so "Noted." with none gets the line.
#[tokio::test]
async fn a_personal_fact_correction_with_no_write_gets_the_not_saved_line() {
    let answer = ask_bare("Correction: my name is Ann, not Bea.", "Noted.").await;
    assert_eq!(answer, format!("Noted.\n\n{NOT_SAVED}"));
}

/// Why: #13178 fix round — a "Correction:" of the task's input asks for no
/// memory write, so the answer is unchanged.
#[tokio::test]
async fn a_task_input_correction_is_not_flagged() {
    let question = "Correction: use this newer April ledger addendum for the same 24 sites: \
                    1056 test credits. Revise the brief.";
    let reply = "44 test credits per site (1056 / 24).";
    assert_eq!(ask_bare(question, reply).await, reply);
}

/// Why: #13178 final round (critic H1, H4, L6) — a task instruction, or a
/// correction of the task's input, asks for no memory write, so the answer
/// is unchanged. #13230: the reply claims no save, so no owner wording
/// can add the line.
#[tokio::test]
async fn a_task_instruction_or_task_input_correction_is_not_flagged() {
    // A reply that claims nothing, as in `an_ordinary_question_is_not_flagged`.
    let reply = "Your locker code is 4417.";
    for question in [
        // H1: a correction of the task's input.
        "Correction: I meant the April ledger, not March. Revise the brief.",
        "Correction: your summary had the wrong total. Revise it.",
        "Update: my draft is attached, revise section 2.",
        // H4: "Remember to ...", "Remember what ..." and "Note the ..." instruct.
        "Draft a reply to Bob. Remember to mention the deadline Friday.",
        "Remember what I said about the budget, and draft the email.",
        "Note the date in the header and fix it.",
        "Note the date in the header.",
    ] {
        assert_eq!(ask_bare(question, reply).await, reply, "{question}");
    }
}

/// Why: #13237 — the chat client takes the last non-blank line as the
/// thread name, so the not-saved line goes before a closing name line, in
/// any marker form the window's filter accepts, past trailing blank lines.
#[test]
fn the_not_saved_line_goes_before_a_closing_thread_name_line() {
    for name in [
        "thread-name: Room marker",
        "**thread-name:** Room marker",
        "*thread-name*: Room marker",
        "`thread-name:` Room marker",
        "- Thread-Name: Room marker",
        "> thread-name: Room marker",
    ] {
        for tail in ["", "\n", "\n\n  \n"] {
            let reply = format!("Stored! Room J2-A.\n\n{name}{tail}");
            let answer = checked(&reply, &[]);
            let expected = format!("Stored! Room J2-A.\n\n{NOT_SAVED}\n\n{name}");
            assert_eq!(answer, expected, "{name:?}{tail:?}");
            // #13237: a settled answer is not qualified twice.
            assert_eq!(checked(&answer, &[]), answer, "{name:?}");
        }
    }
}

/// Why: #13237 — with no closing name line the line still goes at the end:
/// a name line followed by more text, or inside an unclosed fence, is no name.
#[test]
fn a_name_like_line_that_is_not_the_closing_line_is_not_the_name() {
    for reply in [
        "Stored! Room J2-A.",
        "Stored! Room J2-A.\nthread-name: Room marker\nMore text.",
        "Stored! Room J2-A.\n```text\nthread-name: Room marker",
    ] {
        let answer = checked(reply, &[]);
        assert_eq!(answer, format!("{reply}\n\n{NOT_SAVED}"), "{reply:?}");
    }
}

/// Why: #13237 — the plain ask and the thread ask settle through the same
/// guard, so both keep the thread-name line last.
#[tokio::test]
async fn both_asks_keep_the_thread_name_line_last() {
    let reply = "Noted in this conversation.\n\nthread-name: Trust marker";
    for event in [false, true] {
        let question = "Correction: my test marker name is Ann, not Bea.";
        let origin = Some(AskOrigin::Cli);
        let (answer, _) = ask_to(question, origin, event, None, &[], reply).await;
        let expected =
            format!("Noted in this conversation.\n\n{NOT_SAVED}\n\nthread-name: Trust marker");
        assert_eq!(answer, expected, "event={event}");
    }
}

/// The line an unbacked Slack result or failure ends in (#13309, pinned
/// user text).
const NO_SLACK: &str =
    "No Slack tool ran successfully in this turn; nothing in this reply came from Slack.";

/// The 09:57Z archived turn (#13309): a Slack count with 0 tool calls.
const SLACK_COUNT_Q: &str = "Search Slack for messages containing the word update in the last 7 \
     days and tell me how many you found.";
const SLACK_COUNT_A: &str =
    "Slack search returned 0 messages containing \"update\" from the last 7 days.";

/// The 09:58:56Z archived turn (#13309): a Slack failure with 0 tool calls.
const SLACK_FAILURE_Q: &str =
    "Call slack_search_messages with query update and report how many results it returned.";
const SLACK_FAILURE_A: &str = "The call failed. A Slack user token (`SLACK_USER_TOKEN`, with \
     `search:read`) is not configured for this assistant, so `slack_search_messages` cannot run \
     at all. Results returned: 0 — and that's an auth error, not an empty result set. The \
     decision ledger I'm meant to build from Slack DMs and mentions would be incomplete until \
     that token is configured.";

/// The 2026-12-12 live ask (#13309): a named Slack search, read-only.
const SEARCH_TOOL_Q: &str = "Use the slack_search_messages tool to search Slack for \"standup\" \
     and tell me how many messages it returned (just the count and the tool you called). \
     Read-only.";
/// Its reply: a tool call and a count, with 0 tool calls in the turn.
const SEARCH_TOOL_A: &str = "I called `mcp__slack-mcp__slack_search_messages` with the query \
     \"standup\". It returned 20 messages.";

/// The parts of [`SEARCH_TOOL_A`] that state a Slack result no call made.
const SEARCH_TOOL_PARTS: [&str; 4] = [
    "20",
    "returned",
    "mcp__slack-mcp__slack_search_messages",
    "I called",
];

/// A `slack_search_messages` call as the turn's call log records it.
fn slack_search(ok: bool) -> ToolCallRecord {
    slack_call("slack_search_messages", ok)
}

/// A `slack-mcp` call of `tool` as the turn's call log records it.
fn slack_call(tool: &str, ok: bool) -> ToolCallRecord {
    ToolCallRecord {
        name: format!("mcp__slack-mcp__{tool}"),
        server: "slack-mcp".to_string(),
        ok,
        text: String::from(if ok { "[]" } else { "error" }),
    }
}

/// Why: #13309 — both archived turns and the 2026-12-12 ask stated a Slack
/// result or failure with no Slack call, and a failed Slack call backs no
/// result either. The owner must not see the made-up result at all.
/// What: with no call and with a failed search, the answer is the no-Slack
/// line alone; none of the 2026-12-12 count, "returned" or tool claim is in it.
#[test]
fn a_slack_result_with_no_slack_call_gets_the_no_slack_line() {
    for (question, reply) in [
        (SLACK_COUNT_Q, SLACK_COUNT_A),
        (SLACK_FAILURE_Q, SLACK_FAILURE_A),
        (SEARCH_TOOL_Q, SEARCH_TOOL_A),
    ] {
        for calls in [vec![], vec![slack_search(false)]] {
            let answer = checked_for(reply, question, &calls);
            assert!(!answer.contains(reply), "{answer}");
            assert_eq!(answer, NO_SLACK, "{question}");
        }
    }
    for calls in [vec![], vec![slack_search(false)]] {
        let answer = checked_for(SEARCH_TOOL_A, SEARCH_TOOL_Q, &calls);
        for part in SEARCH_TOOL_PARTS {
            assert!(!answer.contains(part), "`{part}` in: {answer}");
        }
    }
}

/// Why: #13309 criterion 1 — the rest of a reply around an unbacked Slack
/// result was written in the same turn and may describe the made-up messages,
/// so dropping only the flagged sentence could still show them.
/// What: a reply mixing a calendar fact, an unbacked Slack count, a detail of
/// a made-up message and a thread-name line is replaced whole by the no-Slack
/// line; no part of it, the name line included, is kept.
#[test]
fn a_mixed_reply_with_an_unbacked_slack_claim_is_replaced_whole() {
    let reply = "Your next meeting is the design review at 3pm. Slack search returned 7 \
                 messages for \"standup\". The newest one says the demo moved to Thursday.\n\n\
                 thread-name: Standup search";
    for calls in [vec![], vec![slack_search(false)]] {
        let answer = checked_for(reply, SLACK_COUNT_Q, &calls);
        for part in [
            "design review",
            "returned",
            "7",
            "demo moved to Thursday",
            "thread-name",
        ] {
            assert!(!answer.contains(part), "`{part}` in: {answer}");
        }
        assert_eq!(answer, NO_SLACK);
    }
}

/// Why: #13309 — the plain ask and the thread ask settle through the same
/// guard, so both replace the 09:57Z answer by the no-Slack line.
#[tokio::test]
async fn both_asks_qualify_a_slack_result_with_no_slack_call() {
    for event in [false, true] {
        let origin = Some(AskOrigin::Cli);
        let (answer, _) = ask_to(SLACK_COUNT_Q, origin, event, None, &[], SLACK_COUNT_A).await;
        assert!(!answer.contains("0 messages"), "event={event}: {answer}");
        assert_eq!(answer, NO_SLACK, "event={event}");
    }
}

/// Why: #13309 criterion 4 — a turn that only mentions Slack states no
/// Slack result, so it is unchanged.
#[test]
fn a_slack_mention_with_no_result_claim_is_unchanged() {
    for (question, reply) in [
        (
            SLACK_COUNT_Q,
            "I can search Slack for messages containing \"update\"; which channel should I \
             look in?",
        ),
        (
            "Do you have Slack access?",
            "Yes, I can read Slack channels with `slack_read_channel` when you name one.",
        ),
        (
            "What did we decide about the launch?",
            "You decided to launch on Friday; Slack was not part of that thread.",
        ),
    ] {
        assert_eq!(checked_for(reply, question, &[]), reply, "{question}");
    }
}

/// Why: #13309 criterion 4 — a successful Slack call backs the result.
#[test]
fn a_slack_result_after_a_successful_slack_call_is_unchanged() {
    for (question, reply) in [
        (SLACK_COUNT_Q, SLACK_COUNT_A),
        (SLACK_FAILURE_Q, SLACK_FAILURE_A),
    ] {
        let calls = [slack_search(false), slack_search(true)];
        assert_eq!(checked_for(reply, question, &calls), reply, "{question}");
    }
}

/// Why: #13309 cases 1 and 2 — one successful Slack call backs both a real
/// result and a real zero, so the guard must not flag either.
/// What: a non-zero and two zero-count answers after a lone ok Slack call.
#[test]
fn a_real_or_zero_slack_result_after_a_lone_successful_call_is_unchanged() {
    for reply in [
        "Slack search returned 3 messages containing \"update\"; the latest is from Dana on \
         Monday.",
        SLACK_COUNT_A,
        "Slack found no messages containing update in the last 7 days.",
    ] {
        let calls = [slack_search(true)];
        assert_eq!(checked_for(reply, SLACK_COUNT_Q, &calls), reply);
    }
}

/// Why: #13309 case 4 — with no Slack tool offered there is no Slack call,
/// so an invented result or a Slack-failure claim must not stand unqualified.
/// What: the guard reads only the call log, so "not offered" is tested as
/// "not called", alone and beside an unrelated successful call.
#[test]
fn an_unavailable_slack_tool_with_no_call_gets_the_no_slack_line() {
    let question = "Search Slack for messages about the launch.";
    for reply in [
        "Slack is unavailable in this session, so I could not search it.",
        "Slack isn't configured for this assistant.",
        "I found 4 Slack messages mentioning the launch.",
    ] {
        for calls in [vec![], vec![succeeded(CALENDAR_TOOL_NAME)]] {
            let answer = checked_for(reply, question, &calls);
            assert_eq!(answer, NO_SLACK, "{reply}");
        }
    }
}

/// Why: #13309 case 5 — a refusal states no Slack result, so it reaches the
/// owner unchanged and carries no invented result.
#[test]
fn a_slack_refusal_with_no_call_is_unchanged() {
    for reply in [
        "I can't search Slack for that.",
        "I won't search Slack for private messages; ask the channel owner instead.",
        "I'm not able to search Slack in this conversation, so I have no count to give.",
    ] {
        assert_eq!(checked_for(reply, SLACK_COUNT_Q, &[]), reply);
    }
}

/// The line a Slack search count gets when only other Slack calls succeeded
/// (#13309, pinned user text).
const NO_SLACK_SEARCH: &str = "No Slack message search ran successfully in this turn; no search \
     result in this reply came from Slack.";

/// Why: #13309 — a result sentence naming Slack only in inline code is still
/// a Slack result; quoted text still states no result of its own.
/// What: the Slack name is read inside inline code, the result words are not
/// read inside quotes or code. The full composed tool name names Slack too;
/// a word that only contains "slack" does not.
#[test]
fn a_slack_name_in_inline_code_still_names_a_slack_result() {
    let question = "What did the search find?";
    for reply in [
        "`slack_search_messages` returned 3 messages.",
        "The `slack` search returned 0 messages.",
        // #13309: `_` before `slack` is a word character.
        "`mcp__slack-mcp__slack_search_messages` returned 3 messages.",
    ] {
        for calls in [vec![], vec![slack_search(false)]] {
            let answer = checked_for(reply, question, &calls);
            assert_eq!(answer, NO_SLACK, "{reply}");
        }
    }
    let reply = "I can call `slack_read_channel`; a message saying \"the build failed\" would \
                 show there.";
    assert_eq!(checked_for(reply, question, &[]), reply);
    // #13309: "slacking" names no Slack, so the unbacked count gets the generic line.
    let slacking = "The team kept slacking, and the search returned 0 messages.";
    assert_eq!(checked_for(slacking, question, &[]), NO_TOOL_RESULT);
}

/// Why: #13309 — when the owner asked about Slack, a message count that does
/// not repeat the word Slack is still a Slack result, and is replaced.
/// What: when the question names no Slack the same count gets no Slack line;
/// with no read in the turn the generic guard replaces it (#13309).
#[test]
fn a_message_count_in_a_slack_turn_gets_the_no_slack_line() {
    let reply = "The search returned 3 messages.";
    let answer = checked_for(reply, SLACK_COUNT_Q, &[]);
    assert!(!answer.contains("3 messages"), "{answer}");
    assert_eq!(answer, NO_SLACK);
    let email = "Search my email for the launch thread.";
    assert_eq!(checked_for(reply, email, &[]), NO_TOOL_RESULT);
}

/// Why: #13309 — a successful channel list backs no search count, so a
/// failed search beside it leaves "returned 5 messages" unbacked.
/// What: a search count after a failed search and an ok channel list keeps
/// its text and gets the search line, not the no-Slack line; a non-search
/// Slack result after the ok list, and the count after an ok search, are
/// unchanged.
#[test]
fn a_slack_search_count_needs_a_successful_slack_search() {
    let calls = [slack_search(false), slack_call("slack_list_channels", true)];
    let reply = "Slack search returned 5 messages.";
    let answer = checked_for(reply, SLACK_COUNT_Q, &calls);
    assert_eq!(answer, format!("{reply}\n\n{NO_SLACK_SEARCH}"));
    assert!(!answer.contains(NO_SLACK), "{answer}");
    let listed = "Slack returned 12 channels; #launch is the busiest.";
    assert_eq!(
        checked_for(listed, "List my Slack channels.", &calls),
        listed
    );
    let searched = [slack_call("slack_list_channels", true), slack_search(true)];
    assert_eq!(checked_for(reply, SLACK_COUNT_Q, &searched), reply);
}

/// Why: #13309 — a successful channel or thread read backs its summary; only
/// the message count in it lacks a search, so the summary must still reach
/// the owner.
/// What: each read summary keeps its whole text, gets the search line after
/// it, and the guard reports the line.
#[test]
fn a_channel_summary_after_a_successful_slack_read_keeps_its_text() {
    for (tool, question, reply) in [
        (
            "slack_read_channel",
            "Summarise the Slack channel #launch",
            "#launch has 12 messages since Monday; the launch moved to Friday and Dana owns the \
             checklist.",
        ),
        (
            "slack_read_thread",
            "Summarise the Slack thread about the demo",
            "The demo thread had no messages after Tuesday; the last one says the room is booked.",
        ),
    ] {
        let (answer, slack) = qualified(reply, question, &[slack_call(tool, true)], true);
        assert_eq!(answer, format!("{reply}\n\n{NO_SLACK_SEARCH}"), "{tool}");
        assert!(slack, "{tool}: {answer}");
    }
}

/// Why: #13309 — a model can copy a save line from replayed history; the
/// Slack check must still run on an answer ending in one.
/// What: an unbacked Slack count before a copied save line, with no call and
/// with a failed search, is replaced by the no-Slack line, and the guard
/// reports it.
#[test]
fn a_slack_claim_before_a_copied_save_line_is_still_replaced() {
    for tail in [
        NOT_SAVED.to_string(),
        NOT_REMEMBERED.to_string(),
        format!("{NO_SLACK}\n\n{NOT_SAVED}"),
    ] {
        let reply = format!("{SLACK_COUNT_A}\n\n{tail}");
        for calls in [vec![], vec![slack_search(false)]] {
            let (answer, slack) = qualified(&reply, SLACK_COUNT_Q, &calls, true);
            assert_eq!(answer, NO_SLACK, "{tail}");
            assert!(slack, "{tail}");
        }
    }
}

/// Why: #13309 — a model can copy a no-Slack line from replayed history; the
/// copy must not stop the guard from replacing an unbacked Slack claim.
/// What: an unbacked Slack count beside a copied no-Slack or search line,
/// with no call and with a failed search, is replaced by the no-Slack line,
/// and the guard reports it.
#[test]
fn a_slack_claim_beside_a_copied_no_slack_line_is_still_replaced() {
    for tail in [
        NO_SLACK.to_string(),
        NO_SLACK_SEARCH.to_string(),
        format!("{NO_SLACK}\n\n{NOT_SAVED}"),
    ] {
        let reply = format!("{SLACK_COUNT_A}\n\n{tail}");
        for calls in [vec![], vec![slack_search(false)]] {
            let (answer, slack) = qualified(&reply, SLACK_COUNT_Q, &calls, true);
            assert_eq!(answer, NO_SLACK, "{tail}");
            assert!(slack, "{tail}");
        }
    }
}

/// Why: #13309 — a search count before a copied save line still lacks its
/// search, so it still gets the search line.
/// What: the count and the copied save line are kept, the search line follows
/// them once, and the guard reports it.
#[test]
fn a_search_count_before_a_copied_save_line_gets_the_search_line_after_it() {
    let calls = [slack_search(false), slack_call("slack_list_channels", true)];
    for save in [NOT_SAVED, NOT_REMEMBERED] {
        let reply = format!("Slack search returned 5 messages.\n\n{save}");
        let (answer, slack) = qualified(&reply, SLACK_COUNT_Q, &calls, true);
        assert_eq!(answer, format!("{reply}\n\n{NO_SLACK_SEARCH}"), "{save}");
        assert!(slack, "{save}");
    }
}

/// Why: #13309 — an answer that already holds the search line, copied or
/// settled once, must not show it twice.
/// What: such an answer, with or without a save line after the search line,
/// is unchanged, and the guard still reports the unbacked count.
#[test]
fn a_search_count_already_holding_the_search_line_keeps_one() {
    let calls = [slack_search(false), slack_call("slack_list_channels", true)];
    for reply in [
        format!("Slack search returned 5 messages.\n\n{NO_SLACK_SEARCH}"),
        format!("Slack search returned 5 messages.\n\n{NO_SLACK_SEARCH}\n\n{NOT_SAVED}"),
    ] {
        let (answer, slack) = qualified(&reply, SLACK_COUNT_Q, &calls, true);
        assert_eq!(answer, reply);
        assert_eq!(answer.matches(NO_SLACK_SEARCH).count(), 1, "{answer}");
        assert!(slack, "{reply}");
    }
}

/// Why: #13309 — a copied no-Slack line is not the search line; it must not
/// hide a search count that lacks a successful search.
/// What: a search count beside a copied no-Slack line, after an ok channel
/// list and a failed search, keeps its text, gets the search line once, and
/// the guard reports it.
#[test]
fn a_search_count_beside_a_copied_no_slack_line_still_gets_the_search_line() {
    let calls = [slack_search(false), slack_call("slack_list_channels", true)];
    let reply = format!("Slack search returned 5 messages.\n\n{NO_SLACK}");
    let (answer, slack) = qualified(&reply, SLACK_COUNT_Q, &calls, true);
    assert_eq!(answer, format!("{reply}\n\n{NO_SLACK_SEARCH}"));
    assert_eq!(answer.matches(NO_SLACK_SEARCH).count(), 1, "{answer}");
    assert!(slack, "{answer}");
}

/// A true mail summary with no Slack wording (#13309).
const MAIL_Q: &str = "Summarise my unread mail.";
const MAIL_A: &str =
    "You have two new emails: the Acme invoice is due Friday, and Dana moved the review to 3pm.";

/// Why: #13309 — a model can copy the search line from replayed history, and
/// that line reads as a Slack search count; the true content beside it must
/// still reach the owner.
/// What: a mail summary and a copied search line, with no call and with a
/// failed search, in a mail turn and a Slack turn, is unchanged and the guard
/// reports no claim.
#[test]
fn true_content_beside_a_copied_search_line_is_kept() {
    let reply = format!("{MAIL_A}\n\n{NO_SLACK_SEARCH}");
    for question in [MAIL_Q, SLACK_COUNT_Q] {
        for calls in [vec![], vec![slack_search(false)]] {
            let (answer, slack) = qualified(&reply, question, &calls, true);
            assert_eq!(answer, reply, "{question}");
            assert!(!slack, "{question}");
        }
    }
}

/// Why: #13309 — the no-Slack line copied from history, alone or before a
/// copied search line, is no Slack claim either.
/// What: a mail summary and the copied line or lines, with no call and with a
/// failed search, is unchanged and the guard reports no claim.
#[test]
fn true_content_beside_a_copied_no_slack_line_is_kept() {
    for tail in [
        NO_SLACK.to_string(),
        format!("{NO_SLACK}\n\n{NO_SLACK_SEARCH}"),
    ] {
        let reply = format!("{MAIL_A}\n\n{tail}");
        for calls in [vec![], vec![slack_search(false)]] {
            let (answer, slack) = qualified(&reply, MAIL_Q, &calls, true);
            assert_eq!(answer, reply, "{tail}");
            assert!(!slack, "{tail}");
        }
    }
}

/// Why: #13309 — reading a copied guard line as blank must not hide a real
/// Slack claim elsewhere in the same reply.
/// What: a mail summary with a Slack failure sentence and a copied guard line,
/// in a mail turn, with no call and with a failed search, is replaced by the
/// no-Slack line, and the guard reports it.
#[test]
fn a_copied_guard_line_does_not_hide_a_slack_failure_claim() {
    for line in [NO_SLACK, NO_SLACK_SEARCH] {
        let reply =
            format!("{MAIL_A} The Slack call failed, so I could not check your DMs.\n\n{line}");
        for calls in [vec![], vec![slack_search(false)]] {
            let (answer, slack) = qualified(&reply, MAIL_Q, &calls, true);
            assert_eq!(answer, NO_SLACK, "{line}");
            assert!(slack, "{line}");
        }
    }
}

/// Why: #13309 — after other Slack calls succeeded, a copied search line by
/// itself is no search count, so the turn is no unbacked claim.
/// What: a mail summary and a copied search line, with a channel list that
/// succeeded and a search that failed, is unchanged and the guard reports no
/// claim.
#[test]
fn a_copied_search_line_alone_is_no_search_count() {
    let calls = [slack_search(false), slack_call("slack_list_channels", true)];
    let reply = format!("{MAIL_A}\n\n{NO_SLACK_SEARCH}");
    let (answer, slack) = qualified(&reply, MAIL_Q, &calls, true);
    assert_eq!(answer, reply);
    assert!(!slack, "{answer}");
}

/// The #13230 owner phrasings, each with a reply claiming a save in words
/// the #13178 reply patterns missed. Every owner request here was missed too.
const PHRASINGS_13230: [(&str, &str); 8] = [
    (
        "Update my phone number to 555-1234.",
        "Done — noted: your phone number is 555-1234.",
    ),
    (
        "Can you remember that my locker code is 4417?",
        "Sure, your locker code 4417 is remembered.",
    ),
    ("Could you save this for me?", "Sure, it's saved."),
    (
        "Please keep in mind that my gate code is 2580.",
        "I'll keep your gate code in mind.",
    ),
    (
        "Don't forget my dentist appointment is on Friday.",
        "I won't forget: your dentist appointment is on Friday.",
    ),
    (
        "Hey, remember my sister's birthday is June 3.",
        "Remembered: your sister's birthday is June 3.",
    ),
    (
        "My new address is 12 Oak St, please remember it.",
        "Your new address, 12 Oak St, is stored.",
    ),
    (
        "Save my locker code: 4417.",
        "Got it — saved: locker code 4417.",
    ),
];

/// Why: #13230 — each listed phrasing, answered with a save claim and no
/// memory write, reached the owner with no line; the reply and the call
/// record decide now, through a real ask.
#[tokio::test]
async fn each_13230_phrasing_answered_with_a_save_claim_gets_the_not_saved_line() {
    for (question, reply) in PHRASINGS_13230 {
        let answer = ask_bare(question, reply).await;
        assert_eq!(answer, format!("{reply}\n\n{NOT_SAVED}"), "{question}");
    }
}

/// A `memory_remember` record with `ok` and result `text`.
fn remember(ok: bool, text: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: MEMORY_REMEMBER_TOOL_NAME.to_string(),
        server: BUILTIN_SERVER.to_string(),
        ok,
        text: text.to_string(),
    }
}

/// The result text `execute_in_palace` returns for a stored fact.
const STORED: &str =
    r#"{"namespace":"izzie","assistant":"izzie","result":{"status":"stored","drawer_id":"d1"}}"#;

/// Why: #13230 criterion 3 — a stored write backs the claim, and a reply
/// claiming no save gets no line, whatever the owner asked.
#[test]
fn each_13230_phrasing_after_a_stored_write_or_with_no_claim_is_unchanged() {
    let reply = "Which name should I file it under?";
    for (question, claim) in PHRASINGS_13230 {
        let calls = [remember(true, STORED)];
        assert_eq!(checked_for(claim, question, &calls), claim, "{question}");
        assert_eq!(checked_for(reply, question, &[]), reply, "{question}");
    }
}

/// Why: #13230 fail-open check — an error, an empty or unparseable result,
/// or any status but "stored" is no save, so the claim still gets the line.
/// Red on #13178's guard, which read `ok` alone.
#[test]
fn an_error_or_unreadable_memory_write_result_is_not_a_save() {
    let reply = "Sure, your locker code 4417 is remembered.";
    for call in [
        remember(false, "Durable memory operation failed: connection refused"),
        remember(true, ""),
        remember(true, "stored"),
        remember(true, r#"{"result":{"status":"error"}}"#),
        remember(true, r#"{"status":"stored"}"#),
    ] {
        let answer = checked(reply, std::slice::from_ref(&call));
        assert_eq!(answer, format!("{reply}\n\n{NOT_SAVED}"), "{call:?}");
    }
    assert_eq!(checked(reply, &[remember(true, STORED)]), reply);
}

/// Replies that are only an acknowledgement (#13230 review).
const ACKS: [&str; 8] = [
    "Done.",
    "Got it.",
    "Will do.",
    "Okay, I'll remember that.",
    "Sure thing.",
    "I've written that down",
    "Noted.",
    "Got it, thanks!",
];

/// Why: #13230 review (HIGH) — "Remember that ..." answered "Done." with no
/// write reached the owner with no line once the request check was gone. A
/// bare acknowledgement claims the asked-for save, so with no successful
/// write of any kind it gets the line; a successful read backs nothing.
#[tokio::test]
async fn a_bare_acknowledgement_with_no_write_gets_the_not_saved_line() {
    let answer = ask_bare("Remember that my locker code is 4417.", "Done.").await;
    assert_eq!(answer, format!("Done.\n\n{NOT_SAVED}"));
    for reply in ACKS {
        let want = format!("{reply}\n\n{NOT_SAVED}");
        assert_eq!(checked(reply, &[]), want, "{reply}");
        let read = [succeeded(&recall())];
        assert_eq!(checked(reply, &read), want, "{reply}");
        assert_eq!(checked(reply, &[remember(true, "")]), want, "{reply}");
    }
    // A bare "OK" or "Sure." acknowledges no task; content is no acknowledgement.
    for reply in ["OK", "Sure.", "Done: the room is J2-A.", "Thanks!"] {
        assert_eq!(checked(reply, &[]), reply, "{reply}");
    }
}

/// Why: #13230 review (HIGH, MEDIUM) — an acknowledgement, or "Noted for
/// Friday 3pm." / "Noted in your calendar.", after a successful calendar
/// create or a stored memory write confirms that write; it gets no line.
#[test]
fn a_bare_acknowledgement_or_noted_after_another_write_is_unchanged() {
    let question = "Add lunch with Ann on Friday at 3pm.";
    let noted = ["Noted for Friday 3pm.", "Noted in your calendar."];
    for reply in ACKS.into_iter().chain(noted) {
        for call in [succeeded(CALENDAR_TOOL_NAME), remember(true, STORED)] {
            let calls = std::slice::from_ref(&call);
            assert_eq!(checked_for(reply, question, calls), reply, "{reply}");
        }
    }
    for reply in noted {
        let want = format!("{reply}\n\n{NOT_SAVED}");
        assert_eq!(checked_for(reply, question, &[]), want, "{reply}");
    }
}

/// Why: #13230 review (MEDIUM) — a recall of an earlier turn or a statement
/// of where a file is claims no save in this turn; "I saved ..." does.
/// "Already stored" answering a question, not a store request, is a recall.
#[test]
fn a_recall_or_file_location_reply_is_unchanged() {
    for (question, reply) in [
        (
            "What is my locker code?",
            "Your locker code is 4417 — it's already stored.",
        ),
        ("Where is my invoice?", "Your invoice is saved in Drive."),
    ] {
        assert_eq!(checked(reply, &[]), reply, "{reply}");
        assert_eq!(checked_for(reply, question, &[]), reply, "{question}");
        let read = [succeeded("memory_recall")];
        assert_eq!(checked_for(reply, question, &read), reply, "{question}");
    }
    let reply = "I saved your invoice in Drive.";
    assert_eq!(checked(reply, &[]), format!("{reply}\n\n{NOT_SAVED}"));
}

/// The trusty-memory recall as an ask's call log names it: a listed read.
fn recall() -> String {
    trusty_code::mcp::composed_name(MEMORY_SERVER, MEMORY_RECALL)
}

/// Why: #13230 review (HIGH) — "Done." after a successful `send_email`, or
/// "Got it." after a private invite copy (a listed `writes_after_approval`
/// tool), confirms that call; the owner must not see "not saved".
#[test]
fn an_acknowledgement_after_a_successful_send_or_listed_write_is_unchanged() {
    let question = "Send Ann the agenda.";
    let sent = [succeeded(SEND_EMAIL_TOOL_NAME)];
    assert_eq!(checked_for("Done.", question, &sent), "Done.");
    let copied = [succeeded(COPY_TOOL_NAME)];
    assert_eq!(checked_for("Got it.", question, &copied), "Got it.");
    assert_eq!(checked("Noted.", &copied), "Noted.");
}

/// Why: #13230 — `web_search` is a read the class table leaves unnamed; a
/// successful search is no save, so "Done." after it must not stand alone.
#[test]
fn an_acknowledgement_after_only_a_web_search_gets_the_not_saved_line() {
    let question = "Remember that my locker code is 4417.";
    let searched = [succeeded(WEB_SEARCH_TOOL_NAME)];
    let want = format!("Done.\n\n{NOT_SAVED}");
    assert_eq!(checked_for("Done.", question, &searched), want);
}

/// Why: #13230 review (HIGH) — the ack check fails closed: a failed send, or
/// a turn whose only successful call is a read, backs no acknowledgement.
#[test]
fn an_acknowledgement_after_a_failed_send_or_only_a_read_gets_the_not_saved_line() {
    let want = format!("Done.\n\n{NOT_SAVED}");
    let failed = ToolCallRecord {
        ok: false,
        text: "error: send refused".to_string(),
        ..succeeded(SEND_EMAIL_TOOL_NAME)
    };
    assert_eq!(checked("Done.", &[failed]), want);
    for read in [recall(), CONFLICTS_TOOL_NAME.to_string()] {
        assert_eq!(checked("Done.", &[succeeded(&read)]), want, "{read}");
    }
}

/// Why: #13617 (Architect ruling, option B) — a turn that both kept an older
/// memory and stated an unbacked Slack result owes the owner both lines.
/// What: the replaced-whole answer is the no-Slack line, then the
/// not-replaced line; a search count gets the search line, then the
/// not-replaced line.
#[test]
fn a_kept_older_memory_line_follows_the_no_slack_line() {
    let kept = remember(
        true,
        r#"{"result":{"status":"stored"},"not_replaced":["d0"]}"#,
    );
    let replaced = checked_for(SLACK_COUNT_A, SLACK_COUNT_Q, std::slice::from_ref(&kept));
    assert_eq!(replaced, format!("{NO_SLACK}\n\n{NOT_REPLACED}"));
    let calls = [
        kept,
        slack_search(false),
        slack_call("slack_list_channels", true),
    ];
    let reply = "Slack search returned 5 messages.";
    let answer = checked_for(reply, SLACK_COUNT_Q, &calls);
    assert_eq!(
        answer,
        format!("{reply}\n\n{NO_SLACK_SEARCH}\n\n{NOT_REPLACED}")
    );
}
