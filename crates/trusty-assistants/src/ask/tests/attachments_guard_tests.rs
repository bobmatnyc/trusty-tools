//! The claim checks on a turn with attached files (#14330).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::attachments_input_tests::{SESSION, png, upload};
use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::attachments_input::ATTACHED_FILES;
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::coverage_totals::REMOVED;
use crate::ask::file_claims::{FROM_FILE, FROM_FILES};
use crate::ask::live_state::{FileRead, ToolCallRecord, Turn, UNVERIFIED, guard_answer};
use crate::ask::slack_read::{SEARCH_MESSAGES, SLACK_SERVER};
use crate::ask::source_labels::{Knowledge, check, conversation_note};
use crate::ask::store_claims::{NO_SLACK_CALL, NOT_SAVED, qualified_with_state};
use crate::ask::{
    AskEngine, AskOrigin, FilesSession, OKG_SEARCH_TOOL_NAME, TurnLog, TurnRecord, recall_block,
};
use crate::assistants::AssistantHome;

const LIST_TASKS: &str = "mcp__gworkspace__list_tasks";
const ROWS_Q: &str = "How many rows are in this file?";
const ROWS_A: &str = "I found 12 rows.";
const LOG_Q: &str = "What went wrong here?";
const LOG_A: &str = "The Slack connector failed.";
const WEB_A: &str = "The web server returned 500 errors.";

/// `reply` as the owner sees it when it can only come from the one file.
fn with_line(reply: &str) -> String {
    format!("{reply}\n\n{FROM_FILE}")
}

/// One owner ask of `question` with the upload `file`, if any, whose model
/// replies `reply` with no tool call; the answer.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    reply: &str,
    file: Option<(&str, &[u8])>,
) -> String {
    let names = file.map(|(name, data)| upload(home, name, data));
    AskEngine::new(home.clone(), Arc::new(Scripted::new(vec![text(reply)])))
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_files_session(Some(FilesSession::parse(SESSION).unwrap()))
        .with_attachments(names.into_iter().collect())
        .ask(question)
        .await
        .unwrap()
}

/// Why: a count or a failure the answer read from the file was replaced by
/// "no tool looked this up", and the turn left out of the log.
/// The next turn has no file, so the same answers are replaced again.
#[tokio::test]
async fn an_answer_read_from_a_file_is_kept_for_that_turn_only() {
    let image = png();
    let csv = "row\n".repeat(12);
    for (question, reply, file, without) in [
        (ROWS_Q, ROWS_A, ("a.csv", csv.as_bytes()), NO_TOOL_RESULT),
        (ROWS_Q, ROWS_A, ("a.png", image.as_slice()), NO_TOOL_RESULT),
        (
            LOG_Q,
            LOG_A,
            ("a.log", b"slack: connector failed".as_slice()),
            NO_SLACK_CALL,
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let kept = ask(&tmp, &home, question, reply, Some(file)).await;
        // The log names Slack, so the line follows; the row count names nothing.
        let want = match reply {
            LOG_A => with_line(reply),
            _ => reply.to_string(),
        };
        assert_eq!(kept, want, "{file:?}");
        assert_eq!(TurnLog::for_home(&home).read().unwrap().len(), 1);
        assert_eq!(ask(&tmp, &home, question, reply, None).await, without);
    }
}

/// Why: a file is a source for what it says, never for something done. No
/// send and no save ran, so a claim of one is still marked.
#[tokio::test]
async fn a_file_backs_no_claim_of_a_write() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file: Option<(&str, &[u8])> = Some(("a.txt", b"mail sent. saved.".as_slice()));
    for (question, reply) in [
        ("Send this to Ann.", "Done."),
        ("Keep this.", "I've saved it."),
        ("Remember this.", "I've noted that for later."),
    ] {
        let (answer, _) =
            qualified_with_state(reply, question, "", &[], false, Some(&FileRead::default()));
        assert_eq!(answer, format!("{reply}\n\n{NOT_SAVED}"));
    }
    let answer = ask(&tmp, &home, "Send this to Ann.", "Done.", file).await;
    assert_eq!(answer, format!("Done.\n\n{NOT_SAVED}"));
}

