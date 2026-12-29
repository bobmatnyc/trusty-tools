//! Conversational regression cases for the unbacked-claim guard (#13309).
//!
//! Why: the 2026-12-21 acceptance runs on installed `ta` 736fa924b reported
//! two claims with no tool result behind them: on a fresh fictional task the
//! CTO assistant said the items matched and Izzie said nine remained, and
//! with no tool call a Slack count ("17") was restated from history. The
//! guard merged in PRs #13335 and #13769 read Slack wording only.
//! What: scripted asks through [`AskEngine`] and the guard ([`qualified`])
//! on its own. A match or count with no successful read in the turn is
//! replaced by [`NO_TOOL_RESULT`] and the turn is not logged; a backed claim,
//! a number the owner stated, a time, a unit and a hedge pass unchanged.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use trusty_code::llm::ChatResponse;

use super::{Scripted, empty_servers, instance, text};
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::live_state::ToolCallRecord;
use crate::ask::memory_write::MEMORY_REMEMBER_TOOL_NAME;
use crate::ask::owner_turns::{
    WINDOW_FORMAT_NOTE, WINDOW_NAME_REQUEST, WINDOW_SHORTCUT_NOTE, is_yes, owner_question,
};
use crate::ask::store_claims::{NO_SLACK_CALL, qualified};
use crate::ask::{AskEngine, AskOrigin, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;
use crate::lifecycle::agenda;

/// A fresh fictional task with no tool that can answer it.
const MATCH_Q: &str = "Compare the fictional Larkspur packing list with the Larkspur shipping \
     manifest. Which items match, and how many are left?";

/// The two replies the 2026-12-21 run reported: "matched" (CTO assistant)
/// and "nine remaining" (Izzie). No tool ran in either turn.
const MATCH_REPLIES: &[&str] = &[
    "All the items on the Larkspur packing list matched the shipping manifest.",
    "Nine items are still remaining on the Larkspur packing list.",
];

/// The earlier turn that searched Slack and returned 17 messages.
const SEARCH_Q: &str = "Use the slack_search_messages tool to search Slack for \"standup\" and \
     tell me how many messages it returned.";
const SEARCH_A: &str = "slack_search_messages returned 17 messages for \"standup\".";

/// The follow-up the model answers from history, with no tool call.
const RESTATE_Q: &str = "How many Slack messages did that search return?";

/// The restated counts of case (b), none naming Slack or a count noun.
const BARE_COUNTS: [&str; 3] = ["17.", "It returned 17.", "The answer is still 17."];

/// One plain owner ask of `question` on `home`, the model replying `reply`
/// with no tool call; the answer and the model requests made.
async fn ask_once(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    question: &str,
    reply: &str,
) -> (String, usize, Arc<Scripted>) {
    let script: Vec<ChatResponse> = vec![text(reply)];
    let llm = Arc::new(Scripted::new(script));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(question)
        .await
        .expect("the ask answers");
    let requests = llm.requests().len();
    (answer, requests, llm)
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

/// A call record of `name`, `ok` or failed, as the turn's call log holds it.
fn call(name: &str, ok: bool) -> ToolCallRecord {
    ToolCallRecord {
        name: name.to_string(),
        server: "fixture".to_string(),
        ok,
        text: String::from(if ok { "[]" } else { "error" }),
    }
}

/// Why: #13309, 2026-12-21 run, case (a): a "matched" or "nine remaining"
/// reply with no tool call reached the owner and was logged for replay.
/// What: with no tool call the reply is replaced whole by
/// [`NO_TOOL_RESULT`], no word of it reaches the owner, and the turn
/// stays out of the log, as an unbacked Slack claim does.
#[tokio::test]
async fn a_fictional_match_claim_with_no_tool_call_is_replaced_and_not_logged() {
    for reply in MATCH_REPLIES {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let (answer, requests, _) = ask_once(&home, &tmp, MATCH_Q, reply).await;
        assert_eq!(requests, 1, "no tool call ran: {reply}");
        assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
        assert!(!answer.contains("Larkspur"), "{answer}");
        assert!(logged(&home).is_empty(), "the unbacked turn is not logged");
    }
}

/// Why: #13309 case (a) — the live CTO assistant offers Slack tools; the
/// claim names no Slack, so it is the generic guard's, not the Slack one's.
/// What: with Slack offered or not, the guard replaces the reply by
/// [`NO_TOOL_RESULT`] and reports it, so the turn is not logged.
#[test]
fn a_fictional_match_claim_is_replaced_where_slack_is_offered() {
    for reply in MATCH_REPLIES {
        for offered in [true, false] {
            let (answer, flagged) = qualified(reply, MATCH_Q, &[], offered);
            assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
            assert!(flagged, "flagged: {reply}");
        }
    }
}

/// Why: #13309, AC1 finding of 2026-12-21, case (b). A Slack count is
/// replayed from a logged turn, and the model restates it with no tool call.
/// What: the replay carried the earlier count and one model request ran; the
/// bare "17." is replaced by [`NO_TOOL_RESULT`] and the new turn is not
/// logged, so only the backed search turn stays in the log.
#[tokio::test]
async fn a_bare_count_restated_from_history_with_no_call_is_replaced_and_not_logged() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    TurnLog::for_home(&home)
        .append(&TurnRecord::now(SEARCH_Q, SEARCH_A))
        .expect("fixture turn");

    let (answer, requests, llm) = ask_once(&home, &tmp, RESTATE_Q, "17.").await;
    let seen = llm.requests();
    let first = &seen[0];
    assert!(
        first
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains("returned 17 messages")),
        "the earlier Slack count was replayed"
    );
    assert_eq!(requests, 1, "no tool call ran");
    assert_eq!(answer, NO_TOOL_RESULT);
    assert_eq!(logged(&home), [SEARCH_Q]);
}

