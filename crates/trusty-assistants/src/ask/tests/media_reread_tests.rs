//! #12795: a file the owner approved into `media/<kind>/<doc-id>.md` is
//! readable in a later turn, by path or by doc id, and a reply citing it
//! keeps the path.
//!
//! Turn 1 is the real gated save (`approved_save_tests::approved`); turn 2
//! is a fresh engine ask. Both run as the owner (`cli`) origin.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::approved_save_tests::{BRIEF, approved, brief_args, brief_id, project_home};
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::cited_sources::{checked, conversation_note};
use crate::ask::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use crate::ask::{AskEngine, AskOrigin};
use crate::assistants::AssistantHome;

/// The one line of `BRIEF` a read-back must carry.
const BRIEF_LINE: &str = "Revenue grew 12%.";

/// `media/briefs/<brief_id>.md`, the path the save approved.
fn named() -> String {
    format!("media/briefs/{}.md", brief_id())
}

/// Turn 2: the model reads `name` back, then replies `reply`. Returns the
/// tool results the second model request held, and the answer.
async fn read_back(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    name: &str,
    reply: &str,
) -> (Vec<String>, String) {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(READ_SAVED_MARKDOWN_TOOL_NAME, json!({ "name": name })),
        text(reply),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask("read back the saved brief and quote it")
        .await
        .unwrap();
    let tools = llm.requests()[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    (tools, answer)
}

/// Why: #12795 — after an approved save, a later turn asked for the file by
/// its path and the read tool could not open `media/`; the reply then said
/// the file was never saved. Fails before the fix: the tool refused a path,
/// and the failed read left the cited path with a "no file … exists" note.
#[tokio::test]
async fn a_saved_media_file_is_read_back_by_path_in_a_later_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    let reply = format!("The brief at `{}` says: {BRIEF_LINE}", named());

    let (tools, answer) = read_back(&tmp, &home, &named(), &reply).await;

    assert!(tools.iter().any(|t| t.contains(BRIEF_LINE)), "{tools:?}");
    assert!(!answer.contains(&conversation_note(&named())), "{answer}");
    assert!(answer.contains(&format!("`{}`", named())), "{answer}");
}

/// Why: #12795 — the save reply names the doc id, so the model may ask for
/// the file by that id alone. Fails before the fix: the id is no name in the
/// conversation's store, so the tool only listed the store.
#[tokio::test]
async fn a_saved_media_file_is_read_back_by_doc_id_in_a_later_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;

    let (tools, _answer) = read_back(&tmp, &home, &brief_id(), BRIEF_LINE).await;

    assert!(tools.iter().any(|t| t.contains(BRIEF_LINE)), "{tools:?}");
    assert!(BRIEF.contains(BRIEF_LINE));
}

/// Why: #12795 — a reply that cites a `media/` path saved in an earlier turn
/// keeps it, since the file is on disk. Fails before the fix: only a save
/// made this turn was evidence.
#[tokio::test]
async fn a_media_path_saved_in_an_earlier_turn_is_a_resolved_citation() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    let reply = format!("It is saved at `{}`.", named());

    let out = checked(&reply, &home, "where is the brief?", &[]);

    assert_eq!(out.as_ref(), reply.as_str());
}
