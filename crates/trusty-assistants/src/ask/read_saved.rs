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
//! #12795: the same tool reads a file the owner approved into the project,
//! `media/<kind>/<doc-id>.md`, by that path or its doc id
//! ([`super::save_markdown::media_read`]).
//! Test: `super::tests::read_saved_tests`, `super::tests::media_reread_tests`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::agent_loop::Transcript;
use trusty_code::llm::{FunctionCall, ToolCall};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::save_markdown::category::project_root;
use super::save_markdown::media_read::{self, MediaError, MediaName, media_name};
use super::writing_flow::artifact_of;
use crate::assistants::AssistantHome;
use crate::attachments::MAX_MARKDOWN_BYTES;
use crate::attachments::{Attachment, AttachmentStore, MARKDOWN_MEDIA_TYPE};
use crate::untrusted::SAVED_FILE_FENCE;

/// The tool's registered name.
pub const READ_SAVED_MARKDOWN_TOOL_NAME: &str = "read_saved_markdown";

/// The most bytes of file text one read returns (64 KiB).
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// Bytes one tool read takes: the cap plus room to finish a character.
const READ_CAP: u64 = MAX_READ_BYTES as u64 + 3;

/// The longest stored name the tool lists or reads.
const MAX_NAME_LEN: usize = 128;

/// #12832: the fixed error text of a failed read.
const READ_FAILED: &str = "read_saved_markdown: the saved files could not be read.";

/// #12832 (F3): the note the model gets when the engine's reread failed.
pub const REREAD_FAILED_NOTE: &str = "The saved article in this conversation could not be \
     reread; the author may have edited it since it was saved. Say so before you revise it.";

/// The synthetic call id of the engine's pre-read.
const SAVED_READ_CALL_ID: &str = "engine_read_saved_article";

/// Reads one saved markdown file of one file session, by manifest name.
///
/// Why: a revision must start from the saved file as it is now, and a read
/// that takes a path would be a file mount.
/// What: bound to `<home>/attachments/<session>` at construction; the name
/// is matched against each markdown row's stored name, then its declared
/// file name (newest wins); a path-like name is refused. No argument or an
/// unknown name answers the list of saved names. #12795: `media/<kind>/<id>`
/// or a bare doc id with no conversation file reads the approved project save.
/// Test: `super::tests::read_saved_tests::the_saved_read_never_reaches_another_session_or_a_path`,
/// `super::tests::media_reread_tests::a_saved_media_file_is_read_back_by_path_in_a_later_turn`,
/// `super::tests::read_saved_tests::a_long_saved_file_is_cut_at_a_character_boundary_with_a_marker`.
pub struct ReadSavedMarkdownTool {
    home: AssistantHome,
    root: PathBuf,
    session: String,
}

impl ReadSavedMarkdownTool {
    /// A tool reading `<home>/attachments/<session>`. Touches no filesystem.
    pub fn new(home: &AssistantHome, session: impl Into<String>) -> Self {
        Self {
            home: home.clone(),
            root: home.attachments_dir(),
            session: session.into(),
        }
    }
}

/// The stored file name of `row`, the name unique within its session.
pub(super) fn stored_name(row: &Attachment) -> String {
    row.stored_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// #12832: whether `name` is one `save_markdown` can produce; only such names
/// reach the model outside the fence.
/// Test: `super::tests::read_saved_tests::an_uploaded_row_with_a_hostile_name_is_never_listed_or_reread`.
pub(super) fn is_saved_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let plain = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !bytes.is_empty()
        && bytes.len() <= MAX_NAME_LEN
        && plain(&bytes[0])
        && bytes.iter().all(|b| plain(b) || *b == b'.' || *b == b'-')
}

/// Whether `name` is shaped like a path rather than one file name.
pub(super) fn path_like(name: &str) -> bool {
    name.contains(['/', '\\']) || name == "." || name == ".." || Path::new(name).is_absolute()
}

/// Lowercase hex SHA-256 of `bytes`, as the manifest records it.
fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `text` cut to at most `max` bytes at a character boundary.
/// Test: `super::tests::read_saved_tests::a_long_saved_file_is_cut_at_a_character_boundary_with_a_marker`.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The markdown rows of `session` under a name `save_markdown` can produce,
/// oldest first; the store's error detail is for the log only.
fn markdown_rows(store: &AttachmentStore, session: &str) -> Result<Vec<Attachment>, String> {
    let rows = store.list(session).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|r| r.media_type == MARKDOWN_MEDIA_TYPE && is_saved_name(&stored_name(r)))
        .collect())
}

