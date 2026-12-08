//! #12832 criterion 7: the saved-edit read — `read_saved_markdown` and the
//! engine's reread of an article the author edited between two turns.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use trusty_code::tools::ToolExecutor;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::read_saved::{
    MAX_READ_BYTES, READ_SAVED_MARKDOWN_TOOL_NAME, ReadSavedMarkdownTool,
};
use crate::ask::threads::thread_id;
use crate::ask::{AskEngine, Origin, SAVE_MARKDOWN_TOOL_NAME, ThreadRef};
use crate::assistants::AssistantHome;
use crate::attachments::AttachmentStore;
use crate::untrusted::KNOWLEDGE_FENCE;

const ARTICLE: &str = "# River article\n\nThe river runs past the mill.\n";
const EDIT: &str = "The owner added this line by hand.";

fn thread() -> ThreadRef {
    ThreadRef {
        origin: Origin::Owner,
        key: "river-1".into(),
    }
}

/// Turn 1 of the thread: the model saves `article.md`. Returns its path.
async fn save_article(tmp: &tempfile::TempDir, home: &AssistantHome) -> PathBuf {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "article" }),
        ),
        text("Saved the article."),
    ]));
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_thread(Some(thread()))
        .ask("write an article about the river")
        .await
        .unwrap();
    let session = thread_id(Origin::Owner, "river-1");
    let rows = AttachmentStore::for_home(home).list(&session).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows[0].stored_path.clone()
}

/// Turn 2 of the thread under `llm`.
async fn revise(tmp: &tempfile::TempDir, home: &AssistantHome, llm: Arc<Scripted>) {
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_thread(Some(thread()))
        .ask("revise the article: make it shorter")
        .await
        .unwrap();
}

/// The tool messages of the first request `llm` saw.
fn first_request_tools(llm: &Scripted) -> Vec<String> {
    llm.requests()[0]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect()
}

/// The text between the fence's delimiters in `body`, if both are there.
fn fenced(body: &str) -> Option<&str> {
    let open = KNOWLEDGE_FENCE.open();
    // The preamble names the tag too; the envelope's own open is the last.
    let start = body.rfind(&open)? + open.len();
    let end = body[start..].find(&KNOWLEDGE_FENCE.close())? + start;
    Some(&body[start..end])
}

/// Why: #12832 crit 7 — an edit the author made to the saved article was
/// invisible to the next turn. With no scripted read, the turn-2 request
/// holds the edited text inside the untrusted fence.
#[tokio::test]
async fn an_edited_saved_article_is_reread_before_the_next_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = save_article(&tmp, &home).await;
    std::fs::write(&path, format!("{ARTICLE}\n{EDIT}\n")).unwrap();

    let llm = Arc::new(Scripted::new(vec![text("Here is the shorter article.")]));
    revise(&tmp, &home, llm.clone()).await;

    let tools = first_request_tools(&llm);
    assert_eq!(tools.len(), 1, "{tools:?}");
    let inside = fenced(&tools[0]).expect("fenced");
    assert!(inside.contains(EDIT), "{}", tools[0]);
    assert!(
        tools[0].contains("changed since it was saved: yes"),
        "{}",
        tools[0]
    );
}

/// Why: #12832 crit 7 (Architect ruling) — an unedited article adds nothing:
/// the turn-2 request offers the tool but holds no pre-read.
#[tokio::test]
async fn an_unedited_saved_article_adds_no_pre_read() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    save_article(&tmp, &home).await;

    let llm = Arc::new(Scripted::new(vec![text("Here is the shorter article.")]));
    revise(&tmp, &home, llm.clone()).await;

    let request = &llm.requests()[0];
    let offered = serde_json::to_string(&request.tools).unwrap();
    assert!(offered.contains(READ_SAVED_MARKDOWN_TOOL_NAME), "{offered}");
    assert!(first_request_tools(&llm).is_empty());
    let messages = serde_json::to_string(&request.messages).unwrap();
    assert!(
        !messages.contains(READ_SAVED_MARKDOWN_TOOL_NAME),
        "{messages}"
    );
}

/// Why: #12832 crit 7 — the read is held to its own session's store: another
/// session's file is not found by name, and a path-like name is refused.
#[tokio::test]
async fn the_saved_read_never_reaches_another_session_or_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let store = AttachmentStore::for_home(&home);
    let other = store
        .save_markdown(
            "session-b",
            Some("secret"),
            "# Secret\n\nOTHER-SESSION-TEXT\n",
        )
        .unwrap();
    let other_name = other
        .stored_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let tool = ReadSavedMarkdownTool::new(&home, "session-a");

    let by_name = tool.execute(json!({ "name": other_name })).await;
    assert!(
        !by_name.content().contains("OTHER-SESSION-TEXT"),
        "{}",
        by_name.content()
    );
    assert!(
        by_name.content().contains("No markdown file is saved"),
        "{}",
        by_name.content()
    );

    let traversal = format!("../session-b/{other_name}");
    let absolute = other.stored_path.display().to_string();
    for name in [traversal.as_str(), absolute.as_str()] {
        let result = tool.execute(json!({ "name": name })).await;
        assert!(result.is_error(), "{name}: {}", result.content());
        assert!(
            !result.content().contains("OTHER-SESSION-TEXT"),
            "{}",
            result.content()
        );
    }

    let listed = tool.execute(json!({})).await;
    assert!(!listed.is_error(), "{}", listed.content());
    assert!(
        listed.content().contains("Give `name`"),
        "{}",
        listed.content()
    );
}

/// Why: #12832 crit 7 — one read returns at most 64 KiB, cut at a character
/// boundary, with a marker naming the bytes left out.
#[tokio::test]
async fn a_long_saved_file_is_cut_at_a_character_boundary_with_a_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let row = AttachmentStore::for_home(&home)
        .save_markdown("session-a", Some("big"), "# Big\n")
        .unwrap();
    // One ASCII byte, then two-byte characters: byte 65536 is mid-character.
    let long = format!("a{}", "é".repeat(40_000));
    std::fs::write(&row.stored_path, &long).unwrap();
    let name = row
        .stored_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let result = ReadSavedMarkdownTool::new(&home, "session-a")
        .execute(json!({ "name": name }))
        .await;
    let out = result.content();
    assert!(!result.is_error(), "{out}");
    let kept = MAX_READ_BYTES - 1;
    let left_out = long.len() - kept;
    assert_eq!(out.matches('é').count(), (kept - 1) / 2);
    assert!(!out.contains('\u{FFFD}'));
    assert!(
        out.contains(&format!("{left_out} bytes were left out")),
        "{} bytes",
        out.len()
    );
}

/// Why: #12832 crit 7 — a revision built from the reread article still
/// saves: `retyped_document` does not treat a saved file as a known document.
#[tokio::test]
async fn a_revision_reusing_the_reread_article_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = save_article(&tmp, &home).await;
    std::fs::write(&path, format!("{ARTICLE}\n{EDIT}\n")).unwrap();
    let revision = format!("# River article\n\nThe river runs past the mill.\n\n{EDIT}\n");

    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": revision, "title": "article" }),
        ),
        text("Saved the revision."),
    ]));
    revise(&tmp, &home, llm.clone()).await;

    assert!(fenced(&first_request_tools(&llm)[0]).is_some_and(|t| t.contains(EDIT)));
    let session = thread_id(Origin::Owner, "river-1");
    let rows = AttachmentStore::for_home(&home).list(&session).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let saved = std::fs::read_to_string(&rows[1].stored_path).unwrap();
    assert!(saved.contains(EDIT), "{saved}");
}