/// Why: the path and total checks compare an answer with what the turn read,
/// and a text file is read as a tool result is. What it does not state is
/// still removed.
#[tokio::test]
async fn a_path_and_a_total_in_a_text_file_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file: Option<(&str, &[u8])> =
        Some(("a.txt", b"docs/plan.md: 2 of 3 files ready".as_slice()));
    let reply = "It names docs/plan.md and says 2 of 3 files are ready.";
    // A line on the document search may follow; the answer itself stands.
    let answer = ask(&tmp, &home, LOG_Q, reply, file).await;
    assert!(answer.starts_with(reply), "{answer}");
    let other = "It names docs/other.md. 3 of 3 files are ready.";
    let answer = ask(&tmp, &home, LOG_Q, other, file).await;
    assert!(!answer.contains("names docs/other.md"), "{answer}");
    assert!(answer.contains(REMOVED), "{answer}");
}

/// One read result of `name` on `server`.
fn call(name: &str, server: &str, ok: bool, text: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: server.into(),
        ok,
        text: text.into(),
    }
}

/// A delivered picture, or a delivered text file holding `text`.
fn picture() -> FileRead {
    FileRead {
        image: true,
        files: 1,
        ..FileRead::default()
    }
}

fn text_file(text: &str) -> FileRead {
    FileRead {
        text: text.into(),
        image: false,
        files: 1,
    }
}

/// Why: a correct answer about a file was replaced when it named a live
/// source, and the turn left out of the log. Without a file it still is.
#[tokio::test]
async fn a_correct_answer_about_a_file_is_kept_with_the_line() {
    let image = png();
    for (reply, file, without) in [
        (
            "The web server returned 500 errors after the deploy.",
            ("a.log", b"500 500".as_slice()),
            NO_TOOL_RESULT,
        ),
        (
            "I found 12 rows. The columns are name and email.",
            ("a.csv", b"name,email".as_slice()),
            NO_TOOL_RESULT,
        ),
        (
            "I found 3 tasks.",
            ("a.txt", b"a b c".as_slice()),
            NO_TOOL_RESULT,
        ),
        (
            "The email addresses do not match.",
            ("a.txt", b"a b".as_slice()),
            NO_TOOL_RESULT,
        ),
        (
            "It says the Slack connector failed.",
            ("a.png", image.as_slice()),
            NO_SLACK_CALL,
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let kept = ask(&tmp, &home, LOG_Q, reply, Some(file)).await;
        assert_eq!(kept, with_line(reply));
        assert_eq!(TurnLog::for_home(&home).read().unwrap().len(), 1, "{reply}");
        assert_eq!(ask(&tmp, &home, LOG_Q, reply, None).await, without);
    }
}

/// Why: a Slack result can be a picture's only while no Slack tool was called.
#[test]
fn a_slack_claim_with_a_file_stands_only_without_a_slack_call() {
    let reply = "Slack returned 5 messages.";
    let failed = [call(
        &format!("mcp__{SLACK_SERVER}__{SEARCH_MESSAGES}"),
        SLACK_SERVER,
        false,
        "error",
    )];
    let two = FileRead {
        files: 2,
        ..picture()
    };
    let already = with_line(reply);
    for (said, calls, file, want, slack) in [
        (reply, &[][..], picture(), with_line(reply), false),
        (
            reply,
            &[][..],
            two,
            format!("{reply}\n\n{FROM_FILES}"),
            false,
        ),
        (already.as_str(), &[][..], picture(), already.clone(), false),
        (
            reply,
            &failed[..],
            picture(),
            NO_SLACK_CALL.to_string(),
            true,
        ),
        (
            LOG_A,
            &failed[..],
            text_file("slack: failed"),
            NO_SLACK_CALL.to_string(),
            true,
        ),
    ] {
        let question = "What is new in Slack?";
        let got = qualified_with_state(said, question, "", calls, true, Some(&file));
        assert_eq!(got, (want.into(), slack), "{said} {calls:?}");
    }
}

/// Why: a failed calendar says nothing about a web server in a log. A count
/// that names neither the file nor a source may be the failed tool's.
#[test]
fn only_a_tool_of_the_named_source_decides() {
    let calendar = [call(
        "mcp__gworkspace__manage_events",
        "gworkspace",
        false,
        "error",
    )];
    let tasks = [call(LIST_TASKS, "gworkspace", false, "error")];
    let web = "The web server returned 500 errors.";
    let events = "The calendar returned 4 events.";
    let named = "The file has 12 rows left.";
    let replaced = || NO_TOOL_RESULT.to_string();
    for (reply, calls, want) in [
        (web, &calendar[..], with_line(web)),
        (LOG_A, &calendar[..], with_line(LOG_A)),
        (events, &calendar[..], replaced()),
        ("I found 3 tasks.", &tasks[..], replaced()),
        (ROWS_A, &calendar[..], replaced()),
        (named, &calendar[..], named.to_string()),
        (ROWS_A, &[][..], ROWS_A.to_string()),
    ] {
        let file = picture();
        let (answer, _) = qualified_with_state(reply, LOG_Q, "", calls, true, Some(&file));
        assert_eq!(answer, want, "{calls:?}");
    }
}

/// Why: a turn with a failed call may hold a sentence built on it, so it is
/// never replayed, even when the answer is kept as the file's.
#[tokio::test]
async fn a_kept_turn_with_a_failed_call_is_not_logged() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let name = upload(&home, "a.log", b"500 500");
    let failing = tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "" }));
    let answer = AskEngine::new(
        home.clone(),
        Arc::new(Scripted::new(vec![failing, text(WEB_A)])),
    )
    .with_mcp_config(empty_servers(&tmp))
    .with_origin(Some(AskOrigin::Cli))
    .with_files_session(Some(FilesSession::parse(SESSION).unwrap()))
    .with_attachments(vec![name])
    .ask(LOG_Q)
    .await
    .unwrap();
    assert_eq!(answer, with_line(WEB_A));
    assert!(TurnLog::for_home(&home).read().unwrap().is_empty());
}

