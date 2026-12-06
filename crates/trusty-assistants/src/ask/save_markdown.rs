//! `save_markdown`: the ask path's one write tool (#12832).
//!
//! Why: #12832 criteria 7–10 — a writing turn produced nothing the user could
//! open (a UAT thread held zero files). The owner allowed one write on the
//! read-only ask path: markdown text, saved into the conversation's own file
//! store, at a path the model cannot choose. No image, nothing wider.
//! What: [`SaveMarkdownTool`] takes `{content, title?}` and nothing else; any
//! other argument (`path`, `file_name`, …) is refused, not ignored. It calls
//! [`AttachmentStore::save_markdown`] for the session the engine bound it to,
//! logs the stored file name, and returns the name and path. [`settle_files`]
//! then names every saved file in the reply, so the turn log records it, and
//! corrects a reply that claims a file this turn did not write.
//! Test: `super::tests::save_markdown_tests`.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::live_state::ToolCallRecord;
use super::writing::append_note;
use crate::assistants::AssistantHome;
use crate::attachments::{AttachmentStore, MAX_ATTACHMENTS_PER_TURN};

/// The tool's registered name.
pub const SAVE_MARKDOWN_TOOL_NAME: &str = "save_markdown";

/// The note's head that names the turn's saved files in a reply.
pub const SAVED_FILES_HEAD: &str = "Saved to this conversation's files:";

/// A save verb; the rest of its sentence is a claim about saved files.
static SAVE_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:saved|written|wrote|stored)\b").expect("static regex"));

/// The end of a sentence: `.`, `!` or `?` before whitespace or the end, or a
/// line break.
static SENTENCE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!?](?:\s|$)|\n").expect("static regex"));

/// A file name `name.ext`, any extension of one to five letters or digits;
/// group 1 is the extension.
static FILE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9_./~:-]*[A-Za-z0-9_-]\.([A-Za-z0-9]{1,5})\b").expect("static regex")
});

