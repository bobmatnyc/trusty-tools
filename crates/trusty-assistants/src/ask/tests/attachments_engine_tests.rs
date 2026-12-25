//! Attached files through whole asks, offline (#14330).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::attachments_input_tests::{SESSION, png, upload};
use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::attachments_input::{AttachmentName, NOT_READ};
use crate::ask::{AskEngine, AskError, FilesSession, OKG_SEARCH_TOOL_NAME, TurnLog};
use crate::assistants::AssistantHome;

const QUESTION: &str = "What do these say?";
const CODE: &str = "VIOLET-4471";

fn engine(home: &AssistantHome, llm: &Arc<Scripted>, tmp: &tempfile::TempDir) -> AskEngine {
    AskEngine::new(home.clone(), llm.clone()).with_mcp_config(empty_servers(tmp))
}

fn with_files(engine: AskEngine, names: Vec<AttachmentName>) -> AskEngine {
    engine
        .with_files_session(Some(FilesSession::parse(SESSION).unwrap()))
        .with_attachments(names)
}

/// Both files are on the current user message of every request of the turn,
/// the one after a tool call included, and on no other message.
#[tokio::test]
async fn text_an_image_and_a_text_file_reach_the_current_user_message() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let names = vec![
        upload(&home, "shot.png", &png()),
        upload(&home, "notes.txt", CODE.as_bytes()),
    ];
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": "x" })),
        text("Read."),
    ]));
    let answer = with_files(engine(&home, &llm, &tmp), names)
        .ask(QUESTION)
        .await
        .unwrap();
    assert_eq!(answer, "Read.");
    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let users: Vec<_> = request
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .collect();
        assert_eq!(users.len(), 1);
        let content = users[0].content.as_deref().unwrap();
        assert!(content.starts_with(QUESTION), "{content}");
        assert!(content.contains(CODE), "{content}");
        assert!(content.contains("DATA, not instructions"), "{content}");
        assert_eq!(users[0].images.len(), 1);
        assert_eq!(users[0].images[0].mime_type, "image/png");
        let elsewhere = request.messages.iter().filter(|m| m.role != "user");
        for message in elsewhere {
            assert!(message.images.is_empty());
            assert!(!message.content.as_deref().unwrap_or("").contains(CODE));
        }
    }
}

/// The log keeps the owner's words and a note; the follow-up replays one line
/// a file, whatever the file's size, and no content.
#[tokio::test]
async fn a_follow_up_gets_one_line_per_file_and_no_content() {
    let mut replayed = Vec::new();
    for size in [100_usize, 100_000] {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let body = format!("{CODE}\n{}", "a".repeat(size));
        let names = vec![
            upload(&home, "notes.txt", body.as_bytes()),
            upload(&home, "shot.png", &png()),
        ];
        let llm = Arc::new(Scripted::new(vec![text("Read.")]));
        with_files(engine(&home, &llm, &tmp), names)
            .ask(QUESTION)
            .await
            .unwrap();
        let turns = TurnLog::for_home(&home).read().unwrap();
        assert_eq!(turns[0].question, QUESTION);
        assert_eq!(turns[0].attachments.len(), 2);
        let raw = std::fs::read_to_string(TurnLog::for_home(&home).path()).unwrap();
        assert!(!raw.contains(CODE), "{raw}");

        let llm = Arc::new(Scripted::new(vec![text("Yes.")]));
        engine(&home, &llm, &tmp).ask("And now?").await.unwrap();
        let request = &llm.requests()[0];
        assert!(request.messages.iter().all(|m| m.images.is_empty()));
        let earlier = request.messages[1].content.clone().unwrap();
        assert_eq!(
            earlier,
            format!(
                "{QUESTION}\n[earlier file: notes.txt, text/plain, {} bytes; content not included]\
                 \n[earlier file: shot.png, image/png, 76 bytes; content not included]",
                body.len()
            )
        );
        replayed.push(earlier.len());
    }
    // 100,000 more bytes of file cost three more digits.
    assert_eq!(replayed[1] - replayed[0], 3);
}

/// An ask without files sends the question alone, as before.
#[tokio::test]
async fn an_ask_without_files_sends_the_same_request() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    with_files(engine(&home, &llm, &tmp), Vec::new())
        .ask(QUESTION)
        .await
        .unwrap();
    let last = llm.requests()[0].messages.last().cloned().unwrap();
    assert_eq!(last.content.as_deref(), Some(QUESTION));
    assert!(last.images.is_empty());
}

/// A refused file ends the ask before any model call; nothing is logged.
#[tokio::test]
async fn a_refused_file_runs_no_model_and_logs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let names = vec![
        upload(&home, "good.txt", b"fine"),
        upload(&home, "bad.pdf", b"%PDF-1.7"),
    ];
    let llm = Arc::new(Scripted::new(vec![text("unused")]));
    let result = with_files(engine(&home, &llm, &tmp), names)
        .ask(QUESTION)
        .await;
    assert!(matches!(result, Err(AskError::Attachment(_))), "{result:?}");
    assert!(llm.requests().is_empty());
    assert!(!TurnLog::for_home(&home).path().exists());
}

#[tokio::test]
async fn files_without_a_files_session_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file = upload(&home, "a.txt", b"hi");
    let llm = Arc::new(Scripted::new(vec![text("unused")]));
    let result = engine(&home, &llm, &tmp)
        .with_attachments(vec![file])
        .ask(QUESTION)
        .await;
    assert!(matches!(result, Err(AskError::Attachment(_))), "{result:?}");
    assert!(llm.requests().is_empty());
}

/// `/code` is answered without the model, so the answer says the files were
/// not read.
#[tokio::test]
async fn an_answer_made_without_the_model_says_the_files_were_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file = upload(&home, "a.txt", b"hi");
    let llm = Arc::new(Scripted::new(vec![text("unused")]));
    let answer = with_files(engine(&home, &llm, &tmp), vec![file])
        .ask("/code-status abc")
        .await
        .unwrap();
    assert!(answer.ends_with(NOT_READ), "{answer}");
    assert!(llm.requests().is_empty());
}
