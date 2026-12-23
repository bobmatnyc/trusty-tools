//! #12795 (#12453 R4): `save_markdown` with `replace` revises a file the
//! assistant saved in this conversation, in place.
//!
//! These tests use only APIs that exist before #12795 (the manifest is read
//! as raw JSON), so they compile against the pre-fix tree and fail there.
//! #12975: each ask here names the owner (`cli`) origin; no origin reads only.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::llm::ChatResponse;
use trusty_code::tools::ToolExecutor;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::live_state::{BUILTIN_SERVER, ToolCallRecord};
use crate::ask::prompt::prompt_offering;
use crate::ask::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use crate::ask::save_markdown::{ASSISTANT_WRITTEN, SAVED_FILES_HEAD, settle_files};
use crate::ask::{
    AskEngine, AskOrigin, FilesSession, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool, system_prompt,
};
use crate::assistants::AssistantHome;
use crate::attachments::{AttachmentStore, MAX_ATTACHMENTS_PER_TURN};

/// The UI thread every ask here runs in.
const SESSION: &str = "thr_00000000000000c4";
const NOTE: &str = "# QA R4 note\n\nThe meeting is on Tuesday.\n";
const FIXED: &str = "# QA R4 note\n\nThe meeting is on Wednesday.\n";
const NOT_SAVED: &str = "No file was saved this turn.";

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// One ask in [`SESSION`] scripted by `steps`; the answer and the model.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    steps: Vec<ChatResponse>,
    question: &str,
) -> (String, Arc<Scripted>) {
    let llm = Arc::new(Scripted::new(steps));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_files_session(Some(FilesSession::parse(SESSION).expect("valid session")))
        .ask(question)
        .await
        .unwrap();
    (answer, llm)
}

/// Turn 1: the model saves `<title>.md` from `body`.
async fn save(tmp: &tempfile::TempDir, home: &AssistantHome, title: &str, body: &str) {
    let steps = vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": body, "title": title }),
        ),
        text("Saved the note."),
    ];
    ask(tmp, home, steps, "save a short QA note").await;
}

/// The tool results the model's last request carried.
fn tool_results(llm: &Scripted) -> String {
    let last = llm.requests().pop().expect("a request");
    last.messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n")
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
            for (k, v) in snapshot(&path) {
                out.insert(format!("{}/{k}", path.display()), v);
            }
        } else if meta.is_file() {
            out.insert(path.display().to_string(), std::fs::read(&path).unwrap());
        } else {
            out.insert(path.display().to_string(), b"<symlink>".to_vec());
        }
    }
    out
}

/// Entry names directly inside `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

/// The manifest at `dir`, as raw JSON.
fn manifest(dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap()
}

/// Why: #12453 R4 pass conditions 1-6 — a correction rewrites the same file:
/// same path, id and stored name, new bytes whose hash the manifest records,
/// the prior hash kept in `revisions`, no suffixed copy, and a reply that
/// names the file without a "Not saved" note. A fresh store reloads it.
#[tokio::test]
async fn a_correction_revises_the_same_file_and_records_the_prior_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    save(&tmp, &home, "qa-r4-note", NOTE).await;
    let dir = home.attachments_dir().join(SESSION);
    let first = AttachmentStore::for_home(&home).list(SESSION).unwrap()[0].clone();
    assert!(first.stored_path.ends_with("qa-r4-note.md"));

    let steps = vec![
        tool_call(
            READ_SAVED_MARKDOWN_TOOL_NAME,
            json!({ "name": "qa-r4-note.md" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "replace": "qa-r4-note.md", "content": FIXED }),
        ),
        text("I revised `qa-r4-note.md` in place; I saved the correction to qa-r4-note.md."),
    ];
    let (answer, llm) = ask(&tmp, &home, steps, "correct the note: the day is Wednesday").await;
    assert!(
        tool_results(&llm).contains("\"status\":\"revised\""),
        "{}",
        tool_results(&llm)
    );

    // A new store is a reload: one row, same id and path, new hash.
    let rows = AttachmentStore::for_home(&home).list(SESSION).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].id, first.id);
    assert_eq!(rows[0].stored_path, first.stored_path);
    let bytes = std::fs::read(&first.stored_path).unwrap();
    assert_eq!(bytes, format!("{ASSISTANT_WRITTEN}\n\n{FIXED}").as_bytes());
    assert_eq!(rows[0].sha256, sha(&bytes));
    assert_ne!(rows[0].sha256, first.sha256);
    assert_eq!(rows[0].size, bytes.len() as u64);
    // No `qa-r4-note.<8hex>.md` copy; the prior bytes live under `.revisions`.
    assert_eq!(
        entries(&dir),
        [".revisions", "manifest.json", "qa-r4-note.md"]
    );
    let row = &manifest(&dir)["attachments"][0];
    assert_eq!(row["stored_name"], "qa-r4-note.md");
    assert_eq!(row["revisions"][0]["sha256"], first.sha256.as_str());
    assert_eq!(row["revisions"][0]["size"], first.size);
    // The reply names the same file and flags nothing.
    let named = format!("`qa-r4-note.md` at `{}`", first.stored_path.display());
    assert!(
        answer.contains(SAVED_FILES_HEAD) && answer.contains(&named),
        "{answer}"
    );
    assert!(
        !answer.contains("Not saved") && !answer.contains(NOT_SAVED),
        "{answer}"
    );
}

