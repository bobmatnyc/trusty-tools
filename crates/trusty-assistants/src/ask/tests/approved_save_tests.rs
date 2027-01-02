//! #12795: `save_markdown` writes one file at `media/<kind>/<doc-id>.md` of
//! the project tree, and restores a kept revision, only after the owner's
//! yes, through the one approval gate (`crate::ask::approval`).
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
use crate::ask::cited_sources::conversation_note;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::save_markdown::ASSISTANT_WRITTEN;
use crate::ask::save_markdown::category::{MAX_CATEGORY_CHARS, doc_id, validate_category};
use crate::ask::{AskEngine, AskOrigin, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool};
use crate::assistants::AssistantHome;
use crate::assistants::home::{AGENTS_DIR, STORES_DIR};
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

/// The doc id `brief_args` saves under: title slug plus the first 8 hex of
/// the saved bytes' SHA-256 (#12795).
fn brief_id() -> String {
    format!("q4-brief-{}", &sha(labelled(BRIEF).as_bytes())[..8])
}

/// `<root>/media/<kind>/<brief_id>.md`.
fn brief_path(root: &Path, kind: &str) -> PathBuf {
    root.join("media")
        .join(kind)
        .join(format!("{}.md", brief_id()))
}

/// Why: #12795 (a) — with no yes the category save writes nothing anywhere,
/// and the turn's answer says no file was saved and shows the pending action.
#[tokio::test]
async fn a_category_save_without_approval_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let attachments = home.attachments_dir();
    let before = (snapshot(&project), snapshot(&attachments));
    // #12795: the model claims the pending path it read in `owner_display`.
    let claim = format!("I saved the brief to media/briefs/{}.md.", brief_id());
    let steps = vec![
        tool_call(SAVE_MARKDOWN_TOOL_NAME, brief_args()),
        text(&claim),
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
    let path = format!("path: media/briefs/{}.md", brief_id());
    assert!(answer.contains(&path), "{answer}");
}

/// Why: #12795 criterion 1 — after the owner's yes the exact approved bytes
/// land at `<project>/media/<kind>/<doc-id>.md`, once; the used id grants
/// nothing.
#[tokio::test]
async fn an_approved_category_save_writes_the_approved_bytes_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let id = proposed(&home, brief_args()).await;
    assert!(snapshot(&project).is_empty(), "nothing before the yes");

    let result = call(&home, "yes", with_id(&brief_args(), &id)).await;
    let out = body(&result);
    assert_eq!(out["status"], "saved", "{}", result);
    let path = brief_path(&project, "briefs");
    assert_eq!(out["path"], path.display().to_string());
    assert_eq!(out["doc_id"], brief_id());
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

/// Why: #12795 (c) — a kind that climbs out, is absolute, nests, hides or
/// is not lower case is refused before any proposal or write.
#[tokio::test]
async fn a_traversal_or_absolute_category_is_refused_and_nothing_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let before = snapshot(tmp.path());
    for category in [
        "../x", "..", "/tmp/x", "a/b", ".hidden", "~", "Stores", "Briefs", "", "x\\y",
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

/// Why: #12795 — a `media` or kind directory that is a symlink is refused
/// before a proposal, and one swapped in after the yes is never written
/// through; the outside directory stays empty.
#[tokio::test]
async fn a_symlinked_category_is_refused_after_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let media = project.join("media");
    std::os::unix::fs::symlink(&outside, &media).unwrap();
    let result = call(&home, DRAFT_ASK, brief_args()).await;
    assert!(result.contains("not saved"), "{}", result);
    std::fs::remove_file(&media).unwrap();

    for link in [media.clone(), media.join("briefs")] {
        let id = proposed(&home, brief_args()).await;
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let result = call(&home, "yes", with_id(&brief_args(), &id)).await;
        assert!(
            result.contains("not saved"),
            "{}: {}",
            link.display(),
            result
        );
        assert!(snapshot(&outside).is_empty(), "{}", link.display());
        std::fs::remove_file(&link).unwrap();
    }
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

/// Approve and save `args` in `home`; the saved reply.
async fn approved(home: &AssistantHome, args: Value) -> Value {
    let id = proposed(home, args.clone()).await;
    let result = call(home, "yes", with_id(&args, &id)).await;
    let out = body(&result);
    assert_eq!(out["status"], "saved", "{}", result);
    out
}

/// Why: #12795 — with no `project_dir` the approved save leaves exactly one
/// file at `<home>/media/<kind>/<doc-id>.md` and none at `<home>/<kind>/`;
/// the reply names the doc id. Fails on the pre-change tree, which wrote
/// `<home>/briefs/q4-brief.md`.
#[tokio::test]
async fn an_approved_save_lands_in_the_home_media_kind_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let out = approved(&home, brief_args()).await;
    let root = home.path().canonicalize().unwrap();
    let path = brief_path(&root, "briefs");
    assert_eq!(out["doc_id"], brief_id());
    assert_eq!(out["path"], path.display().to_string());
    assert_eq!(std::fs::read(&path).unwrap(), labelled(BRIEF).as_bytes());
    assert_eq!(snapshot(&root.join("media")).len(), 1);
    assert!(!root.join("briefs").exists());
}