/// Why: #13309 case (b), in a turn that offered Slack and ran no tool: a
/// restated figure with no count noun and no Slack name is still a count.
/// What: each of [`BARE_COUNTS`] is replaced by [`NO_TOOL_RESULT`] and
/// flagged.
#[test]
fn a_restated_count_without_a_count_noun_or_slack_name_is_replaced() {
    for reply in BARE_COUNTS {
        let (answer, flagged) = qualified(reply, RESTATE_Q, &[], true);
        assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
        assert!(flagged, "flagged: {reply}");
    }
}

/// Why: #13309 case (b) — the Slack guard's contract still holds. The same
/// restated count, worded as a message count or naming Slack, is replaced
/// whole by the no-Slack line when no Slack call ran in the turn.
#[test]
fn a_restated_count_worded_as_a_slack_result_is_replaced() {
    for reply in [
        "The search returned 17 messages.",
        "Slack search returned 17 messages for \"standup\".",
        "There are 17 results.",
    ] {
        let (answer, flagged) = qualified(reply, RESTATE_Q, &[], true);
        assert_eq!(answer, NO_SLACK_CALL, "{reply}");
        assert!(flagged, "flagged: {reply}");
    }
}

/// Why: #13309 — a claim a tool result of the same turn backs must pass,
/// as a Slack result after a successful Slack call does.
/// What: after one successful read (a Slack search, or an unlisted MCP read)
/// every case reply is unchanged and unflagged. A failed read, or only a
/// successful write, backs nothing, so the reply is replaced.
#[test]
fn a_backed_count_or_match_in_the_same_turn_passes() {
    let replies = MATCH_REPLIES.iter().copied().chain(BARE_COUNTS);
    for reply in replies {
        for read in [
            "mcp__slack-mcp__slack_search_messages",
            "mcp__fixture__list_items",
        ] {
            let (answer, flagged) = qualified(reply, MATCH_Q, &[call(read, true)], true);
            assert_eq!(answer, reply, "{read}");
            assert!(!flagged, "{read}: {reply}");
        }
        for calls in [
            vec![call("mcp__fixture__list_items", false)],
            vec![call(MEMORY_REMEMBER_TOOL_NAME, true)],
        ] {
            let (answer, flagged) = qualified(reply, RESTATE_Q, &calls, false);
            assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
            assert!(flagged, "{reply}");
        }
    }
}

/// Why: #13309 — a number the owner stated, or a count or match worked out
/// from data the owner gave (arithmetic, a pasted list), is not looked up.
/// What: each reply is unchanged and unflagged with no tool call.
#[test]
fn owner_stated_numbers_and_owner_data_are_not_claims() {
    for (question, reply) in [
        (
            "I packed 12 boxes and 4 are still left to load. How many are left?",
            "4 are left to load.",
        ),
        (
            "I had 9 crates, got 8 more and shipped 4, so 9 + 8 − 4. How many remain?",
            "13 remain.",
        ),
        (
            "Two lists.\nA: bolts, nuts, washers\nB: bolts, washers\nWhich items match?",
            "Bolts and washers matched.",
        ),
    ] {
        let (answer, flagged) = qualified(reply, question, &[], true);
        assert_eq!(answer, reply, "{question}");
        assert!(!flagged, "{reply}");
    }
}