/// Why: #12453 R4 — the prompt told the model it "cannot edit an existing
/// file", so it never tried. With the save tool offered it says how to revise;
/// without it, the old statement stays.
#[test]
fn the_save_prompt_does_not_forbid_revising_a_saved_file() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let prompt = system_prompt(&home, "x");
    assert!(
        !prompt.contains("you cannot edit an existing file"),
        "{prompt}"
    );
    assert!(
        prompt.contains(
            "You can revise a file you saved in this conversation with `save_markdown` and \
             `replace`; read it first with `read_saved_markdown`."
        ),
        "{prompt}"
    );
    let without = prompt_offering(&home, "x", |name| name != SAVE_MARKDOWN_TOOL_NAME);
    assert!(
        without.contains("you cannot edit an existing file"),
        "{without}"
    );
    assert!(!without.contains("`replace`"), "{without}");
}

/// Why: #12795 — `replace` never takes a path, and only a file the assistant
/// saved (origin "assistant") can be revised: an upload, a legacy row and an
/// unknown name are refused, and nothing on disk changes.
#[tokio::test]
async fn a_revise_refuses_a_path_an_upload_a_legacy_row_and_an_unknown_name() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = SaveMarkdownTool::new(&home, SESSION);
    for title in ["qa-r4-note", "legacy"] {
        let saved = tool
            .execute(json!({ "content": NOTE, "title": title }))
            .await;
        assert!(!saved.is_error(), "{}", saved.content());
    }
    let store = AttachmentStore::for_home(&home);
    store
        .store(SESSION, "upload.md", Some("text/markdown"), b"# Uploaded\n")
        .unwrap();
    // A row written before #12795 carries no `origin`.
    let dir = home.attachments_dir().join(SESSION);
    let mut doc = manifest(&dir);
    for row in doc["attachments"].as_array_mut().unwrap() {
        if row["stored_name"] == "legacy.md" {
            row.as_object_mut().unwrap().remove("origin");
        }
    }
    std::fs::write(dir.join("manifest.json"), doc.to_string()).unwrap();

    let before = snapshot(&dir);
    let outside = tmp.path().join("outside.md");
    for name in [
        "../qa-r4-note.md",
        "/etc/passwd",
        outside.to_str().unwrap(),
        "upload.md",
        "legacy.md",
        "missing.md",
    ] {
        let result = tool
            .execute(json!({ "replace": name, "content": FIXED }))
            .await;
        assert!(result.is_error(), "{name}: {}", result.content());
        assert_eq!(snapshot(&dir), before, "{name}");
    }
    assert!(!outside.exists());
    // The refusal lists what can be revised.
    let result = tool
        .execute(json!({ "replace": "upload.md", "content": FIXED }))
        .await;
    assert!(
        result.content().contains("`qa-r4-note.md`"),
        "{}",
        result.content()
    );
    assert!(
        !result.content().contains("`legacy.md`"),
        "{}",
        result.content()
    );
}

