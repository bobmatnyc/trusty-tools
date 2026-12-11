//! #12795: `save_markdown` writes into a named category of the project tree,
//! and restores a kept revision, only after the owner's yes, through the one
//! approval gate (`crate::ask::approval`).
//!
//! The tool-level tests use only APIs that exist before this slice (the tool,
//! the engine turn seam and the attachment store), and read every result as
//! raw JSON, so they compile against the pre-change tree and fail there:
//! that tree ignored `category`, `restore` and `approval_id` and saved into
//! the conversation's store with no yes.
//! Test: this module IS the test surface.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::save_markdown::ASSISTANT_WRITTEN;
use crate::ask::{AskEngine, AskOrigin, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool};
use crate::assistants::AssistantHome;
use crate::assistants::home::STORES_DIR;
use crate::attachments::AttachmentStore;
use crate::handoff::architect::ask_thread_id;

/// The conversation store the tool is bound to.
const SESSION: &str = "thr_00000000000012e5";
const BRIEF: &str = "# Q4 brief\n\nRevenue grew 12%.\n";
const DRAFT_ASK: &str = "save the Q4 brief into briefs";
const NOT_SAVED: &str = "No file was saved this turn.";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `content` as a saved file holds it.
fn labelled(content: &str) -> String {
    format!("{ASSISTANT_WRITTEN}\n\n{content}")
}

/// Every file under `dir`, recursively, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            out.extend(snapshot(&path));
        } else {
            out.insert(
                path.display().to_string(),
                std::fs::read(&path).unwrap_or_default(),
            );
        }
    }
    out
}

/// A home whose `project_dir` is `<tmp>/project`; returns both.
fn project_home(tmp: &tempfile::TempDir) -> (AssistantHome, PathBuf) {
    let home = instance(tmp);
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = tmp.path().join("trusty-agents");
    crate::assistants::project::set_project_dir(&root, &home, &project).expect("project dir");
    (home, project.canonicalize().unwrap())
}

/// One call of a fresh tool in an engine turn whose owner message is
/// `owner`; the result's text (a success) or message (an error).
async fn call(home: &AssistantHome, owner: &str, args: Value) -> String {
    let tool = SaveMarkdownTool::new(home, SESSION);
    let turn = engine_turn(&ask_thread_id(home.id()), Some(owner));
    match in_turn(turn, tool.execute(args)).await {
        ToolResult::Success { text, .. } => text,
        ToolResult::Error { message, .. } => message,
    }
}

/// The result as JSON (`Null` when it is not JSON).
fn body(result: &str) -> Value {
    serde_json::from_str(result).unwrap_or(Value::Null)
}

/// Propose `args` in a draft turn, log that turn as the engine does, and
/// return the approval id the gate minted.
async fn proposed(home: &AssistantHome, args: Value) -> String {
    let result = call(home, DRAFT_ASK, args).await;
    let out = body(&result);
    assert_eq!(out["status"], "permission_needed", "{}", result);
    let id = out["approval_id"]
        .as_str()
        .expect("an approval id")
        .to_string();
    log_owner_turn(home.path(), None, DRAFT_ASK, "Reply yes to save it.");
    id
}

/// `args` plus `approval_id`.
fn with_id(args: &Value, id: &str) -> Value {
    let mut args = args.clone();
    args["approval_id"] = json!(id);
    args
}

fn brief_args() -> Value {
    json!({ "category": "briefs", "title": "Q4 brief", "content": BRIEF })
}

/// Why: #12795 (a) — with no yes the category save writes nothing anywhere,
/// and the turn's answer says no file was saved and shows the pending action.
#[tokio::test]
async fn a_category_save_without_approval_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let attachments = home.attachments_dir();
    let before = (snapshot(&project), snapshot(&attachments));
    let steps = vec![
        tool_call(SAVE_MARKDOWN_TOOL_NAME, brief_args()),
        text("I saved the brief to briefs/q4-brief.md."),
    ];
    let llm = Arc::new(Scripted::new(steps));
    let answer = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(DRAFT_ASK)
        .await
        .unwrap();
    assert_eq!((snapshot(&project), snapshot(&attachments)), before);
    assert!(answer.contains(NOT_SAVED), "{answer}");
    assert!(answer.contains("Pending action wa-"), "{answer}");
    assert!(answer.contains("path: briefs/q4-brief.md"), "{answer}");
}

