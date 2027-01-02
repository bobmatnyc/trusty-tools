//! The approval-gated writes of `save_markdown` (#12795): a save to
//! `media/<kind>/<doc-id>.md` of the project tree (`category` names the
//! kind), and a restore of a kept revision.
//!
//! Why: #12795 criteria 1 and 3 — a finished answer may land in the
//! instance's project tree only after the owner's yes, and an operation
//! changed after that yes is refused. A restore overwrites a saved file, so
//! it is a write and takes the same yes. Both reuse the one gate,
//! [`approval::propose`] and [`approval::permission`]; nothing here decides
//! permission.
//! What: [`wanted`] routes a call naming `category`, `restore` or
//! `approval_id` here. [`execute`] parses one [`Gated`] request, builds ONE
//! canonical payload holding every field that decides the write (kind, root,
//! category, path, content hash and content; or session, file, revision and
//! both hashes), and then: with no `approval_id`, proposes it and writes
//! nothing; with one, calls `permission` with the same payload and kind and
//! writes only on `Ok`, the exact bytes or revision the payload names. Every
//! other arm — a refusal, a gate error, a join error — answers "not saved"
//! and writes nothing.
//! Test: `crate::ask::tests::approved_save_tests` — the whole module.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use trusty_code::tools::ToolResult;

use super::category::{ALREADY_SAVED, ProjectTarget, project_root, save_store, write_new_recorded};
use super::{
    Body, Found, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool, found, labelled, provenance,
    read_source, retyped_document, text_arg,
};
use crate::ask::approval::{self, ApprovalCtx, AskTurn};
use crate::ask::read_saved::{is_saved_name, path_like, stored_name};
use crate::attachments::markdown::{MAX_MARKDOWN_BYTES, check_markdown};
use crate::attachments::{ASSISTANT_ORIGIN, AttachmentStore};

/// Gate kind of a category save. Fixed; never taken from the model.
pub const KIND_PROJECT_SAVE: &str = "save_markdown.project_file";
/// Gate kind of a revision restore.
pub const KIND_RESTORE: &str = "save_markdown.restore_revision";

/// The keys that route a call to the gated path.
const GATED_KEYS: &[&str] = &["category", "restore", "approval_id"];

/// Whether `args` names a gated write: any [`GATED_KEYS`] key, not null.
/// A non-string value routes here too, and is refused here, never ignored.
pub fn wanted(args: &Value) -> bool {
    GATED_KEYS
        .iter()
        .any(|k| args.get(*k).is_some_and(|v| !v.is_null()))
}

/// One parsed gated request.
enum Gated {
    /// Save into `category` of the project tree.
    Project {
        category: String,
        title: Option<String>,
        body: Body,
        approval: Option<String>,
    },
    /// Put kept revision `revision` of saved file `name` back.
    Restore {
        name: String,
        revision: String,
        approval: Option<String>,
    },
}

/// An approval id: 1..=64 of `[A-Za-z0-9_-]`; the gate decides if it exists.
fn approval_arg(args: &Map<String, Value>) -> Result<Option<String>, String> {
    match text_arg(args, "approval_id")? {
        None => Ok(None),
        Some(id)
            if (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            Ok(Some(id))
        }
        Some(_) => Err("`approval_id` is not an approval id".into()),
    }
}