/// The listing answered for no name or an unknown one; never echoes a name.
fn listing(rows: &[Attachment], unknown: bool) -> String {
    let head = if unknown {
        "No saved file has that name in this conversation."
    } else {
        "Give `name`, one saved file's name."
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

/// #12832: the one error text the model sees; the detail goes to the log.
fn failed(session: &str, error: &str) -> ToolResult {
    tracing::warn!(%session, %error, "ask: {READ_SAVED_MARKDOWN_TOOL_NAME} failed");
    ToolResult::err(READ_FAILED)
}

/// Read `name` from `session` under `root`, or an approved project save of
/// `home`: the tool's whole answer.
fn read_named(
    home: &AssistantHome,
    root: PathBuf,
    session: &str,
    name: Option<&str>,
) -> ToolResult {
    let store = AttachmentStore::new(root);
    let rows = match markdown_rows(&store, session) {
        Ok(rows) => rows,
        Err(e) => return failed(session, &e),
    };
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return ToolResult::ok(listing(&rows, false));
    };
    if path_like(name) {
        // #12795: the one path read is `media/<kind>/<doc-id>.md`, rebuilt from its parts.
        if let Ok(media @ MediaName::Path { .. }) = media_name(name) {
            return media_answer(session, &media, read_media(home, session, &media));
        }
        return ToolResult::err(format!(
            "{READ_SAVED_MARKDOWN_TOOL_NAME}: give a saved file's name, never a path. {}",
            listing(&rows, false)
        ));
    }
    let found = rows
        .iter()
        .rev()
        .find(|r| stored_name(r) == name)
        .or_else(|| rows.iter().rev().find(|r| r.file_name == name));
    let Some(row) = found else {
        // #12795: a bare doc id names an approved project save.
        if let Ok(media @ MediaName::Bare { .. }) = media_name(name) {
            match read_media(home, session, &media) {
                Err(MediaError::NotFound) => {}
                answered => return media_answer(session, &media, answered),
            }
        }
        return ToolResult::ok(listing(&rows, true));
    };
    // #12832: bounded, no symlink, no FIFO; the length is the handle's.
    let (row, len, bytes) = match store.read_bounded(session, &row.id, READ_CAP) {
        Ok(read) => read,
        Err(e) => return failed(session, &e.to_string()),
    };
    shown(&stored_name(&row), len, &bytes)
}

/// #12795: read an approved `media/<kind>/<doc-id>.md` under the canonical
/// project root, the root the save writes under (never `home` alone).
fn read_media(
    home: &AssistantHome,
    session: &str,
    name: &MediaName,
) -> Result<ToolResult, MediaError> {
    let root = match project_root(home) {
        Ok(root) => root,
        Err(e) => return Ok(failed(session, &e)),
    };
    let (rel, len, bytes) = media_read::read(&root, name, READ_CAP)?;
    Ok(shown(&rel, len, &bytes))
}

/// #12795: the tool's answer to a media read; a refusal names only the
/// relative name and reads nothing.
fn media_answer(
    session: &str,
    name: &MediaName,
    answered: Result<ToolResult, MediaError>,
) -> ToolResult {
    let label = name.label();
    match answered {
        Ok(result) => result,
        Err(MediaError::NotFound) => ToolResult::err(format!(
            "{READ_SAVED_MARKDOWN_TOOL_NAME}: no saved file `{label}` is in the project."
        )),
        Err(MediaError::Refused(reason)) => {
            tracing::warn!(%session, %reason, "ask: {READ_SAVED_MARKDOWN_TOOL_NAME} refused a media read");
            ToolResult::err(format!(
                "{READ_SAVED_MARKDOWN_TOOL_NAME}: `{label}` was not read: {reason}."
            ))
        }
    }
}

/// The answer for `bytes` of the file shown as `name`, `len` bytes on disk:
/// cut at [`MAX_READ_BYTES`] and fenced as untrusted.
fn shown(name: &str, len: u64, bytes: &[u8]) -> ToolResult {
    let text = String::from_utf8_lossy(bytes);
    let shown = cut(&text, MAX_READ_BYTES);
    let left_out = len.saturating_sub(shown.len() as u64);
    // #12832 (Architect ruling): byte-exact inside the saved-file fence.
    let mut out = format!(
        "Saved file `{name}`, {len} bytes on disk now.\n\n{}",
        SAVED_FILE_FENCE.wrap_exact(shown),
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
                     name, or a name not saved, the saved names are listed. A file the owner \
                     approved into the project is read by its path `media/<kind>/<doc-id>.md` \
                     or its doc id; no other path. At most {MAX_READ_BYTES} bytes are returned."
                ),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "A saved file's name, as save_markdown returned it, or an approved file's `media/<kind>/<doc-id>.md` path or doc id."
                        }
                    }
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let name = args.get("name").and_then(Value::as_str).map(str::to_string);
        let (home, root, session) = (self.home.clone(), self.root.clone(), self.session.clone());
        tokio::task::spawn_blocking(move || read_named(&home, root, &session, name.as_deref()))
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