/// A first-person "I saved", with or without a file name.
static FIRST_PERSON_SAVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bi(?:'ve| have)?\s+saved\b").expect("static regex"));

/// Saves markdown into one thread's own folder under `<home>/attachments`.
///
/// What: built once per ask ([`super::build_registry`]), so `writes` counts
/// one ask's saves; past [`MAX_ATTACHMENTS_PER_TURN`] a save is refused.
/// Test: `super::tests::save_markdown_tests::an_ask_saves_markdown_into_its_thread_store`,
/// `super::tests::save_markdown_tests::a_ninth_save_in_one_ask_is_refused`.
pub struct SaveMarkdownTool {
    root: PathBuf,
    session: String,
    writes: AtomicUsize,
}

impl SaveMarkdownTool {
    /// A tool writing into `<home>/attachments/<session>`. Touches no
    /// filesystem; `session` is checked at each write.
    pub fn new(home: &AssistantHome, session: impl Into<String>) -> Self {
        Self {
            root: home.attachments_dir(),
            session: session.into(),
            writes: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ToolExecutor for SaveMarkdownTool {
    fn name(&self) -> &str {
        SAVE_MARKDOWN_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": SAVE_MARKDOWN_TOOL_NAME,
                "description": "Save markdown text as a file in this conversation's files. \
                                Give the content and an optional short title; the file name \
                                and folder are chosen for you. Text only: no images or other \
                                file types. Returns the saved file's name and path.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "content": { "type": "string", "description": "The markdown text to save." },
                        "title": {
                            "type": "string",
                            "description": "Optional short title; the file name is made from it."
                        }
                    },
                    "required": ["content"],
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let fail = |why: &str| ToolResult::err(format!("{SAVE_MARKDOWN_TOOL_NAME}: {why}"));
        let Some(args) = args.as_object() else {
            return fail("arguments must be an object with `content` and an optional `title`");
        };
        if let Some(key) = args
            .keys()
            .find(|k| !matches!(k.as_str(), "content" | "title"))
        {
            return fail(&format!(
                "`{key}` is not accepted; give only `content` and an optional `title`. \
                 The file name and folder are chosen for you."
            ));
        }
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return fail("`content` is required and must be text");
        };
        let title = match args.get("title") {
            None | Some(Value::Null) => None,
            Some(Value::String(title)) => Some(title.clone()),
            Some(_) => return fail("`title` must be text"),
        };
        // #12832: a slot is reserved before the write and given back on failure.
        if self.writes.fetch_add(1, Ordering::SeqCst) >= MAX_ATTACHMENTS_PER_TURN {
            self.writes.fetch_sub(1, Ordering::SeqCst);
            return fail(&format!(
                "at most {MAX_ATTACHMENTS_PER_TURN} files per ask; this one was not saved"
            ));
        }
        let (root, session, content) =
            (self.root.clone(), self.session.clone(), content.to_string());
        let saved = tokio::task::spawn_blocking(move || {
            AttachmentStore::new(root).save_markdown(&session, title.as_deref(), &content)
        })
        .await;
        match saved {
            Ok(Ok(row)) => {
                let file = row
                    .stored_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                tracing::info!(session = %row.session_id, %file, bytes = row.size, "ask: {SAVE_MARKDOWN_TOOL_NAME} wrote a file");
                ToolResult::ok(
                    json!({
                        "status": "saved",
                        "file": file,
                        "path": row.stored_path.display().to_string(),
                        "bytes": row.size,
                    })
                    .to_string(),
                )
            }
            Ok(Err(e)) => {
                self.writes.fetch_sub(1, Ordering::SeqCst);
                fail(&e.to_string())
            }
            Err(e) => {
                self.writes.fetch_sub(1, Ordering::SeqCst);
                fail(&format!("the write did not finish: {e}"))
            }
        }
    }
}

/// The `(file, path)` of each file `calls` saved, in call order.
/// Test: `super::tests::save_markdown_tests::the_reply_names_each_saved_file_and_path`.
pub fn saved_files(calls: &[ToolCallRecord]) -> Vec<(String, String)> {
    calls
        .iter()
        .filter(|c| c.ok && c.name == SAVE_MARKDOWN_TOOL_NAME)
        .filter_map(|c| serde_json::from_str::<Value>(&c.text).ok())
        .filter(|v| v["status"] == "saved")
        .filter_map(|v| {
            Some((
                v["file"].as_str()?.to_string(),
                v["path"].as_str()?.to_string(),
            ))
        })
        .collect()
}

/// `answer` with this turn's saved files named and any unsaved claim corrected.
///
/// Why: #12832 criterion 9 — the reply names each artifact and its path and
/// never claims one that was not written; the reply is what the turn log and
/// the thread file record, so each write is logged there by name.
/// What: typographic apostrophes are read as `'`. Every file name of any
/// extension in a sentence after "saved", "written", "wrote" or "stored",
/// with or without a subject, is a claim; each claimed name no
/// `save_markdown` call of this turn wrote gets a "Not saved" note. With no
/// file saved, a first-person "I saved" gets "No file was saved this turn".
/// Then, when any file was saved, a [`SAVED_FILES_HEAD`] note
/// lists each as `` `file` at `path` ``. Any other answer is unchanged.
/// Test: `super::tests::save_markdown_tests::the_reply_names_each_saved_file_and_path`,
/// `super::tests::save_markdown_tests::a_claimed_file_that_was_not_written_is_corrected`.
pub fn settle_files(answer: &str, calls: &[ToolCallRecord]) -> String {
    let saved = saved_files(calls);
    let mut out = answer.to_string();
    let folded = answer.replace(['\u{2019}', '\u{2018}'], "'");
    let unsaved: Vec<String> = claimed_files(&folded)
        .into_iter()
        .filter(|claimed| !saved.iter().any(|(file, _)| file == claimed))
        .collect();
    if !unsaved.is_empty() {
        let list: Vec<String> = unsaved.iter().map(|f| format!("`{f}`")).collect();
        append_note(
            &mut out,
            &format!(
                "Not saved: {}. No such file was written this turn.",
                list.join(", ")
            ),
        );
        tracing::warn!(
            claimed = unsaved.len(),
            "ask: the reply claimed files this turn did not save"
        );
    } else if saved.is_empty() && FIRST_PERSON_SAVE.is_match(&folded) {
        append_note(&mut out, "No file was saved this turn.");
        tracing::warn!("ask: the reply claimed a save this turn did not make");
    }
    if !saved.is_empty() {
        let list: Vec<String> = saved
            .iter()
            .map(|(file, path)| format!("`{file}` at `{path}`"))
            .collect();
        append_note(
            &mut out,
            &format!("{SAVED_FILES_HEAD} {}.", list.join("; ")),
        );
    }
    out
}

/// The base name of every file a save sentence in `text` names, first
/// occurrence order, no repeats.
///
/// What: for each [`SAVE_VERB`], the text up to the next [`SENTENCE_END`] is
/// scanned for [`FILE_NAME`]s whose extension holds a letter (so `3.5 MB` is
/// no file); `e.g` and `i.e` are skipped.
/// Test: `super::tests::save_markdown_tests::a_claimed_file_that_was_not_written_is_corrected`.
fn claimed_files(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for verb in SAVE_VERB.find_iter(text) {
        let rest = &text[verb.end()..];
        let clause = SENTENCE_END
            .find(rest)
            .map_or(rest, |end| &rest[..end.start()]);
        for file in FILE_NAME.captures_iter(clause) {
            let (Some(whole), Some(ext)) = (file.get(0), file.get(1)) else {
                continue;
            };
            let name = whole.as_str();
            let lower = name.to_ascii_lowercase();
            if !ext.as_str().chars().any(|c| c.is_ascii_alphabetic())
                || lower == "e.g"
                || lower == "i.e"
            {
                continue;
            }
            let base = name.rsplit('/').next().unwrap_or(name).to_string();
            if !names.contains(&base) {
                names.push(base);
            }
        }
    }
    names
}