/// Why: #12795 — a kind is one lower-case folder name; every kind sits
/// under `media/`, so a name like `agents` is allowed and never touches the
/// home's own `agents/` directory.
#[tokio::test]
async fn kind_names_are_one_lower_case_folder() {
    for ok in ["briefs", "agents", "q4_notes-2"] {
        assert_eq!(validate_category(ok).as_deref(), Ok(ok));
    }
    let longest = "a".repeat(MAX_CATEGORY_CHARS);
    assert!(validate_category(&longest).is_ok());
    let too_long = format!("{longest}a");
    for bad in ["Briefs", "BRIEFS", "-x", "_x", "", "a.b", too_long.as_str()] {
        assert!(validate_category(bad).is_err(), "{bad}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let agents = home.path().join(AGENTS_DIR);
    let before = snapshot(&agents);
    let args = json!({ "category": "agents", "title": "Q4 brief", "content": BRIEF });
    approved(&home, args).await;
    let root = home.path().canonicalize().unwrap();
    assert!(brief_path(&root, "agents").is_file());
    assert_eq!(snapshot(&agents), before);
}

/// Why: #12795 — the doc id is `<title-slug>-<sha8>`: the same bytes always
/// give the same id, other bytes another; a blank title uses the default
/// stem; anything but a lower-case hex digest is refused.
#[test]
fn a_doc_id_is_the_title_slug_and_a_stable_content_hash() {
    let one = sha(b"one");
    let two = sha(b"two");
    let id = doc_id(Some("Q4 brief"), &one).unwrap();
    assert_eq!(id, format!("q4-brief-{}", &one[..8]));
    assert_eq!(doc_id(Some("Q4 brief"), &one).unwrap(), id);
    assert_ne!(doc_id(Some("Q4 brief"), &two).unwrap(), id);
    assert_eq!(doc_id(None, &one).unwrap(), format!("note-{}", &one[..8]));
    let (stem, hash) = id.rsplit_once('-').unwrap();
    assert!(
        stem.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    );
    assert!(hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    let upper = one.to_uppercase();
    for bad in ["", "abc", upper.as_str()] {
        assert!(doc_id(Some("x"), bad).is_err(), "{bad}");
    }
}

/// Why: #12795 — two documents with one title but other text get two files
/// with different doc ids under one kind folder.
#[tokio::test]
async fn the_same_title_with_other_text_saves_a_second_file() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let other = json!({ "category": "briefs", "title": "Q4 brief", "content": "# Q4\n\nB.\n" });
    let first = approved(&home, brief_args()).await;
    let second = approved(&home, other).await;
    assert_ne!(first["doc_id"], second["doc_id"]);
    let files = snapshot(&project.join("media").join("briefs"));
    assert_eq!(files.len(), 2);
    assert!(files.keys().all(|f| f.contains("/q4-brief-")), "{files:?}");
}

/// Why: #12795 — the same text saved twice in one kind is the same doc id:
/// the second call is refused before any proposal, names the path, adds no
/// approval record and leaves the first file's bytes and mtime alone.
#[tokio::test]
async fn a_second_save_of_the_same_text_is_refused_before_any_proposal() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    let path = brief_path(&project, "briefs");
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let store = home.path().join(STORES_DIR).join("write_approvals.jsonl");
    let lines = std::fs::read_to_string(&store).unwrap().lines().count();

    let again = call(&home, DRAFT_ASK, brief_args()).await;
    let named = format!("media/briefs/{}.md", brief_id());
    assert!(again.contains("not saved"), "{again}");
    assert!(
        again.contains("already saved with this exact text"),
        "{again}"
    );
    assert!(again.contains(&named), "{again}");
    let after = std::fs::read_to_string(&store).unwrap().lines().count();
    assert_eq!(after, lines);
    assert_eq!(std::fs::read(&path).unwrap(), labelled(BRIEF).as_bytes());
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    assert_eq!(snapshot(&project).len(), 1);
}

/// Why: #12831 — the text was saved in an earlier turn; this turn's re-save
/// is refused as already saved, and the reply that cites the file on disk
/// keeps its path with no "no file … exists" note. Fails before the fix: the
/// refusal is a failed call, so the path it names was not evidence. "the Q4
/// brief" also runs the engine's source lookup, which finds nothing, so the
/// no-match rule (`writing::unmatched_path`) must take the refusal too.
#[tokio::test]
async fn a_refused_duplicate_save_cites_the_existing_file_without_a_no_file_note() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    approved(&home, brief_args()).await;
    assert!(brief_path(&project, "briefs").is_file());
    let named = format!("media/briefs/{}.md", brief_id());
    // The live reply's form: the refused save cites the existing path.
    let reply = format!(
        "The save was refused: that exact text under the title \"Q4 brief\" in `briefs` \
         already exists at `{named}`."
    );
    let steps = vec![
        tool_call(SAVE_MARKDOWN_TOOL_NAME, brief_args()),
        text(&reply),
    ];
    let answer = AskEngine::new(home.clone(), Arc::new(Scripted::new(steps)))
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(DRAFT_ASK)
        .await
        .unwrap();

    assert!(!answer.contains(&conversation_note(&named)), "{answer}");
    assert!(answer.contains(&format!("`{named}`")), "{answer}");
    assert_eq!(snapshot(&project).len(), 1);
}