/// Why: #12795 criterion 1 — after the owner's yes the exact approved bytes
/// land at `<project>/<category>/<file>`, once; the used id grants nothing.
#[tokio::test]
async fn an_approved_category_save_writes_the_approved_bytes_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let id = proposed(&home, brief_args()).await;
    assert!(snapshot(&project).is_empty(), "nothing before the yes");

    let result = call(&home, "yes", with_id(&brief_args(), &id)).await;
    let out = body(&result);
    assert_eq!(out["status"], "saved", "{}", result);
    let path = project.join("briefs").join("q4-brief.md");
    assert_eq!(out["path"], path.display().to_string());
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes, labelled(BRIEF).as_bytes());
    assert_eq!(out["sha256"], sha(&bytes));
    assert_eq!(snapshot(&project).len(), 1);
    assert!(snapshot(&home.attachments_dir()).is_empty());

    let again = call(&home, "yes", with_id(&brief_args(), &id)).await;
    assert!(again.contains("not saved"), "{}", again);
    assert_eq!(snapshot(&project).len(), 1);
}

/// Why: #12795 (b) — an operation changed after the yes (another path,
/// category or content) is refused and writes nothing.
#[tokio::test]
async fn a_changed_path_category_or_content_after_approval_is_refused() {
    let changes = [
        json!({ "category": "briefs", "title": "Q4 brief final", "content": BRIEF }),
        json!({ "category": "memos", "title": "Q4 brief", "content": BRIEF }),
        json!({ "category": "briefs", "title": "Q4 brief", "content": "# Q4 brief\n\nRevenue grew 40%.\n" }),
    ];
    for changed in changes {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = project_home(&tmp);
        let id = proposed(&home, brief_args()).await;
        let result = call(&home, "yes", with_id(&changed, &id)).await;
        assert!(
            result.contains("not saved") && result.contains("differs"),
            "{changed}: {}",
            result
        );
        assert!(snapshot(&project).is_empty(), "{changed}");
        assert!(snapshot(&home.attachments_dir()).is_empty(), "{changed}");
    }
}

/// Why: #12795 (c) — a category that climbs out, is absolute, nests, hides
/// or names the home's own stores is refused before any proposal or write.
#[tokio::test]
async fn a_traversal_or_absolute_category_is_refused_and_nothing_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let before = snapshot(tmp.path());
    for category in [
        "../x", "..", "/tmp/x", "a/b", ".hidden", "~", "stores", "Stores", "", "x\\y",
    ] {
        let args = json!({ "category": category, "title": "Q4 brief", "content": BRIEF });
        for args in [args.clone(), with_id(&args, "wa-0123456789")] {
            let result = call(&home, "yes", args).await;
            assert!(result.contains("not saved"), "{category}: {}", result);
            assert_eq!(snapshot(tmp.path()), before, "{category}");
        }
    }
    assert!(
        !home
            .path()
            .join(STORES_DIR)
            .join("write_approvals.jsonl")
            .exists()
    );
}

/// Why: #12795 — a category directory swapped for a symlink after the yes
/// is never written through; the outside directory stays empty.
#[tokio::test]
async fn a_symlinked_category_is_refused_after_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.join("briefs")).unwrap();
    let result = call(&home, DRAFT_ASK, brief_args()).await;
    assert!(result.contains("not saved"), "{}", result);

    std::fs::remove_file(project.join("briefs")).unwrap();
    let id = proposed(&home, brief_args()).await;
    std::os::unix::fs::symlink(&outside, project.join("briefs")).unwrap();
    let result = call(&home, "yes", with_id(&brief_args(), &id)).await;
    assert!(result.contains("not saved"), "{}", result);
    assert!(snapshot(&outside).is_empty());
}