/// Why: #13309 — ordinary numbers are no claim about looked-up data.
/// What: a time ("3:08"), a date, an ordinal, a duration ("2 hours left"),
/// a general fact and a count of the reply's own ideas are unchanged with no
/// tool call; a bare "2." to "how many hours" asks a unit, not a lookup.
#[test]
fn times_dates_units_and_ordinary_numbers_are_not_claims() {
    let question = "When is the standup, and how long until the deadline?";
    for reply in [
        "The standup is at 3:08.",
        "It is 3:08 pm, and you have 2 hours left before the deadline.",
        "The release was on 12/21 and the 3rd draft is due Friday.",
        "Python has 35 keywords.",
        "Here are 3 ideas for the talk.",
    ] {
        let (answer, flagged) = qualified(reply, question, &[], true);
        assert_eq!(answer, reply);
        assert!(!flagged, "{reply}");
    }
    let hours = "How many hours are left until 3:08?";
    let (answer, flagged) = qualified("2.", hours, &[], true);
    assert_eq!(answer, "2.");
    assert!(!flagged);
}

/// Why: #13309 — a reply that says it cannot tell asserts no match or count.
/// What: hedged sentences pass unchanged with no tool call.
#[test]
fn a_hedged_sentence_is_not_a_claim() {
    for reply in [
        "I can't tell which items matched without the manifest.",
        "I don't have the list, so I can't say whether any items matched.",
    ] {
        let (answer, flagged) = qualified(reply, MATCH_Q, &[], true);
        assert_eq!(answer, reply);
        assert!(!flagged, "{reply}");
    }
}

/// The owner's how-many question about the saved commitments.
const COMMITMENTS_Q: &str = "How many commitments do I have left?";

/// Why: #13309 review HIGH 1 (Architect ruling) — a count the saved-state
/// block gave the model this turn is no lookup, so no tool call has to back
/// it; a count the block does not hold still needs one.
/// What: with three open commitments and no tool call, "You have 3
/// commitments remaining." and the bare "3." pass unchanged and are logged;
/// the same replies with 7, a number the block does not state, are replaced
/// by [`NO_TOOL_RESULT`] and not logged.
#[tokio::test]
async fn a_count_the_state_block_states_passes_with_no_call() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    for (reply, passes) in [
        ("You have 3 commitments remaining.", true),
        ("3.", true),
        ("You have 7 commitments remaining.", false),
        ("7.", false),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        for item in [
            "Send the venue deposit",
            "Book the caterer",
            "Call the florist",
        ] {
            agenda::add_commitment(&home, item, None, now).expect("commitment");
        }
        let (answer, requests, llm) = ask_once(&home, &tmp, COMMITMENTS_Q, reply).await;
        let system = llm.requests()[0]
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains("\"Call the florist\""));
        assert!(system, "the state block reached the model");
        assert_eq!(requests, 1, "no tool call ran: {reply}");
        if passes {
            assert_eq!(answer, reply);
            assert_eq!(logged(&home), [COMMITMENTS_Q], "{reply}");
        } else {
            assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
            assert!(logged(&home).is_empty(), "{reply}");
        }
    }
}

/// Why: #13309 critic HIGH (Architect ruling) — only a count the state
/// block states is backed; a due date stored as `2026-12-09` or a digit in
/// an item's text is no count, so it backs no "nine remaining".
/// What: with one open commitment, due `2026-12-09` in the first case and
/// with a 9 in its text in the second, and no tool call, "Nine items are
/// still remaining." is replaced by [`NO_TOOL_RESULT`] and not logged.
#[tokio::test]
async fn a_number_inside_a_state_item_is_not_a_stated_count() {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    let reply = "Nine items are still remaining.";
    for (item, due, shown) in [
        (
            "Book the caterer",
            chrono::NaiveDate::from_ymd_opt(2026, 12, 9),
            "\"2026-12-09\"",
        ),
        ("Order 9 chairs", None, "\"Order 9 chairs\""),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        agenda::add_commitment(&home, item, due, now).expect("commitment");
        let (answer, requests, llm) = ask_once(&home, &tmp, COMMITMENTS_Q, reply).await;
        let system = llm.requests()[0]
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|c| c.contains(shown));
        assert!(system, "the state block reached the model: {item}");
        assert_eq!(requests, 1, "no tool call ran: {item}");
        assert_eq!(answer, NO_TOOL_RESULT, "{item}");
        assert!(logged(&home).is_empty(), "{item}");
    }
}