/// Why: the file store — an approved category save lands in the store, so it
/// is ta's own write: one `who = assistant` row, and the next scan adds none.
/// Fails before the save was routed through the file store writer: that
/// save left no row, and the next scan recorded it as `outside`.
#[tokio::test]
async fn an_approved_category_save_is_recorded_as_the_assistants() {
    use crate::filestore::{ChangeKind, FileStore, Options, Record, Who, scan};
    let tmp = tempfile::tempdir().unwrap();
    let (home, _project) = project_home(&tmp);
    let store = FileStore::for_home(&home).expect("store");
    assert!(
        scan(&store, &Options::default())
            .expect("baseline")
            .baseline
    );

    let out = approved(&home, brief_args()).await;
    assert_eq!(out["status"], "saved", "{out}");
    assert!(out.get("file_store_warning").is_none(), "{out}");
    let record =
        Record::open(store.record_dir(), std::time::Duration::from_secs(1)).expect("record");
    let rows = record.recent(10).expect("rows");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].kind, rows[0].who),
        (ChangeKind::Add, Who::Assistant)
    );
    assert_eq!(rows[0].path, format!("media/briefs/{}.md", brief_id()));
    assert_eq!(rows[0].sha256, Some(sha(labelled(BRIEF).as_bytes())));

    let after = scan(&store, &Options::default()).expect("scan");
    assert_eq!((after.changes(), after.hashed), (0, 0), "{after:?}");
    assert_eq!(record.recent(10).expect("rows").len(), 2);
}

/// Break the store of `home` one way, or undo that break.
fn break_store(home: &AssistantHome, how: &str, broken: bool) {
    let config = home.config_path();
    let record_dir = home.path().join(crate::filestore::FILESTORE_DIR);
    match (how, broken) {
        // Before the lock: `[filestore]` is invalid, so the store cannot be used.
        ("settings", true) => {
            let mut raw = std::fs::read_to_string(&config).unwrap();
            raw.push_str("\n[filestore]\nfull_rehash_every = \"daily\"\n");
            std::fs::write(&config, raw).unwrap();
        }
        ("settings", false) => {
            let raw = std::fs::read_to_string(&config).unwrap();
            let (kept, _) = raw.split_once("\n[filestore]\n").unwrap();
            std::fs::write(&config, format!("{kept}\n")).unwrap();
        }
        // At the lock: the record directory is a file, so the record cannot open.
        ("record", true) => {
            if record_dir.exists() {
                std::fs::rename(&record_dir, record_dir.with_extension("aside")).unwrap();
            }
            std::fs::write(&record_dir, b"").unwrap();
        }
        ("record", false) => {
            std::fs::remove_file(&record_dir).unwrap();
            let aside = record_dir.with_extension("aside");
            if aside.exists() {
                std::fs::rename(aside, &record_dir).unwrap();
            }
        }
        _ => unreachable!("unknown break `{how}`"),
    }
}

/// Why: #14804 — a file store that cannot record the save, found before the
/// lock or at it, refuses the save before the approval is used; the same
/// approval then saves once the store works again.
/// Fails on ff2f43e1a8: the approval was used first, so the retry was refused.
#[tokio::test]
async fn a_file_store_failure_before_the_write_leaves_the_approval_unused() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    for (how, content) in [
        ("settings", BRIEF),
        ("record", "# Q4 brief\n\nRevenue grew 13%.\n"),
    ] {
        let args = json!({ "category": "briefs", "title": "Q4 brief", "content": content });
        let id = proposed(&home, args.clone()).await;
        let before = snapshot(&project);
        break_store(&home, how, true);
        let refused = call(&home, "yes", with_id(&args, &id)).await;
        assert_ne!(body(&refused)["status"], "saved", "{how}: {refused}");
        assert!(refused.contains("approval was"), "{how}: {refused}");
        assert!(!refused.contains("permission was used"), "{how}: {refused}");
        assert_eq!(snapshot(&project), before, "{how}: nothing was written");

        break_store(&home, how, false);
        let retried = call(&home, "yes", with_id(&args, &id)).await;
        assert_eq!(body(&retried)["status"], "saved", "{how}: {retried}");
    }
    assert_eq!(snapshot(&project).len(), 2);
}

