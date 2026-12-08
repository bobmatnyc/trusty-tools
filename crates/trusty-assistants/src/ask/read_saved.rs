//! `read_saved_markdown`: the ask's read of a file this conversation saved.
//!
//! Why: #12832 criterion 7 — a turn replays question and answer text only
//! ([`super::turn_log::replay`]), so a saved article is invisible to the next
//! turn, and an edit the author made to it is lost in the next revision.
//! What: [`ReadSavedMarkdownTool`] reads one saved markdown file of this
//! ask's file session by manifest name, through [`AttachmentStore`], fenced
//! as untrusted data. [`reread_edited_article`] is the engine's own pre-read:
//! before the model runs, the newest saved article whose bytes no longer
//! match its manifest SHA-256 is read with that tool into the transcript.
//! Test: `super::tests::read_saved_tests`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::agent_loop::Transcript;
use trusty_code::llm::{FunctionCall, ToolCall};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::writing_flow::artifact_of;
use crate::assistants::AssistantHome;
use crate::attachments::{Attachment, AttachmentStore, MARKDOWN_MEDIA_TYPE};
use crate::untrusted::KNOWLEDGE_FENCE;

/// The tool's registered name.
pub const READ_SAVED_MARKDOWN_TOOL_NAME: &str = "read_saved_markdown";

/// The most bytes of file text one read returns (64 KiB).
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// The synthetic call id of the engine's pre-read.
const SAVED_READ_CALL_ID: &str = "engine_read_saved_article";

/// Reads one saved markdown file of one file session, by manifest name.
///
/// Why: a revision must start from the saved file as it is now, and a read
/// that takes a path would be a file mount.
/// What: bound to `<home>/attachments/<session>` at construction; the name
/// is matched against each markdown row's stored name, then its declared
/// file name (newest wins); a path-like name is refused. No argument or an
/// unknown name answers the list of saved names.
/// Test: `super::tests::read_saved_tests::the_saved_read_never_reaches_another_session_or_a_path`,
/// `super::tests::read_saved_tests::a_long_saved_file_is_cut_at_a_character_boundary_with_a_marker`.
pub struct ReadSavedMarkdownTool {
    root: PathBuf,
    session: String,
}

impl ReadSavedMarkdownTool {
    /// A tool reading `<home>/attachments/<session>`. Touches no filesystem.
    pub fn new(home: &AssistantHome, session: impl Into<String>) -> Self {
        Self {
            root: home.attachments_dir(),
            session: session.into(),
        }
    }
}

/// The stored file name of `row`, the name unique within its session.
fn stored_name(row: &Attachment) -> String {
    row.stored_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Whether `name` is shaped like a path rather than one file name.
fn path_like(name: &str) -> bool {
    name.contains(['/', '\\']) || name == "." || name == ".." || Path::new(name).is_absolute()
}

/// Lowercase hex SHA-256 of `bytes`, as the manifest records it.
fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `text` cut to at most `max` bytes at a character boundary, and the
/// number of bytes left out.
/// Test: `super::tests::read_saved_tests::a_long_saved_file_is_cut_at_a_character_boundary_with_a_marker`.
fn cut(text: &str, max: usize) -> (&str, usize) {
    if text.len() <= max {
        return (text, 0);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], text.len() - end)
}

/// The markdown rows of `session`, oldest first.
fn markdown_rows(store: &AttachmentStore, session: &str) -> Result<Vec<Attachment>, String> {
    let rows = store.list(session).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|r| r.media_type == MARKDOWN_MEDIA_TYPE)
        .collect())
}

/// The listing answered for no name or an unknown one.
fn listing(rows: &[Attachment], asked: Option<&str>) -> String {
    let head = match asked {
        Some(name) => format!("No saved file is named `{name}` in this conversation."),
        None => "Give `name`, one saved file's name.".to_string(),
    };
    if rows.is_empty() {
        return format!("{head} No markdown file is saved in this conversation yet.");
    }
    let names: Vec<String> = rows
        .iter()
        .map(|r| format!("`{}`", stored_name(r)))
        .collect();
    format!(
        "{head} Saved markdown files, oldest first: {}.",
        names.join(", ")
    )
}

/// Read `name` from `session` under `root`: the tool's whole answer.
fn read_named(root: PathBuf, session: &str, name: Option<&str>) -> ToolResult {
    let store = AttachmentStore::new(root);
    let rows = match markdown_rows(&store, session) {
        Ok(rows) => rows,
        Err(e) => return ToolResult::err(format!("{READ_SAVED_MARKDOWN_TOOL_NAME}: {e}")),
    };
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return ToolResult::ok(listing(&rows, None));
    };
    if path_like(name) {
        return ToolResult::err(format!(
            "{READ_SAVED_MARKDOWN_TOOL_NAME}: give a saved file's name, never a path. {}",
            listing(&rows, None)
        ));
    }
    let found = rows
        .iter()
        .rev()
        .find(|r| stored_name(r) == name)
        .or_else(|| rows.iter().rev().find(|r| r.file_name == name));
    let Some(row) = found else {
        return ToolResult::ok(listing(&rows, Some(name)));
    };
    // #12832 crit 7: the bytes on disk now, through the confined read.
    let (row, bytes) = match store.read(session, &row.id) {
        Ok(read) => read,
        Err(e) => return ToolResult::err(format!("{READ_SAVED_MARKDOWN_TOOL_NAME}: {e}")),
    };
    let edited = sha256_hex(&bytes) != row.sha256;
    let text = String::from_utf8_lossy(&bytes);
    let (shown, left_out) = cut(&text, MAX_READ_BYTES);
    let mut out = format!(
        "Saved file `{}`, {} bytes on disk now; changed since it was saved: {}.\n\n{}",
        stored_name(&row),
        bytes.len(),
        if edited { "yes" } else { "no" },
        KNOWLEDGE_FENCE.wrap([shown]),
    );
    if left_out > 0 {
        out.push_str(&format!(
            "\n\n[{READ_SAVED_MARKDOWN_TOOL_NAME}: the file was cut at {MAX_READ_BYTES} bytes; \
             {left_out} bytes were left out]"
        ));
    }
    ToolResult::ok(out)
}

