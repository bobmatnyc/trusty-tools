//! A non-owner console (`chat`) turn may read but never write (#13461).
//!
//! Why: a `chat` turn is not the owner's, so it must not save, overwrite or
//! read back assistant-saved files, nor queue a handoff proposal. An owner
//! (`cli`) turn keeps all three tools and still saves.
//! What: the registry and the tools the model is offered, per origin, and one
//! end-to-end ask per origin where the model calls the store tools. Every
//! test uses only API present before #13461.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use trusty_code::llm::ToolCallExtractError;
use trusty_code::mcp::McpToolSet;

use super::{Scripted, empty_servers, instance, text, tool_call, tool_names, unbound};
use crate::ask::about_me::AboutTurn;
use crate::ask::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use crate::ask::tools::build_registry_bound;
use crate::ask::{
    AskEngine, AskOrigin, FilesSession, Origin, PROPOSE_HANDOFF_TOOL_NAME, SAVE_MARKDOWN_TOOL_NAME,
};
use crate::assistants::AssistantHome;
use crate::handoff::approvals::Approvals;

/// The three tools a `chat` turn must never be offered.
const STORE_TOOLS: [&str; 3] = [
    SAVE_MARKDOWN_TOOL_NAME,
    READ_SAVED_MARKDOWN_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
];

/// A console-shaped files session: `thr_` and 16 lower-case hex digits.
const SESSION: &str = "thr_0123456789abcdef";

/// The article body the scripted model asks to save.
const ARTICLE: &str = "# Shelf notes\n\nA short note.\n";

/// The sorted registry names for a turn from `origin` in a thread from `thread`.
fn registry_names(home: &AssistantHome, origin: AskOrigin, thread: Option<Origin>) -> Vec<String> {
    let turn = AboutTurn {
        origin: Some(origin),
        thread_origin: thread,
        ..AboutTurn::default()
    };
    let tools = build_registry_bound(home, &McpToolSet::default(), unbound(), turn, SESSION);
    tool_names(&tools.registry)
}

/// The `.md` files saved under `session` in `home`; none when the folder is absent.
fn saved_markdown(home: &AssistantHome, session: &str) -> Vec<PathBuf> {
    let dir = home.attachments_dir().join(session);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect()
}

/// Whether the approvals ledger at `path` holds any record.
fn ledger_has_records(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|body| !body.trim().is_empty())
}

/// Run one ask from `origin` in files session [`SESSION`] where the model calls
/// `save_markdown`, then `propose_handoff`, then answers. Returns the
/// scripted model, to read what it was offered and what each call returned.
async fn ask_with_store_calls(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    origin: AskOrigin,
) -> Arc<Scripted> {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": ARTICLE, "title": "Shelf notes" }),
        ),
        tool_call(
            PROPOSE_HANDOFF_TOOL_NAME,
            json!({ "task": "add a retry", "target": "architect", "key": "h-1" }),
        ),
        text("Done."),
    ]));
    let session = FilesSession::parse(SESSION).expect("a thread id");
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(origin))
        .with_files_session(Some(session))
        .ask("save a short note, then propose the retry")
        .await
        .expect("the ask answers");
    llm
}

/// The sorted tool names the model was offered on its first request.
fn offered(llm: &Scripted) -> Vec<String> {
    let mut names: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    names.sort();
    names
}

/// #13461: a `chat` turn's registry holds none of the three store tools, in
/// a plain ask and in an owner thread (granted homes:
/// `event_turn_tools_tests::a_chat_turn_gets_the_read_only_tool_scope`).
#[tokio::test]
async fn a_chat_turn_is_offered_none_of_the_store_tools() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    for thread in [None, Some(Origin::Owner)] {
        let names = registry_names(&home, AskOrigin::Chat, thread);
        for tool in STORE_TOOLS {
            assert!(
                !names.iter().any(|n| n == tool),
                "{thread:?} offers {tool}: {names:?}"
            );
        }
    }
}

/// #13461 red proof: an end-to-end `chat` ask whose model calls
/// `save_markdown` and `propose_handoff` writes no file and queues no record;
/// neither tool is offered, and each call gets the loop's unknown-tool
/// answer (`ToolCallExtractError::UnknownTool`), so no tool runs.
#[tokio::test]
async fn a_chat_ask_that_calls_save_markdown_writes_no_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let llm = ask_with_store_calls(&home, &tmp, AskOrigin::Chat).await;

    assert!(
        saved_markdown(&home, SESSION).is_empty(),
        "{:?}",
        saved_markdown(&home, SESSION)
    );
    assert!(!ledger_has_records(&Approvals::path_for(&home)));
    let names = offered(&llm);
    for tool in STORE_TOOLS {
        assert!(!names.iter().any(|n| n == tool), "offers {tool}: {names:?}");
    }
    let replies: Vec<String> = llm
        .requests()
        .last()
        .expect("a final request")
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect();
    for tool in [SAVE_MARKDOWN_TOOL_NAME, PROPOSE_HANDOFF_TOOL_NAME] {
        // #13461: the loop refuses an unregistered call at schema lookup,
        // before dispatch, so the reply is the extractor's unknown-tool text.
        let name = tool.to_string();
        let unknown = ToolCallExtractError::UnknownTool { name }.to_string();
        assert!(
            replies.iter().any(|r| r.contains(&unknown)),
            "{tool}: {replies:?}"
        );
    }
}

/// #13461: an owner (`cli`) turn keeps all three tools, and the same ask
/// saves its file and queues its proposal.
#[tokio::test]
async fn a_cli_turn_keeps_the_store_tools_and_still_saves() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let names = registry_names(&home, AskOrigin::Cli, None);
    for tool in STORE_TOOLS {
        assert!(names.iter().any(|n| n == tool), "lacks {tool}: {names:?}");
    }

    let llm = ask_with_store_calls(&home, &tmp, AskOrigin::Cli).await;
    let saved = saved_markdown(&home, SESSION);
    assert_eq!(saved.len(), 1, "{saved:?}");
    let body = std::fs::read_to_string(&saved[0]).expect("saved file");
    assert!(body.contains("A short note."), "{body}");
    assert!(ledger_has_records(&Approvals::path_for(&home)));
    let names = offered(&llm);
    for tool in STORE_TOOLS {
        assert!(
            names.iter().any(|n| n == tool),
            "not offered {tool}: {names:?}"
        );
    }
}