/// Why: a claim is kept only with its line, so replay and recall give both to
/// a later ask, a long answer cut by recall included. A reply that repeats the
/// line sets off no guard.
#[tokio::test]
async fn a_kept_claim_comes_back_with_its_line() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file: Option<(&str, &[u8])> = Some(("a.log", b"500 500".as_slice()));
    let answer = ask(&tmp, &home, LOG_Q, WEB_A, file).await;
    assert_eq!(answer, with_line(WEB_A));
    let turns = TurnLog::for_home(&home).read().unwrap();

    let next = with_line("The log is long.");
    let llm = Arc::new(Scripted::new(vec![text(&next)]));
    let said = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .ask("And now?")
        .await
        .unwrap();
    assert_eq!(said, next);
    let request = &llm.requests()[0];
    assert_eq!(request.messages[2].content.as_deref(), Some(&*answer));

    let web_q = "Did the web server fail?";
    let block = recall_block(&turns, web_q).unwrap();
    assert!(block.contains(&format!("{WEB_A} {FROM_FILE}")), "{block}");
    let long = with_line(&format!("{WEB_A} {}", "word ".repeat(200)));
    let block = recall_block(&[TurnRecord::now(LOG_Q, &long)], web_q).unwrap();
    assert!(block.contains(WEB_A), "{block}");
    assert_eq!(block.matches(FROM_FILE).count(), 1, "{block}");
}

/// Why: a turn with a file skipped the task id check. An id is marked unless
/// the text file holds it, or a picture may show it and no live source is named.
#[test]
fn a_task_id_is_checked_on_a_turn_with_files() {
    let bare = "Its ID is t-5.";
    let task = "Your open task ID is t-5.";
    for (reply, file, marked) in [
        (bare, None, true),
        (bare, Some(text_file("id t-51")), true),
        (task, Some(text_file("id t-5 rent")), false),
        (task, Some(picture()), true),
        (bare, Some(picture()), false),
    ] {
        let turn = Turn {
            calls: vec![call(LIST_TASKS, "gworkspace", true, "{\"tasks\":[]}")],
            file,
            ..Turn::default()
        };
        let answer = guard_answer(reply, &turn, "What does it say?", "");
        assert_eq!(
            answer.contains(UNVERIFIED),
            marked,
            "{reply} {:?}",
            turn.file
        );
        assert_eq!(answer == reply, !marked, "{answer}");
    }
}

/// Why: the record of the attached files counted as a live tool, so any label
/// naming a live source stood. A label naming the file still does.
#[test]
fn an_attached_file_is_no_live_source() {
    let kb = Knowledge::default();
    for body in ["shot.png", "tasks.csv\nfrom my gmail inbox", "plan.txt"] {
        let files = [call(ATTACHED_FILES, "ta", true, body)];
        let note = conversation_note("Gmail", None);
        assert_eq!(
            check("Source: Gmail", &kb, &[LOG_Q], &files),
            format!("Source: {note}"),
            "{body}"
        );
        let name = body.lines().next().unwrap_or_default();
        let kept = format!("Source: {name}");
        assert_eq!(check(&kept, &kb, &[LOG_Q], &files), kept);
    }
}