#[async_trait]
impl ToolExecutor for ReadSavedMarkdownTool {
    fn name(&self) -> &str {
        READ_SAVED_MARKDOWN_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": READ_SAVED_MARKDOWN_TOOL_NAME,
                "description": format!(
                    "Read a markdown file saved in this conversation's files, as it is now: the \
                     author may have edited it since it was saved. Read the saved article before \
                     you revise it, and keep the author's edits. Give the file's name; with no \
                     name, or a name not saved, the saved names are listed. Never a path. At \
                     most {MAX_READ_BYTES} bytes are returned."
                ),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "A saved file's name, as save_markdown returned it."
                        }
                    }
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let name = args.get("name").and_then(Value::as_str).map(str::to_string);
        let (root, session) = (self.root.clone(), self.session.clone());
        tokio::task::spawn_blocking(move || read_named(root, &session, name.as_deref()))
            .await
            .unwrap_or_else(|e| ToolResult::err(format!("{READ_SAVED_MARKDOWN_TOOL_NAME}: {e}")))
    }
}

/// What the probe found about the newest saved article.
enum Probe {
    /// No article, or its bytes match the manifest: nothing to add.
    Unchanged,
    /// The article's stored name; its bytes differ from the manifest.
    Edited(String),
}

/// Whether the newest markdown row [`artifact_of`] names an article was edited.
fn probe(root: PathBuf, session: &str) -> Result<Probe, String> {
    let store = AttachmentStore::new(root);
    let rows = markdown_rows(&store, session)?;
    let Some(row) = rows
        .iter()
        .rev()
        .find(|r| artifact_of(&stored_name(r)) == Some("article"))
    else {
        return Ok(Probe::Unchanged);
    };
    let (row, bytes) = store.read(session, &row.id).map_err(|e| e.to_string())?;
    if sha256_hex(&bytes) == row.sha256 {
        return Ok(Probe::Unchanged);
    }
    Ok(Probe::Edited(stored_name(&row)))
}

/// The engine's pre-read of an edited saved article, before the model runs.
///
/// Why: #12832 crit 7 (Architect ruling) — an edit the author made to the
/// saved article must reach the next revision without relying on the model
/// to call [`READ_SAVED_MARKDOWN_TOOL_NAME`].
/// What: probes `session` under `home`; only when the newest saved article's
/// bytes differ from its manifest SHA-256 is it read through `registry` and
/// pushed as a synthetic assistant call plus its result, as
/// [`super::writing::read_titled`] does. Otherwise the transcript is left
/// unchanged. Fail-open branch: a store or read error, a failed or timed-out
/// read, is logged as a `warn` naming the session and the error, and the
/// turn runs without the pre-read; it is never taken as "unchanged".
/// Test: `super::tests::read_saved_tests::an_edited_saved_article_is_reread_before_the_next_turn`,
/// `super::tests::read_saved_tests::an_unedited_saved_article_adds_no_pre_read`.
pub async fn reread_edited_article(
    home: &AssistantHome,
    session: &str,
    registry: &ToolRegistry,
    transcript: &mut Transcript,
    bound: Duration,
) {
    let (root, owned) = (home.attachments_dir(), session.to_string());
    let probed = tokio::task::spawn_blocking(move || probe(root, &owned))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    let name = match probed {
        Ok(Probe::Unchanged) => return,
        Ok(Probe::Edited(name)) => name,
        Err(error) => {
            tracing::warn!(%session, %error, "ask: saved article not checked for edits; the model runs without it");
            return;
        }
    };
    let args = json!({ "name": name });
    let dispatch = registry.dispatch(READ_SAVED_MARKDOWN_TOOL_NAME, args.clone());
    let text = match tokio::time::timeout(bound, dispatch).await {
        Ok(ToolResult::Success { text, .. }) => text,
        Ok(other) => {
            tracing::warn!(%session, error = %other.content(), "ask: edited saved article not read; the model runs without it");
            return;
        }
        Err(_) => {
            tracing::warn!(%session, "ask: edited saved article read timed out; the model runs without it");
            return;
        }
    };
    tracing::info!(
        "ask: engine read tool={READ_SAVED_MARKDOWN_TOOL_NAME} result=ok (edited article)"
    );
    let call = ToolCall {
        id: SAVED_READ_CALL_ID.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: READ_SAVED_MARKDOWN_TOOL_NAME.into(),
            arguments: args.to_string(),
        },
    };
    transcript.push_assistant(None, std::slice::from_ref(&call));
    transcript.push_tool_result(SAVED_READ_CALL_ID, READ_SAVED_MARKDOWN_TOOL_NAME, &text);
}
