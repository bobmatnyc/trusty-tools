//! The claim checks on a turn with attached files (#14330).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use super::attachments_input_tests::{SESSION, png, upload};
use super::{Scripted, empty_servers, instance, text};
use crate::ask::attachments_input::ATTACHED_FILES;
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::coverage_totals::REMOVED;
use crate::ask::live_state::{FileRead, ToolCallRecord, Turn, UNVERIFIED, guard_answer};
use crate::ask::slack_read::{SEARCH_MESSAGES, SLACK_SERVER};
use crate::ask::source_labels::{Knowledge, check, conversation_note};
use crate::ask::store_claims::{NO_SLACK_CALL, NOT_SAVED, qualified_with_state};
use crate::ask::{AskEngine, AskOrigin, FilesSession, TurnLog};
use crate::assistants::AssistantHome;

const LIST_TASKS: &str = "mcp__gworkspace__list_tasks";
const ROWS_Q: &str = "How many rows are in this file?";
const ROWS_A: &str = "I found 12 rows.";
const LOG_Q: &str = "What went wrong here?";
const LOG_A: &str = "The Slack connector failed.";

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
        assert_eq!(kept, reply, "{file:?}");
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
        ..FileRead::default()
    }
}

fn text_file(text: &str) -> FileRead {
    FileRead {
        text: text.into(),
        image: false,
    }
}

/// Why: with a picture attached, a made-up Slack result or task count passed.
/// A log backs a Slack failure only while no Slack tool was called.
#[tokio::test]
async fn a_picture_backs_no_claim_about_a_live_source() {
    let slack = format!("mcp__{SLACK_SERVER}__{SEARCH_MESSAGES}");
    let failed = [call(&slack, SLACK_SERVER, false, "error")];
    let log = text_file("slack: connector failed");
    let slack_q = "What is new in Slack?";
    for (question, reply, calls, file, want) in [
        (
            slack_q,
            "Slack returned 5 messages.",
            &[][..],
            picture(),
            NO_SLACK_CALL,
        ),
        (
            slack_q,
            "Slack returned 5 messages.",
            &failed[..],
            picture(),
            NO_SLACK_CALL,
        ),
        (
            LOG_Q,
            "Slack returned 5 messages.",
            &[][..],
            log.clone(),
            NO_SLACK_CALL,
        ),
        (LOG_Q, LOG_A, &[][..], picture(), NO_SLACK_CALL),
        (LOG_Q, LOG_A, &failed[..], log.clone(), NO_SLACK_CALL),
        (LOG_Q, LOG_A, &[][..], log, LOG_A),
        (
            "How many tasks are open?",
            ROWS_A,
            &[][..],
            picture(),
            NO_TOOL_RESULT,
        ),
        (
            LOG_Q,
            "I found 3 tasks.",
            &[][..],
            picture(),
            NO_TOOL_RESULT,
        ),
        (ROWS_Q, ROWS_A, &[][..], picture(), ROWS_A),
    ] {
        let (answer, _) = qualified_with_state(reply, question, "", calls, true, Some(&file));
        assert_eq!(answer, want, "{question} {reply} {file:?} {calls:?}");
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let image = png();
    let file = Some(("a.png", image.as_slice()));
    let answer = ask(&tmp, &home, slack_q, "Slack returned 5 messages.", file).await;
    assert_eq!(answer, NO_SLACK_CALL);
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