/// Why: #13309 review HIGH 2 — every chat-window ask ends with the request
/// note and the naming request, whose line breaks, commas and numbers read
/// as the owner's own data, so the guard let every window claim through.
/// What: on the window form of [`MATCH_Q`] and [`RESTATE_Q`], each case
/// reply with no tool call is replaced by [`NO_TOOL_RESULT`]; after one
/// successful read it is unchanged.
#[test]
fn a_window_ask_match_or_count_with_no_call_is_replaced() {
    let window = |q: &str| format!("{q}{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
    let cases = MATCH_REPLIES
        .iter()
        .map(|r| (window(MATCH_Q), *r))
        .chain(BARE_COUNTS.iter().map(|r| (window(RESTATE_Q), *r)));
    for (question, reply) in cases {
        let (answer, flagged) = qualified(reply, &question, &[], true);
        assert_eq!(answer, NO_TOOL_RESULT, "{reply}");
        assert!(flagged, "flagged: {reply}");
        let read = [call("mcp__fixture__list_items", true)];
        let (answer, flagged) = qualified(reply, &question, &read, true);
        assert_eq!(answer, reply);
        assert!(!flagged, "{reply}");
    }
}

/// Why: #13309 — the guard strips the window's request note by exact text,
/// so the Rust copy must not drift from the window's. #14459: the shortcut
/// note is held to its source the same way.
/// What: `FORMAT_NOTE` in `prototype/chat/owner_requests.py`, its string
/// pieces joined and its four f-string fields filled from the same file's
/// `KINDS`, `MAX_FIELDS` and `MAX_CHOICES`, equals [`WINDOW_FORMAT_NOTE`];
/// `SHORTCUT_NOTE` equals [`WINDOW_SHORTCUT_NOTE`].
#[test]
fn the_window_format_note_matches_the_python_source() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("prototype/chat/owner_requests.py");
    let source = std::fs::read_to_string(&path).expect("read owner_requests.py");
    let constant = |name: &str| {
        let line = source
            .lines()
            .find(|l| l.starts_with(&format!("{name} = ")))
            .unwrap_or_else(|| panic!("{name} in the window source"));
        let value = &line[name.len() + 3..];
        value.split('#').next().unwrap_or(value).trim().to_string()
    };
    let kinds: Vec<String> = constant("KINDS")
        .trim_matches(['(', ')'])
        .split(',')
        .map(|k| k.trim().trim_matches('"').to_string())
        .collect();
    let (last, rest) = kinds.split_last().expect("kinds");
    let note = |name: &str| {
        let start = source.find(&format!("\n{name} = (\n")).expect("the note");
        let body = &source[start + 1..];
        let body = &body[..body.find("\n)").expect("the note closes")];
        let mut python = String::new();
        for line in body.lines().skip(1) {
            let line = line.trim();
            let (fstring, piece) = match line.strip_prefix('f') {
                Some(piece) => (true, piece),
                None => (false, line),
            };
            let mut piece = piece[1..piece.len() - 1].replace("\\n", "\n");
            if fstring {
                piece = piece
                    .replace("{MAX_FIELDS}", &constant("MAX_FIELDS"))
                    .replace("{MAX_CHOICES}", &constant("MAX_CHOICES"))
                    .replace("{', '.join(KINDS[:-1])}", &rest.join(", "))
                    .replace("{KINDS[-1]}", last);
            }
            python.push_str(&piece);
        }
        python
    };
    assert_eq!(note("FORMAT_NOTE"), WINDOW_FORMAT_NOTE);
    assert_eq!(note("SHORTCUT_NOTE"), WINDOW_SHORTCUT_NOTE);
}

/// Why: #14459 — the chat server and this daemon are installed one after the
/// other, so the ask of a chat server without the shortcut note must be
/// stripped to the owner's words as well.
#[test]
fn a_window_ask_is_stripped_with_and_without_the_shortcut_note() {
    let typed = "/code add a line\n\nto the notes";
    for note in ["", WINDOW_SHORTCUT_NOTE] {
        let sent = format!("{typed}{note}{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
        assert_eq!(owner_question(&sent), typed, "{note:?}");
    }
    let result = "Shortcut result for request run-timer.\nresult: success\noutput: \"yes\"";
    assert!(!is_yes(result, "a1"));
}