/// Why: #12795 fail-open check — when the gate itself fails (an unusable
/// approval store), neither the proposal nor the approved call writes.
#[tokio::test]
async fn a_gate_error_never_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let store = home.path().join(STORES_DIR).join("write_approvals.jsonl");
    std::fs::create_dir_all(&store).unwrap();
    for args in [brief_args(), with_id(&brief_args(), "wa-0123456789")] {
        let result = call(&home, "yes", args).await;
        assert!(result.contains("not saved"), "{}", result);
        assert!(snapshot(&project).is_empty());
        assert!(snapshot(&home.attachments_dir()).is_empty());
    }
}

/// Save `v1`, then revise it to `v2`; the saved file's path.
async fn saved_then_revised(home: &AssistantHome, v1: &str, v2: &str) -> PathBuf {
    let saved = call(home, "save", json!({ "title": "qa note", "content": v1 })).await;
    assert_eq!(body(&saved)["status"], "saved", "{}", saved);
    let revised = call(
        home,
        "fix",
        json!({ "replace": "qa-note.md", "content": v2 }),
    )
    .await;
    assert_eq!(body(&revised)["status"], "revised", "{}", revised);
    PathBuf::from(body(&revised)["path"].as_str().unwrap())
}

const V1: &str = "# QA note\n\nTuesday.\n";
const V2: &str = "# QA note\n\nWednesday.\n";

fn restore_args() -> Value {
    json!({ "replace": "qa-note.md", "restore": "1.md" })
}

/// Why: #12795 (d) — a restore is a write: with no yes, or a yes the gate
/// never minted, the file keeps its current bytes.
#[tokio::test]
async fn a_restore_without_approval_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = saved_then_revised(&home, V1, V2).await;
    let result = call(&home, "restore the note", restore_args()).await;
    assert_eq!(body(&result)["status"], "permission_needed", "{}", result);
    assert_eq!(std::fs::read(&path).unwrap(), labelled(V2).as_bytes());
    let forged = call(&home, "yes", with_id(&restore_args(), "wa-0123456789")).await;
    assert!(forged.contains("permission refused"), "{}", forged);
    assert_eq!(std::fs::read(&path).unwrap(), labelled(V2).as_bytes());
}

/// Why: #12795 (e) — after the yes the kept revision is back: the file's
/// bytes equal it and its SHA-256 equals the revision's recorded one.
#[tokio::test]
async fn an_approved_restore_puts_the_revision_back() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = saved_then_revised(&home, V1, V2).await;
    let row = &AttachmentStore::for_home(&home).list(SESSION).unwrap()[0];
    let kept_sha = row.revisions[0].sha256.clone();
    let id = proposed(&home, restore_args()).await;
    let result = call(&home, "yes", with_id(&restore_args(), &id)).await;
    let out = body(&result);
    assert_eq!(out["status"], "restored", "{}", result);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes, labelled(V1).as_bytes());
    assert_eq!(sha(&bytes), kept_sha);
    assert_eq!(out["sha256"], kept_sha);
    let row = &AttachmentStore::for_home(&home).list(SESSION).unwrap()[0];
    assert_eq!(row.sha256, kept_sha);
}

/// Why: #12795 — a revise between the proposal and the yes changes what the
/// restore would overwrite, so the yes no longer covers it; the store's
/// bound restore refuses a stale expectation under its own lock too.
#[tokio::test]
async fn a_restore_after_a_newer_revise_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = saved_then_revised(&home, V1, V2).await;
    let id = proposed(&home, restore_args()).await;
    let v3 = "# QA note\n\nThursday.\n";
    let revised = call(
        &home,
        "fix again",
        json!({ "replace": "qa-note.md", "content": v3 }),
    )
    .await;
    assert_eq!(body(&revised)["status"], "revised", "{}", revised);
    let result = call(&home, "yes", with_id(&restore_args(), &id)).await;
    assert!(result.contains("differs"), "{}", result);
    assert_eq!(std::fs::read(&path).unwrap(), labelled(v3).as_bytes());

    let store = AttachmentStore::for_home(&home);
    let kept = store.list(SESSION).unwrap()[0].revisions[0].sha256.clone();
    let stale = store.restore_revision_bound(SESSION, "qa-note.md", "1.md", Some(("0", &kept)));
    assert!(stale.is_err(), "{stale:?}");
    assert_eq!(std::fs::read(&path).unwrap(), labelled(v3).as_bytes());
}