/// Why: #12795 stale-edit guard — the author edited the saved file on disk;
/// a revise without a read this ask is refused and changes nothing. After a
/// read, it succeeds and the recorded prior hash is the edited bytes' hash.
/// The engine's own pre-read of an edited article counts as the read.
#[tokio::test]
async fn a_revise_of_an_edited_file_needs_a_read_this_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    save(&tmp, &home, "qa-r4-note", NOTE).await;
    let dir = home.attachments_dir().join(SESSION);
    let path = dir.join("qa-r4-note.md");
    let edited = format!(
        "{}The author added this line.\n",
        std::fs::read_to_string(&path).unwrap()
    );
    std::fs::write(&path, &edited).unwrap();
    let before = snapshot(&dir);

    let replace = || {
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "replace": "qa-r4-note.md", "content": FIXED }),
        )
    };
    let (_, llm) = ask(&tmp, &home, vec![replace(), text("Done.")], "fix the note").await;
    assert!(
        tool_results(&llm).contains("changed since it was saved"),
        "{}",
        tool_results(&llm)
    );
    assert_eq!(snapshot(&dir), before);

    let read = tool_call(
        READ_SAVED_MARKDOWN_TOOL_NAME,
        json!({ "name": "qa-r4-note.md" }),
    );
    let (_, llm) = ask(
        &tmp,
        &home,
        vec![read, replace(), text("Done.")],
        "fix the note",
    )
    .await;
    assert!(
        tool_results(&llm).contains("\"status\":\"revised\""),
        "{}",
        tool_results(&llm)
    );
    let row = &manifest(&dir)["attachments"][0];
    assert_eq!(
        row["revisions"][0]["sha256"],
        sha(edited.as_bytes()).as_str()
    );

    // An edited article is reread by the engine before the model runs.
    save(&tmp, &home, "article", NOTE).await;
    let article = dir.join("article.md");
    let edited = format!("{}An edit.\n", std::fs::read_to_string(&article).unwrap());
    std::fs::write(&article, &edited).unwrap();
    let steps = vec![
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "replace": "article.md", "content": FIXED }),
        ),
        text("Done."),
    ];
    let (_, llm) = ask(&tmp, &home, steps, "fix the note").await;
    assert!(
        tool_results(&llm).contains("\"status\":\"revised\""),
        "{}",
        tool_results(&llm)
    );
}

/// Why: #12795 (plan §5 Q3) — a model that read its saved file and then saved
/// the corrected text under the same title made a suffixed copy. It is told
/// to use `replace`, and with `replace` the one file is revised.
#[tokio::test]
async fn a_new_save_under_a_read_files_title_is_told_to_use_replace() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    save(&tmp, &home, "qa-r4-note", NOTE).await;
    let steps = vec![
        tool_call(
            READ_SAVED_MARKDOWN_TOOL_NAME,
            json!({ "name": "qa-r4-note.md" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "content": FIXED, "title": "QA R4 note" }),
        ),
        tool_call(
            SAVE_MARKDOWN_TOOL_NAME,
            json!({ "replace": "qa-r4-note.md", "content": FIXED }),
        ),
        text("Revised the note."),
    ];
    let (_, llm) = ask(&tmp, &home, steps, "correct the note").await;
    let results = tool_results(&llm);
    assert!(
        results.contains("replace=\\\"qa-r4-note.md\\\"")
            || results.contains("replace=\"qa-r4-note.md\""),
        "{results}"
    );
    assert!(results.contains("\"status\":\"revised\""), "{results}");
    let rows = AttachmentStore::for_home(&home).list(SESSION).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// Why: #12795 pass condition 6 — the reply check counts a revised file as
/// this turn's write: it names it and flags nothing.
#[test]
fn settle_files_names_a_revised_file_and_does_not_flag_it() {
    let revised = ToolCallRecord {
        name: SAVE_MARKDOWN_TOOL_NAME.into(),
        server: BUILTIN_SERVER.into(),
        ok: true,
        text: json!({
            "status": "revised", "file": "qa-r4-note.md", "path": "/h/a/s/qa-r4-note.md", "bytes": 3
        })
        .to_string(),
    };
    let out = settle_files(
        "I saved the correction to `qa-r4-note.md`.",
        std::slice::from_ref(&revised),
    );
    assert!(
        out.contains(&format!(
            "{SAVED_FILES_HEAD} `qa-r4-note.md` at `/h/a/s/qa-r4-note.md`."
        )),
        "{out}"
    );
    assert!(
        !out.contains("Not saved") && !out.contains(NOT_SAVED),
        "{out}"
    );
}

/// Why: #12795 — a revise is a write: it counts against
/// `MAX_ATTACHMENTS_PER_TURN`, and the next one is refused with the file
/// unchanged.
#[tokio::test]
async fn the_ninth_write_in_one_ask_is_refused_for_revise_too() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = SaveMarkdownTool::new(&home, SESSION);
    let saved = tool
        .execute(json!({ "content": NOTE, "title": "qa-r4-note" }))
        .await;
    assert!(!saved.is_error(), "{}", saved.content());
    for n in 1..MAX_ATTACHMENTS_PER_TURN {
        let body = format!("# Note\n\nRevision {n}.\n");
        let result = tool
            .execute(json!({ "replace": "qa-r4-note.md", "content": body }))
            .await;
        assert!(!result.is_error(), "{n}: {}", result.content());
    }
    let path = home.attachments_dir().join(SESSION).join("qa-r4-note.md");
    let before = std::fs::read(&path).unwrap();
    let result = tool
        .execute(json!({ "replace": "qa-r4-note.md", "content": FIXED }))
        .await;
    assert!(
        result.content().contains("at most 8 files per ask"),
        "{}",
        result.content()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