/// Whether the newest saved row [`artifact_of`] names an article was edited:
/// a length other than the manifest's is an edit with no hashing.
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
    // #12832: bounded by what `save_markdown` can write.
    let (row, len, bytes) = store
        .read_bounded(session, &row.id, MAX_MARKDOWN_BYTES)
        .map_err(|e| e.to_string())?;
    if len != row.size || sha256_hex(&bytes) != row.sha256 {
        return Ok(Probe::Edited(stored_name(&row)));
    }
    Ok(Probe::Unchanged)
}

/// Push `call` with `args` and its `result` as the engine's read.
fn push_read(transcript: &mut Transcript, args: &Value, result: &str) {
    let call = ToolCall {
        id: SAVED_READ_CALL_ID.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: READ_SAVED_MARKDOWN_TOOL_NAME.into(),
            arguments: args.to_string(),
        },
    };
    transcript.push_assistant(None, std::slice::from_ref(&call));
    transcript.push_tool_result(SAVED_READ_CALL_ID, READ_SAVED_MARKDOWN_TOOL_NAME, result);
}

/// #12832 (F3): a failed reread is logged and the model is told.
fn reread_failed(transcript: &mut Transcript, session: &str, error: &str) {
    tracing::warn!(%session, %error, "ask: edited saved article not reread; the model is told");
    push_read(transcript, &json!({}), REREAD_FAILED_NOTE);
}

/// The engine's pre-read of an edited saved article, before the model runs.
///
/// Why: #12832 crit 7 (Architect ruling) — an edit the author made to the
/// saved article must reach the next revision without relying on the model
/// to call [`READ_SAVED_MARKDOWN_TOOL_NAME`].
/// What: the caller runs it on a thread turn only; a `registry` without the
/// tool (an event turn) is skipped silently. The probe runs under `bound`;
/// only when the newest saved article's bytes differ from its manifest is it
/// read through `registry` and pushed as a synthetic call plus result, as
/// [`super::writing::read_titled`] does. Fail-open branch: a probe error or
/// timeout, or a failed or timed-out read, is logged as a `warn` and
/// [`REREAD_FAILED_NOTE`] is pushed instead; never taken as "unchanged".
/// Test: `super::tests::read_saved_tests::an_edited_saved_article_is_reread_before_the_next_turn`,
/// `super::tests::read_saved_tests::an_unedited_saved_article_adds_no_pre_read`,
/// `super::tests::read_saved_tests::each_failed_reread_completes_the_turn_and_tells_the_model`,
/// `super::tests::read_saved_tests::a_failing_read_tool_gives_the_note`.
pub async fn reread_edited_article(
    home: &AssistantHome,
    session: &str,
    registry: &ToolRegistry,
    transcript: &mut Transcript,
    bound: Duration,
) {
    let offered = registry
        .schemas()
        .iter()
        .any(|s| s["function"]["name"].as_str() == Some(READ_SAVED_MARKDOWN_TOOL_NAME));
    if !offered {
        return;
    }
    let (root, owned) = (home.attachments_dir(), session.to_string());
    let task = tokio::task::spawn_blocking(move || probe(root, &owned));
    let probed = match tokio::time::timeout(bound, task).await {
        Ok(Ok(probed)) => probed,
        Ok(Err(join)) => Err(join.to_string()),
        Err(_) => Err("probe timed out".to_string()),
    };
    let name = match probed {
        Ok(Probe::Unchanged) => return,
        Ok(Probe::Edited(name)) => name,
        Err(error) => return reread_failed(transcript, session, &error),
    };
    let args = json!({ "name": name });
    let dispatch = registry.dispatch(READ_SAVED_MARKDOWN_TOOL_NAME, args.clone());
    match tokio::time::timeout(bound, dispatch).await {
        Ok(ToolResult::Success { text, .. }) => {
            tracing::info!(
                "ask: engine read tool={READ_SAVED_MARKDOWN_TOOL_NAME} result=ok (edited article)"
            );
            push_read(transcript, &args, &text);
        }
        Ok(other) => reread_failed(transcript, session, other.content()),
        Err(_) => reread_failed(transcript, session, "read timed out"),
    }
}
