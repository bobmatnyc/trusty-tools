//! #12832 criterion 10 through the ask engine: a handoff without the article
//! and the teaser saved in this thread does not satisfy the writing flow.
//!
//! Test: this module IS the test surface. Only APIs on `origin/main` are used,
//! so each test compiles and runs against the pre-fix engine.
//! #12975: each ask here names the owner (`cli`) origin; no origin reads only.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::save_markdown::SAVED_FILES_HEAD;
use crate::ask::threads::thread_id;
use crate::ask::{
    AskEngine, AskOrigin, FilesSession, Origin, SAVE_MARKDOWN_TOOL_NAME, ThreadRef, ThreadStore,
};
use crate::attachments::AttachmentStore;
use crate::handoff::architect::ask_thread_id;

/// `writing_flow::INCOMPLETE`, spelled out so a pre-fix build compiles.
const INCOMPLETE: &str = "The writing flow is not complete:";
const QUESTION: &str = "write the Blue Shelf article and a teaser, and save them";
const ARTICLE: &str = "# The Blue Shelf\n\nAn article with the author's edit.\n";
const TEASER: &str = "A shelf, a letter, and a summer that would not end.\n";

/// A thread ask for the owner under `key`.
fn owner_thread(key: &str) -> ThreadRef {
    ThreadRef {
        origin: Origin::Owner,
        key: key.into(),
    }
}

/// Why: #12832 criterion 10 (UAT: thread thr_fbd26a2397e8e78b held zero
/// files) — a writing turn that only reports a handoff saved nothing, so the
/// reply and the thread file both say the flow is not complete, naming the
/// article and the teaser. Fails on `origin/main`: no such statement.
#[tokio::test]
async fn a_handoff_without_the_article_and_teaser_does_not_complete_the_writing_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let thread = owner_thread("flow-handoff");
    let llm = Arc::new(Scripted::new(vec![text(
        "I handed your article and teaser request off to the Architect.",
    )]));
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_thread(Some(thread.clone()))
        .ask(QUESTION)
        .await
        .unwrap();

    let want = format!("{INCOMPLETE} the article and the teaser were not saved for this request.");
    assert!(answer.contains(&want), "{answer}");
    let session = thread_id(Origin::Owner, "flow-handoff");
    assert!(!home.attachments_dir().join(&session).exists());
    let stored = ThreadStore::for_home(&home).load(&thread).unwrap().unwrap();
    let reply = stored.turns[0].reply.clone().unwrap_or_default();
    assert!(reply.contains(&want), "{reply}");
}

/// Why: #12832 criterion 10, the partial-save branch — one file of the two
/// is no complete writing flow: the reply names the missing teaser and not
/// the saved article, and speaks of this request. Fails on `origin/main`: no such statement.
#[tokio::test]
async fn one_saved_artifact_of_two_is_reported_incomplete() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "Blue Shelf article" }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(QUESTION)
        .await
        .unwrap();

    let listed = AttachmentStore::for_home(&home)
        .list(&ask_thread_id(home.id()))
        .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    let want = format!("{INCOMPLETE} the teaser was not saved for this request.");
    assert!(answer.contains(&want), "{answer}");
    assert!(!answer.contains("the article was not saved"), "{answer}");
    assert_eq!(answer.matches(INCOMPLETE).count(), 1, "{answer}");
}

/// Why: #12832 criterion 10 — with the article and the teaser both saved in
/// the thread's own store the flow is complete: no incomplete note, and the
/// criterion 9 file list is unchanged.
#[tokio::test]
async fn both_artifacts_saved_in_the_thread_complete_the_writing_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let thread = owner_thread("flow-done");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "Blue Shelf article" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": TEASER, "title": "Blue Shelf teaser" }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_thread(Some(thread))
        .ask(QUESTION)
        .await
        .unwrap();

    let session = thread_id(Origin::Owner, "flow-done");
    let listed = AttachmentStore::for_home(&home).list(&session).unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(!answer.contains(INCOMPLETE), "{answer}");
    assert!(answer.contains(SAVED_FILES_HEAD), "{answer}");
}

/// Why: #12832 criterion 10, review G1 with B1 — only this request's own
/// saves count, and the note speaks of this request, never of the thread. A
/// UI thread's follow-up that saves only a shorter teaser, while the store
/// holds turn 1's article, is told the article was not saved for this
/// request: true, and nothing says the article is missing from the thread.
#[tokio::test]
async fn a_follow_up_note_speaks_of_this_request_never_of_the_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let raw = "thr_00000000000000c1";
    let session = || Some(FilesSession::parse(raw).unwrap());
    let first = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "Blue Shelf article" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": TEASER, "title": "Blue Shelf teaser" }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), first)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_files_session(session())
        .ask(QUESTION)
        .await
        .unwrap();
    assert!(!answer.contains(INCOMPLETE), "{answer}");

    let second = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": "A shorter teaser.\n", "title": "Blue Shelf short teaser" }),
        ),
        text("Here is the shorter teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), second)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_files_session(session())
        .ask("Write a shorter teaser for the article.")
        .await
        .unwrap();
    let want = format!("{INCOMPLETE} the article was not saved for this request.");
    assert!(answer.contains(&want), "{answer}");
    assert_eq!(answer.matches(INCOMPLETE).count(), 1, "{answer}");
    assert!(!answer.contains("in this thread"), "{answer}");
    assert!(!answer.contains("the teaser was not saved"), "{answer}");
    let listed = AttachmentStore::for_home(&home).list(raw).unwrap();
    assert_eq!(listed.len(), 3, "{listed:?}");
}

/// Why: #12832 criterion 10, review B1 in the other direction — the plain
/// ask's store (`ask_thread_id`) is shared by every plain ask, so an article
/// an earlier plain ask saved there never completes this ask's flow. Fails on
/// `origin/main`: no such statement.
#[tokio::test]
async fn another_plain_asks_file_never_completes_this_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let shared = ask_thread_id(home.id());
    AttachmentStore::for_home(&home)
        .save_markdown(&shared, Some("Blue Shelf article"), ARTICLE)
        .unwrap();
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": TEASER, "title": "Blue Shelf teaser" }),
        ),
        text("Here are your article and teaser."),
    ]));
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(QUESTION)
        .await
        .unwrap();

    let listed = AttachmentStore::for_home(&home).list(&shared).unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    let want = format!("{INCOMPLETE} the article was not saved for this request.");
    assert!(answer.contains(&want), "{answer}");
}
