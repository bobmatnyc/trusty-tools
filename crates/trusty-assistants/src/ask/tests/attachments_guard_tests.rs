//! The claim checks on a turn with attached files (#14330).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use super::attachments_input_tests::{SESSION, png, upload};
use super::{Scripted, empty_servers, instance, text};
use crate::ask::count_claims::NO_TOOL_RESULT;
use crate::ask::coverage_totals::REMOVED;
use crate::ask::store_claims::{NO_SLACK_CALL, NOT_SAVED, qualified_with_state};
use crate::ask::{AskEngine, AskOrigin, FilesSession, TurnLog};
use crate::assistants::AssistantHome;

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
        let (answer, _) = qualified_with_state(reply, question, "", &[], false, true);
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