/// The [`Gated`] request `args` makes.
fn parse(args: &Value) -> Result<Gated, String> {
    let args = args.as_object().ok_or("arguments must be an object")?;
    let approval = approval_arg(args)?;
    let content = text_arg(args, "content")?;
    let source = text_arg(args, "source")?;
    let replace = text_arg(args, "replace")?;
    match (text_arg(args, "category")?, text_arg(args, "restore")?) {
        (Some(_), Some(_)) => Err("give `category` or `restore`, not both".into()),
        (Some(_), None) if replace.is_some() => {
            Err("`category` saves a new file; it takes no `replace`".into())
        }
        (Some(category), None) => {
            let body = match (content, source) {
                (Some(content), None) => Body::Content(content),
                (None, Some(source)) => Body::Source(source),
                _ => return Err("give `content` or `source`, exactly one".into()),
            };
            Ok(Gated::Project {
                category,
                title: text_arg(args, "title")?,
                body,
                approval,
            })
        }
        (None, Some(revision)) => {
            if content.is_some() || source.is_some() {
                return Err("`restore` takes no `content` or `source`".into());
            }
            let name = replace
                .ok_or("`restore` needs `replace`, the saved file's name")?
                .trim()
                .to_string();
            Ok(Gated::Restore {
                name,
                revision: revision.trim().to_string(),
                approval,
            })
        }
        (None, None) => Err("`approval_id` goes with `category` or `restore`".into()),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// What follows the tool name in every [`not_saved`] message.
const NOT_SAVED_HEAD: &str = ": not saved: ";

/// A gated write that was not made.
fn not_saved(why: &str) -> ToolResult {
    ToolResult::err(format!(
        "{SAVE_MARKDOWN_TOOL_NAME}{NOT_SAVED_HEAD}{why}. No file was written"
    ))
}

/// The `media/<kind>/<file>` path a duplicate-save refusal names, read from
/// the refused call's `text`; `None` for any other text.
///
/// Why: #12831 — the refusal fires only when [`ProjectTarget::check_free`]
/// found the file on disk, so its path is evidence the file exists.
/// What: `text` must be exactly [`not_saved`] over the
/// [`super::category::ALREADY_SAVED`] refusal; the path is the backticked
/// span before that phrase and holds no backtick.
/// Test: `crate::ask::tests::cited_sources_tests::an_already_saved_refusal_is_evidence_only_for_the_path_it_names`,
/// `crate::ask::tests::approved_save_tests::a_refused_duplicate_save_cites_the_existing_file_without_a_no_file_note`.
pub fn already_saved(text: &str) -> Option<&str> {
    let why = text
        .strip_prefix(SAVE_MARKDOWN_TOOL_NAME)?
        .strip_prefix(NOT_SAVED_HEAD)?
        .strip_prefix('`')?;
    let (path, _) = why.split_once(ALREADY_SAVED)?;
    (!path.is_empty() && !path.contains('`')).then_some(path)
}

/// Run one gated call of `tool`.
///
/// Why: #12795 — see the module doc.
/// What: reads the ask turn on the calling task before any blocking hop (a
/// blocking task does not see it); parses; builds the payload; proposes or
/// checks permission; writes only on `Ok`.
/// Test: `crate::ask::tests::approved_save_tests::a_category_save_without_approval_writes_nothing`,
/// `crate::ask::tests::approved_save_tests::an_approved_category_save_writes_the_approved_bytes_once`,
/// `crate::ask::tests::approved_save_tests::a_changed_path_category_or_content_after_approval_is_refused`,
/// `crate::ask::tests::approved_save_tests::a_gate_error_never_writes`,
/// `crate::ask::tests::approved_save_tests::a_restore_without_approval_is_refused`,
/// `crate::ask::tests::approved_save_tests::an_approved_restore_puts_the_revision_back`.
pub async fn execute(tool: &SaveMarkdownTool, args: Value) -> ToolResult {
    // #12795: the task-local turn is read before the blocking hop.
    let turn = AskTurn::current_or(tool.fallback_thread.clone());
    let request = match parse(&args) {
        Ok(request) => request,
        Err(why) => return not_saved(&why),
    };
    let home = tool.home.clone();
    // #13620: a project save's documents are read from the index first.
    let found = match &request {
        Gated::Project { body, title, .. } => found(&tool.index, body, title.as_deref()).await,
        Gated::Restore { .. } => Found::default(),
    };
    let (session, index, calls) = (
        tool.session.clone(),
        tool.index.clone(),
        tool.calls.snapshot(),
    );
    let attachments = tool.root.clone();
    let done = tokio::task::spawn_blocking(move || {
        let ctx = ApprovalCtx {
            home: home.path().to_path_buf(),
            instance: home.id().as_str().to_string(),
            turn,
            // #12795: a local write has no provider account; the instance is it.
            account: home.id().as_str().to_string(),
        };
        match request {
            Gated::Project {
                category,
                title,
                body,
                approval,
            } => {
                let root = project_root(&home)?;
                let (title, text) = match body {
                    Body::Content(content) => {
                        if let Some(doc) =
                            retyped_document(&found.docs, title.as_deref(), &content, &calls)
                        {
                            return Err(format!(
                                "existing document: pass source=\"{doc}\" to export it unchanged"
                            ));
                        }
                        (title, labelled(&content))
                    }
                    Body::Source(source) => {
                        let exported = read_source(&index, &found, &source)?;
                        (title.or(exported.heading.clone()), provenance(&exported))
                    }
                };
                project(
                    &ctx,
                    &home,
                    root,
                    &category,
                    title.as_deref(),
                    &text,
                    approval,
                )
            }
            Gated::Restore {
                name,
                revision,
                approval,
            } => restore(
                &ctx,
                &AttachmentStore::new(attachments),
                &session,
                &name,
                &revision,
                approval,
            ),
        }
    })
    .await;
    match done {
        Ok(Ok(value)) => ToolResult::ok(value.to_string()),
        Ok(Err(why)) => not_saved(&why),
        Err(e) => not_saved(&format!("the write did not finish: {e}")),
    }
}

/// Propose `payload` under `kind` with no id; with one, check permission.
///
/// What: `Ok(Some(answer))` after a proposal, which writes nothing;
/// `Ok(None)` only when `permission` granted this kind on this account;
/// `Err` for every refusal and gate error. No error arm grants (#12795).
fn gate(
    ctx: &ApprovalCtx,
    kind: &str,
    payload: &Value,
    approval: Option<String>,
) -> Result<Option<Value>, String> {
    let Some(id) = approval else {
        let pending = approval::propose(ctx, kind, payload)
            .map_err(|e| format!("the approval request could not be recorded: {e}"))?;
        return Ok(Some(json!({
            "status": "permission_needed",
            "saved": false,
            "approval_id": pending.id,
            "kind": kind,
            "owner_display": pending.display,
            "note": "Nothing was saved. Show the owner owner_display in full and say the file \
                     is not saved yet. After the owner replies yes, call save_markdown again \
                     with the same arguments plus this approval_id.",
        })));
    };
    // #12795: the one permission source; any refusal writes nothing.
    match approval::permission(ctx, kind, &id, payload) {
        Ok(approved) if approved.kind == kind && approved.account == ctx.account => Ok(None),
        Ok(_) => Err("the permission does not match this action; it was used".into()),
        Err(refused) => Err(format!("permission refused: {refused}")),
    }
}

/// A category save to `media/<kind>/<doc-id>.md`: propose, or write after
/// permission (#12795).
/// Test: `crate::ask::tests::approved_save_tests::an_approved_save_lands_in_the_home_media_kind_folder`,
/// `crate::ask::tests::approved_save_tests::a_second_save_of_the_same_text_is_refused_before_any_proposal`.
fn project(
    ctx: &ApprovalCtx,
    home: &crate::assistants::AssistantHome,
    root: std::path::PathBuf,
    category: &str,
    title: Option<&str>,
    text: &str,
    approval: Option<String>,
) -> Result<Value, String> {
    if text.len() as u64 > MAX_MARKDOWN_BYTES {
        return Err(format!("the file is over {MAX_MARKDOWN_BYTES} bytes"));
    }
    check_markdown(text)?;
    let sha = sha256_hex(text.as_bytes());
    // #12795: the doc id is minted from the saved bytes, so it is in the approved path.
    let target = ProjectTarget::new(root, category, title, &sha)?;
    target.check_free()?;
    // #12795: the payload binds the tool, root, category, path and bytes.
    let payload = json!({
        "action": "save_project_file",
        "root": target.root.display().to_string(),
        "category": target.category,
        "path": target.relative(),
        "content_sha256": sha,
        "bytes": text.len(),
        "content": text,
    });
    // #14804: a store that cannot record the save refuses before any approval.
    let store = save_store(home, &target)?;
    let Some(id) = approval else {
        return gate(ctx, KIND_PROJECT_SAVE, &payload, None)?
            .ok_or_else(|| "the approval request was not recorded".to_string());
    };
    // #14804: the approval is used only under the record's lock.
    let permit = || gate(ctx, KIND_PROJECT_SAVE, &payload, Some(id)).map(|_| ());
    let (path, unrecorded) = write_new_recorded(store.as_ref(), &target, text.as_bytes(), permit)?;
    tracing::info!(category = %target.category, file = %target.file, bytes = text.len(), "ask: {SAVE_MARKDOWN_TOOL_NAME} wrote an approved project file");
    // #12795: the reply names the doc id, the saved file's stem.
    let mut saved = json!({
        "status": "saved",
        "doc_id": target.doc_id,
        "file": target.file,
        "category": target.category,
        "path": path.display().to_string(),
        "bytes": text.len(),
        "sha256": sha,
    });
    if let Some(warning) = unrecorded {
        saved["file_store_warning"] = json!(warning);
    }
    Ok(saved)
}

/// A revision restore: propose, or restore after permission.
fn restore(
    ctx: &ApprovalCtx,
    store: &AttachmentStore,
    session: &str,
    name: &str,
    revision: &str,
    approval: Option<String>,
) -> Result<Value, String> {
    // #12795: `replace` names one saved file, never a path.
    if path_like(name) || !is_saved_name(name) {
        return Err("`replace` takes the name of a file you saved in this conversation".into());
    }
    let rows = store.list(session).map_err(|e| e.to_string())?;
    let Some(row) = rows
        .iter()
        .rev()
        .find(|r| stored_name(r) == name && r.origin.as_deref() == Some(ASSISTANT_ORIGIN))
    else {
        return Err(format!(
            "no file `{name}` you saved is in this conversation"
        ));
    };
    let Some(kept) = row.revisions.iter().find(|r| r.stored == revision) else {
        let names: Vec<&str> = row.revisions.iter().map(|r| r.stored.as_str()).collect();
        return Err(format!(
            "`{name}` keeps no revision `{revision}`; kept revisions: [{}]",
            names.join(", ")
        ));
    };
    // #12795: the payload binds the file, the revision and both states.
    let payload = json!({
        "action": "restore_revision",
        "session": session,
        "file": name,
        "revision": revision,
        "revision_sha256": kept.sha256,
        "current_sha256": row.sha256,
    });
    if let Some(proposed) = gate(ctx, KIND_RESTORE, &payload, approval)? {
        return Ok(proposed);
    }
    let restored = store
        .restore_revision_bound(session, name, revision, Some((&row.sha256, &kept.sha256)))
        .map_err(|e| format!("{e}; the permission was used; a new approval is needed"))?;
    Ok(json!({
        "status": "restored",
        "file": name,
        "path": restored.stored_path.display().to_string(),
        "bytes": restored.size,
        "sha256": restored.sha256,
        "revision": revision,
    }))
}