/// Why: #14804, the Fail-Open check — a save that lands but whose record
/// fails is reported in the reply (`file_store_warning`), never silent, and
/// the next scan records the file as `outside`.
/// Covers a branch ff2f43e1a8 had no test for; it fails if the warning is dropped.
#[tokio::test]
async fn a_save_that_lands_unrecorded_is_reported_in_the_reply() {
    use crate::filestore::{ChangeKind, FileStore, Options, RECORD_FILE, Record, Who, scan};
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let store = FileStore::for_home(&home).expect("store");
    scan(&store, &Options::default()).expect("baseline");
    // Every `assistant` row now fails, so the write lands and its record does not.
    rusqlite::Connection::open(store.record_dir().join(RECORD_FILE))
        .expect("record")
        .execute_batch(
            "CREATE TRIGGER no_assistant_rows BEFORE INSERT ON changes \
             WHEN NEW.who = 'assistant' BEGIN SELECT RAISE(ABORT, 'test: not recorded'); END;",
        )
        .expect("trigger");

    let out = approved(&home, brief_args()).await;
    let warning = out["file_store_warning"].as_str().unwrap_or_default();
    assert!(warning.contains("did not record"), "{out}");
    let path = brief_path(&project, "briefs");
    assert_eq!(std::fs::read(&path).unwrap(), labelled(BRIEF).as_bytes());
    let record =
        Record::open(store.record_dir(), std::time::Duration::from_secs(1)).expect("record");
    assert_eq!(
        record.recent(10).expect("rows").len(),
        1,
        "only the baseline"
    );

    let after = scan(&store, &Options::default()).expect("scan");
    assert_eq!(after.added, 1, "{after:?}");
    let rows = record.recent(10).expect("rows");
    assert_eq!((rows[0].kind, rows[0].who), (ChangeKind::Add, Who::Outside));
}

/// Why: #14804 — a save that cannot take the record lock within its 10 s
/// wait, because a scan's commit or another writer holds it, must fail
/// without using its approval, so the owner's yes can be retried.
/// What: holds the record with `BEGIN EXCLUSIVE` through the whole approved
/// save (about 10 s), which must refuse, write nothing and name the approval
/// unused; after `ROLLBACK`, the same approval id saves, recorded once.
/// Test: this test (through the real save path and its 10 s wait).
#[tokio::test]
async fn an_approved_save_that_waits_past_the_commit_lock_fails_and_keeps_its_approval() {
    use crate::filestore::{ChangeKind, FileStore, Options, RECORD_FILE, Record, Who, scan};
    let tmp = tempfile::tempdir().unwrap();
    let (home, project) = project_home(&tmp);
    let store = FileStore::for_home(&home).expect("store");
    scan(&store, &Options::default()).expect("baseline");
    let args = brief_args();
    let id = proposed(&home, args.clone()).await;

    // #14804: the lock is held for longer than the save's 10 s wait.
    let holder = rusqlite::Connection::open(store.record_dir().join(RECORD_FILE)).expect("holder");
    holder.execute_batch("BEGIN EXCLUSIVE").expect("lock");
    let started = std::time::Instant::now();
    let refused = call(&home, "yes", with_id(&args, &id)).await;
    let waited = started.elapsed();
    holder.execute_batch("ROLLBACK").expect("unlock");

    assert!(waited >= std::time::Duration::from_secs(10), "{waited:?}");
    assert_ne!(body(&refused)["status"], "saved", "{refused}");
    assert!(refused.contains("the approval was not used"), "{refused}");
    assert!(!brief_path(&project, "briefs").exists(), "{refused}");

    let retried = call(&home, "yes", with_id(&args, &id)).await;
    assert_eq!(body(&retried)["status"], "saved", "{retried}");
    let record =
        Record::open(store.record_dir(), std::time::Duration::from_secs(1)).expect("record");
    let rel = format!("media/briefs/{}.md", brief_id());
    let rows: Vec<_> = record
        .recent(10)
        .expect("rows")
        .into_iter()
        .filter(|c| c.path == rel)
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].kind, rows[0].who),
        (ChangeKind::Add, Who::Assistant)
    );
}
