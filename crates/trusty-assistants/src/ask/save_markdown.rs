//! `save_markdown`: the ask path's one write tool (#12832).
//!
//! Why: #12832 criteria 7–10 — a writing turn produced nothing the user could
//! open (a UAT thread held zero files). The owner allowed one write on the
//! read-only ask path: markdown text, saved into the conversation's own file
//! store, at a path the model cannot choose. No image, nothing wider.
//! #12832 criterion 7 (Dc4 UAT): a model asked to export a document retyped
//! it from a stale OKG copy and invented text, so a document is exported by
//! name and its bytes are copied, never retyped.
//! What: [`SaveMarkdownTool`] takes exactly one of `content` (the model's own
//! text) or `source` (a document title or OKG path, matched only against
//! [`okg_docs::documents`], whose source file's bytes are copied unchanged),
//! and an optional `title`; any other argument (`path`, `file_name`, …) is
//! ignored, never used (Dc4 UAT at 553b75d7e3). It calls [`AttachmentStore::save_markdown`] for the
//! session the engine bound it to, logs the stored file name, and returns the
//! name and path. [`settle_files`] then names every saved file in the reply,
//! so the turn log records it, and corrects a reply that claims a file this
//! turn did not write. [`FilesSession`] is the UI thread id a request may name
//! as the store (Dc4).
//! #12832 crit 7 (UAT at 6c575d4cf9): the model still passed retyped
//! `content` for an existing document, so such a save is refused
//! ([`retyped_document`]); a `source` file starts with its provenance
//! ([`provenance`]) and a `content` file with [`ASSISTANT_WRITTEN`].
//! #12795: with `replace` (a saved file's name) and `content`, the tool
//! rewrites that file in place ([`revise`]) and returns `status: "revised"`;
//! a new save under the title of a file this ask read is refused and told to
//! use `replace` ([`revise::use_replace`]).
//! #12795: `category` saves to `media/<kind>/<doc-id>.md` of the project tree and
//! `restore` (with `replace`) puts a kept revision back; both write only after
//! the owner's yes through the approval gate ([`gated`]).
//! Test: `super::tests::save_markdown_tests`, `super::tests::approved_save_tests`.

// #12795: split out to keep this file under the line cap.
pub mod category;
pub mod gated;
// #12795: the read-back of an approved `media/<kind>/<doc-id>.md`.
pub mod media_read;
pub mod revise;
mod source;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

pub use source::{Exported, provenance, read_source};

use super::live_state::{ToolCallRecord, ToolCalls};
use super::okg_docs::{self, Document, normalize};
use super::okg_search::{MAX_FILES_SCANNED, OKG_SEARCH_TOOL_NAME};
use super::save_claims::unsaved_artifacts;
use super::writing::append_note;
use crate::assistants::AssistantHome;
use crate::attachments::{AttachmentStore, MAX_ATTACHMENTS_PER_TURN};
use crate::handoff::architect::ask_thread_id;

/// The tool's registered name.
pub const SAVE_MARKDOWN_TOOL_NAME: &str = "save_markdown";

/// The note's head that names the turn's saved files in a reply.
pub const SAVED_FILES_HEAD: &str = "Saved to this conversation's files:";

/// The first line of a file saved from `content` (#12832 crit 7).
pub const ASSISTANT_WRITTEN: &str =
    "> Written by the assistant; not an export of a saved document.";

/// The steer to two short saves, in the tool description and the system
/// prompt (#12832, Dc4 UAT at 553b75d7e3: one long save ran out the ask's
/// time, then the reply claimed both files).
/// Test: `super::tests::save_markdown_tests::the_prompt_and_tool_steer_to_two_short_saves`.
pub const TWO_SAVES: &str = "Save an article and its teaser as two separate `save_markdown` \
     calls, each short. Call `save_markdown` before you say any file was saved; if no call \
     succeeded, say no file was saved.";

/// The statement that replaces a reply paragraph claiming a save no call made.
pub const NO_FILE_SAVED: &str = "No file was saved this turn.";

/// A save verb; the rest of its sentence is a claim about saved files.
static SAVE_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:saved|written|wrote|stored)\b").expect("static regex"));

/// The end of a sentence: `.`, `!` or `?` before whitespace or the end, or a
/// line break.
pub(super) static SENTENCE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!?](?:\s|$)|\n").expect("static regex"));

/// A file name `name.ext`, any extension of one to five letters or digits;
/// group 1 is the extension.
static FILE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9_./~:-]*[A-Za-z0-9_-]\.([A-Za-z0-9]{1,5})\b").expect("static regex")
});

/// A first-person "I saved", with or without a file name; #12832 also
/// "I have stored/delivered".
pub(super) static FIRST_PERSON_SAVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:i|we)(?:'ve| have)?\s+(?:(?:now|just|also|already)\s+)?(?:saved|stored|delivered)\b")
        .expect("static regex")
});

/// A passive "has been saved/stored/delivered"; a claim only beside a
/// [`FILE_NOUN`], so an article's own prose is left alone.
pub(super) static PASSIVE_SAVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:has|have|is|are|was|were)(?:\s+been)?\s+(?:\w+\s+)?(?:saved|stored|delivered)\b",
    )
    .expect("static regex")
});

/// A word naming a saved artifact.
static FILE_NOUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:files?|markdown|documents?|article|teaser|attachments?)\b")
        .expect("static regex")
});

/// A UI thread id naming the file store an ask saves into (#12832, Dc4).
///
/// Why: the chat UI's thread must own the files its turn saves. A value that
/// is not a UI thread id is refused, never replaced by the ask's default
/// store (`ta-ask:<id>`), so a file can never land in the wrong thread.
/// What: `thr_` and 16 lower-case hex digits; anything else is `Err`, and a
/// serde error, so a request carrying one is refused as a bad request.
/// Test: `super::tests::save_markdown_tests::a_files_session_is_a_ui_thread_id_or_refused`,
/// `crate::ask::daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FilesSession(String);

impl FilesSession {
    /// `raw` when it is `thr_` and 16 lower-case hex digits.
    ///
    /// # Errors
    ///
    /// A message naming the rule `raw` broke.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let hex = raw.strip_prefix("thr_").unwrap_or_default();
        if hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(raw.to_string()))
        } else {
            Err(format!(
                "files_session `{raw}` is not a thread id (`thr_` and 16 lower-case hex digits)"
            ))
        }
    }

    /// The id, as the attachments session name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FilesSession {
    type Error = String;
    fn try_from(raw: String) -> Result<Self, String> {
        Self::parse(&raw)
    }
}

impl From<FilesSession> for String {
    fn from(session: FilesSession) -> Self {
        session.0
    }
}

/// Saves markdown into one thread's own folder under `<home>/attachments`.
///
/// What: built once per ask ([`super::build_registry`]), so `writes` counts
/// one ask's saves; past [`MAX_ATTACHMENTS_PER_TURN`] a save is refused.
/// A `source` is looked up in the home's OKG at write time.
/// Test: `super::tests::save_markdown_tests::an_ask_saves_markdown_into_its_thread_store`,
/// `super::tests::save_markdown_tests::a_ninth_save_in_one_ask_is_refused`,
/// `super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`.
pub struct SaveMarkdownTool {
    root: PathBuf,
    okg: PathBuf,
    session: String,
    writes: AtomicUsize,
    /// This ask's tool calls so far, for [`retyped_document`].
    calls: ToolCalls,
    /// #12795: the home the approval gate and the project root are read from.
    home: AssistantHome,
    /// #12795: the thread `AskTurn::current_or` names outside an ask turn,
    /// which the gate refuses.
    fallback_thread: String,
}

impl SaveMarkdownTool {
    /// A tool writing into `<home>/attachments/<session>`. Touches no
    /// filesystem; `session` is checked at each write.
    pub fn new(home: &AssistantHome, session: impl Into<String>) -> Self {
        Self {
            root: home.attachments_dir(),
            okg: home.okg_dir(),
            session: session.into(),
            writes: AtomicUsize::new(0),
            calls: ToolCalls::default(),
            home: home.clone(),
            fallback_thread: ask_thread_id(home.id()),
        }
    }

    /// Read this ask's tool calls from `calls`, the record the ask logs into.
    #[must_use]
    pub fn with_calls(mut self, calls: ToolCalls) -> Self {
        self.calls = calls;
        self
    }
}

/// Where a save's text comes from.
enum Body {
    /// The model's own text.
    Content(String),
    /// A document title or OKG path; its source file's bytes are saved.
    Source(String),
}

/// `args[key]` as text: `None` when absent or null, `Err` when not a string.
fn text_arg(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("`{key}` must be text")),
    }
}

/// What `args` asks for: the body, the title and, for a revise, the saved
/// file to replace.
type Parsed = (Body, Option<String>, Option<String>);

/// The body, title and `replace` name `args` give; exactly one of `content`
/// or `source`.
///
/// #12832 (Dc4 UAT at 553b75d7e3): a key other than `content`, `source`,
/// `title` or `replace` (`path`, `filename`, …) is ignored and never used;
/// only its name is logged. #12795: a blank `replace` is no `replace`.
/// Test: `super::tests::save_markdown_tests::an_unknown_key_is_ignored_and_never_a_path`.
fn parse_args(args: &Value) -> Result<Parsed, String> {
    let Some(args) = args.as_object() else {
        return Err("arguments must be an object with `content` or `source`".into());
    };
    let ignored: Vec<&str> = args
        .keys()
        .map(String::as_str)
        .filter(|k| !matches!(*k, "content" | "source" | "title" | "replace"))
        // #12795: the gated keys route to `gated` before this parse.
        .filter(|k| !matches!(*k, "category" | "restore" | "approval_id"))
        .collect();
    if !ignored.is_empty() {
        tracing::info!(
            ?ignored,
            "ask: {SAVE_MARKDOWN_TOOL_NAME} ignored unknown argument keys"
        );
    }
    let title = text_arg(args, "title")?;
    // #12832 criterion 7: a document is exported by `source`, never retyped.
    let body = match (text_arg(args, "content")?, text_arg(args, "source")?) {
        (Some(content), None) => Body::Content(content),
        (None, Some(source)) => Body::Source(source),
        (Some(_), Some(_)) => {
            return Err("give `content` or `source`, not both".into());
        }
        (None, None) => {
            return Err(
                "give `content` (your own markdown) or `source` (a document's title or OKG path)"
                    .into(),
            );
        }
    };
    let replace = text_arg(args, "replace")?.filter(|name| !name.trim().is_empty());
    Ok((body, title, replace))
}

/// `content` without a leading [`ASSISTANT_WRITTEN`] line and the line
/// breaks after it; any other `content` unchanged.
/// Test: `super::tests::read_saved_tests::a_reread_article_saved_back_keeps_one_provenance_line`.
fn written_body(content: &str) -> &str {
    match content.trim_start().strip_prefix(ASSISTANT_WRITTEN) {
        Some(rest) if rest.is_empty() || rest.starts_with(['\r', '\n']) => {
            rest.trim_start_matches(['\r', '\n'])
        }
        _ => content,
    }
}

/// `content` as a saved file holds it: one [`ASSISTANT_WRITTEN`] line first
/// (#12832: a reread file already carries the line; never stack it).
fn labelled(content: &str) -> String {
    format!("{ASSISTANT_WRITTEN}\n\n{}", written_body(content))
}

/// The first `#` heading of `content`, without its `#`s.
fn first_heading(content: &str) -> Option<&str> {
    content
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim())
}

/// The title of the existing document a `content` save with `title` retypes.
///
/// Why: #12832 crit 7 (owner UAT at 6c575d4cf9) — on the natural prompt the
/// model passed invented `content` for an existing document, so the saved
/// file held neither its text nor its source.
/// What: the `title` and the first heading of `content`, each [`normalize`]d,
/// name a document when one equals any title in [`okg_docs::documents`], or
/// holds, as whole words, a title of two or more words of a document a
/// successful `okg_search` (or other `okg` tool) call of this ask returned a
/// `rel:` line for. Returns that document's first title; `None` otherwise.
/// Test: `super::tests::save_markdown_tests::inline_content_for_a_known_document_is_refused`.
pub fn retyped_document(
    okg: &Path,
    title: Option<&str>,
    content: &str,
    calls: &[ToolCallRecord],
) -> Option<String> {
    let names: Vec<String> = [title, first_heading(content)]
        .into_iter()
        .flatten()
        .map(normalize)
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        return None;
    }
    let docs = okg_docs::documents(okg, MAX_FILES_SCANNED);
    let first = |d: &Document| d.titles.first().cloned();
    if let Some(doc) = docs
        .iter()
        .find(|d| d.titles.iter().any(|t| names.contains(&normalize(t))))
    {
        return first(doc);
    }
    let read = |d: &Document| {
        let line = format!("{}:", d.rel);
        calls.iter().any(|c| {
            c.ok && (c.name == OKG_SEARCH_TOOL_NAME || c.name.contains("okg"))
                && c.text.contains(&line)
        })
    };
    let holds = |t: &String| {
        let t = normalize(t);
        t.contains(' ')
            && names
                .iter()
                .any(|n| format!(" {n} ").contains(&format!(" {t} ")))
    };
    docs.iter()
        .find(|d| read(d) && d.titles.iter().any(holds))
        .and_then(first)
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
                // #12832 (Dc4 UAT at 553b75d7e3): steer to two short saves.
                "description": format!(
                    "Save markdown as a file in this conversation's files. Give exactly one of \
                     `content` (markdown you wrote) or `source` (an existing document's title or \
                     OKG path: its own text is copied unchanged; use this to export a document, \
                     never retype it), and an optional short title; the file name and folder are \
                     chosen for you. Text only: no images or other file types. Returns the saved \
                     file's name and path. To revise a file you saved in this conversation, read \
                     it with `read_saved_markdown`, then pass its name as `replace` with the full \
                     new `content`: the same file is rewritten, never copied; the result lists \
                     its kept `revisions`. To save into the project instead, add `category` (the \
                     kind, one lower-case folder name such as `briefs`): the file is saved at \
                     `media/<kind>/<doc-id>.md`, where the doc id is made from the title and the \
                     text, and the result returns `doc_id`. Nothing is written until the owner \
                     replies yes; then call again with the same arguments plus `approval_id`. \
                     The same text saved twice in one kind is refused. To put a \
                     kept revision back, pass `replace` and `restore` (a revision name such as \
                     `1.md`); it also needs the owner's yes and `approval_id`. {TWO_SAVES}"
                ),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "content": { "type": "string", "description": "Markdown you wrote." },
                        "source": {
                            "type": "string",
                            "description": "A document's title or OKG path, as okg_search shows it; its text is copied unchanged."
                        },
                        "title": {
                            "type": "string",
                            "description": "Optional short title; the file name is made from it."
                        },
                        // #12795: revise the assistant's own saved file in place.
                        "replace": {
                            "type": "string",
                            "description": "The name of a file you saved in this conversation, as save_markdown or read_saved_markdown named it; that file is rewritten with `content`. Never a path."
                        },
                        // #12795: approval-gated writes.
                        "category": {
                            "type": "string",
                            "description": "The kind: one lower-case folder name (letters, digits, `-`, `_`) such as `briefs`, never a path. After the owner's yes the file is saved at `media/<kind>/<doc-id>.md` in the project."
                        },
                        "restore": {
                            "type": "string",
                            "description": "With `replace`: the kept revision (such as `1.md`) to put back, after the owner's yes."
                        },
                        "approval_id": {
                            "type": "string",
                            "description": "The approval id a `category` or `restore` call returned, once the owner replied yes."
                        }
                    }
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        // #12795: a project or restore write runs only through the gate.
        if gated::wanted(&args) {
            return gated::execute(self, args).await;
        }
        let fail = |why: &str| ToolResult::err(format!("{SAVE_MARKDOWN_TOOL_NAME}: {why}"));
        let (body, title, replace) = match parse_args(&args) {
            Ok(parsed) => parsed,
            Err(why) => return fail(&why),
        };
        // #12832: a slot is reserved before the write and given back on failure.
        // #12795: a revise takes a slot too.
        if self.writes.fetch_add(1, Ordering::SeqCst) >= MAX_ATTACHMENTS_PER_TURN {
            self.writes.fetch_sub(1, Ordering::SeqCst);
            return fail(&format!(
                "at most {MAX_ATTACHMENTS_PER_TURN} files per ask; this one was not saved"
            ));
        }
        let (root, okg, session) = (self.root.clone(), self.okg.clone(), self.session.clone());
        let calls = self.calls.snapshot();
        let saved = tokio::task::spawn_blocking(move || {
            if let Some(name) = replace {
                // #12795: rewrite the named saved file in place.
                let Body::Content(content) = body else {
                    return Err("`replace` takes the full new `content`, not `source`".into());
                };
                return revise::revise(&root, &session, &name, &content, &calls)
                    .map(|row| (row, "revised"));
            }
            let (title, content) = match body {
                Body::Content(content) => {
                    // #12832 crit 7: an existing document is exported, never retyped.
                    if let Some(doc) = retyped_document(&okg, title.as_deref(), &content, &calls) {
                        return Err(format!(
                            "existing document: pass source=\"{doc}\" to export it unchanged. \
                             Never retype a document into `content`; `content` is only for new \
                             text you wrote, under a title that is not the document's"
                        ));
                    }
                    // #12795: a file this ask read is revised, never saved again as a copy.
                    if let Some(name) =
                        revise::use_replace(&root, &session, title.as_deref(), &calls)
                    {
                        return Err(format!(
                            "`{name}` is already saved in this conversation and you read it: to \
                             change it, pass replace=\"{name}\" with the full new `content`. For \
                             a separate new file, use a different title"
                        ));
                    }
                    (title, labelled(&content))
                }
                Body::Source(source) => {
                    let exported = read_source(&okg, &source)?;
                    (title.or(exported.heading.clone()), provenance(&exported))
                }
            };
            AttachmentStore::new(root)
                .save_markdown(&session, title.as_deref(), &content)
                .map(|row| (row, "saved"))
                .map_err(|e| e.to_string())
        })
        .await;
        match saved {
            Ok(Ok((row, status))) => {
                let file = row
                    .stored_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                tracing::info!(session = %row.session_id, %file, bytes = row.size, %status, "ask: {SAVE_MARKDOWN_TOOL_NAME} wrote a file");
                // #12795: the kept revisions `restore` can name.
                let revisions: Vec<&str> =
                    row.revisions.iter().map(|r| r.stored.as_str()).collect();
                ToolResult::ok(
                    json!({
                        "status": status,
                        "file": file,
                        "path": row.stored_path.display().to_string(),
                        "bytes": row.size,
                        "revisions": revisions,
                    })
                    .to_string(),
                )
            }
            Ok(Err(e)) => {
                self.writes.fetch_sub(1, Ordering::SeqCst);
                fail(&e)
            }
            Err(e) => {
                self.writes.fetch_sub(1, Ordering::SeqCst);
                fail(&format!("the write did not finish: {e}"))
            }
        }
    }
}

/// The `(file, path)` of each file `calls` saved or revised, in call order.
/// Test: `super::tests::save_markdown_tests::the_reply_names_each_saved_file_and_path`,
/// `super::tests::revise_saved_tests::settle_files_names_a_revised_file_and_does_not_flag_it`.
pub fn saved_files(calls: &[ToolCallRecord]) -> Vec<(String, String)> {
    calls
        .iter()
        .filter(|c| c.ok && c.name == SAVE_MARKDOWN_TOOL_NAME)
        .filter_map(|c| serde_json::from_str::<Value>(&c.text).ok())
        // #12795: a revised or restored file is this turn's write too.
        .filter(|v| matches!(v["status"].as_str(), Some("saved" | "revised" | "restored")))
        .filter_map(|v| {
            Some((
                v["file"].as_str()?.to_string(),
                v["path"].as_str()?.to_string(),
            ))
        })
        .collect()
}

/// The file name of each file `calls` saved, in call order (#12832 Dc4: an
/// ask reply returns them).
/// Test: `crate::ask::daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
pub fn saved_names(calls: &[ToolCallRecord]) -> Vec<String> {
    saved_files(calls)
        .into_iter()
        .map(|(file, _)| file)
        .collect()
}

/// `answer` with this turn's saved files named and any unsaved claim corrected.
///
/// Why: #12832 criterion 9 — the reply names each artifact and its path and
/// never claims one that was not written; the reply is what the turn log and
/// the thread file record, so each write is logged there by name.
/// What: typographic apostrophes are read as `'`. Every file name of any
/// extension in a sentence after "saved", "written", "wrote" or "stored",
/// with or without a subject, is a claim. With no file saved, each paragraph
/// holding a claim ([`claims_a_save`]) is replaced by [`NO_FILE_SAVED`], once
/// (#12832, Dc4 UAT at 553b75d7e3: an appended note left the false claim
/// standing), except a paragraph citing a refused duplicate save's existing
/// file ([`cites_existing`], #13345). With a file saved, each claimed name no `save_markdown` call of
/// this turn wrote, and each artifact claimed by noun that no saved file
/// covers ([`unsaved_artifacts`]), gets a "Not saved" note, then a [`SAVED_FILES_HEAD`] note
/// lists each saved file as `` `file` at `path` ``. Any other answer is
/// unchanged.
/// Test: `super::tests::save_markdown_tests::the_reply_names_each_saved_file_and_path`,
/// `super::tests::save_markdown_tests::a_claimed_file_that_was_not_written_is_corrected`,
/// `super::tests::save_markdown_tests::a_false_save_claim_paragraph_is_replaced_not_appended_to`,
/// `super::tests::save_markdown_tests::an_unnamed_artifact_claim_beside_one_save_is_flagged`,
/// `super::tests::source_lookup_tests::a_refused_duplicate_save_keeps_its_path_through_both_settles`,
/// `super::tests::source_lookup_tests::a_new_save_claim_beside_a_refused_duplicate_is_still_replaced`.
pub fn settle_files(answer: &str, calls: &[ToolCallRecord]) -> String {
    let saved = saved_files(calls);
    if saved.is_empty() {
        // #13345: a refused duplicate save's own result names a file on disk.
        let existing: Vec<&str> = calls
            .iter()
            .filter(|c| !c.ok && c.name == SAVE_MARKDOWN_TOOL_NAME)
            .filter_map(|c| gated::already_saved(&c.text))
            .collect();
        return replace_claims(answer, &existing);
    }
    let mut out = answer.to_string();
    let folded = answer.replace(['\u{2019}', '\u{2018}'], "'");
    let unsaved: Vec<String> = claimed_files(&folded)
        .into_iter()
        .filter(|claimed| !saved.iter().any(|(file, _)| file == claimed))
        .collect();
    // #12832 crit 9: an artifact claimed by noun alone ("the teaser") is checked too.
    let names: Vec<String> = saved.iter().map(|(file, _)| file.clone()).collect();
    let artifacts = unsaved_artifacts(&folded, &names, &unsaved);
    let mut list: Vec<String> = unsaved.iter().map(|f| format!("`{f}`")).collect();
    list.extend(artifacts.iter().map(|noun| format!("the {noun}")));
    if !list.is_empty() {
        append_note(
            &mut out,
            &format!(
                "Not saved: {}. No such file was written this turn.",
                list.join(", ")
            ),
        );
        tracing::warn!(
            claimed = list.len(),
            "ask: the reply claimed files this turn did not save"
        );
    }
    let list: Vec<String> = saved
        .iter()
        .map(|(file, path)| format!("`{file}` at `{path}`"))
        .collect();
    append_note(
        &mut out,
        &format!("{SAVED_FILES_HEAD} {}.", list.join("; ")),
    );
    out
}

/// Longest excerpt of a replaced paragraph the debug log carries (#13345).
const LOGGED_PARAGRAPH_CHARS: usize = 500;

/// `answer` with each paragraph claiming a save replaced by one
/// [`NO_FILE_SAVED`]; for a turn that saved no file (#12832 crit 9). A
/// paragraph citing a file a refused duplicate save named (`existing`) is
/// kept ([`cites_existing`], #13345).
fn replace_claims(answer: &str, existing: &[&str]) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut replaced = 0usize;
    for paragraph in answer.split("\n\n") {
        if !claims_a_save(paragraph) || cites_existing(paragraph, existing) {
            kept.push(paragraph);
            continue;
        }
        // #13345: the replaced words are the evidence a wrong replacement needs.
        let excerpt: String = paragraph.chars().take(LOGGED_PARAGRAPH_CHARS).collect();
        tracing::debug!(paragraph = %excerpt, "ask: a save claim paragraph was replaced");
        if replaced == 0 {
            kept.push(NO_FILE_SAVED);
        }
        replaced += 1;
    }
    if replaced == 0 {
        return answer.to_string();
    }
    tracing::warn!(
        paragraphs = replaced,
        "ask: the reply claimed a save this turn did not make; the claim was replaced"
    );
    kept.join("\n\n")
}

/// Whether `paragraph` cites a file a refused duplicate save named and
/// claims no other file.
///
/// Why: #13345 — a turn whose save was refused as a duplicate has saved no
/// file, so the reply's truthful "already saved at `<path>`" paragraph was
/// replaced by [`NO_FILE_SAVED`] and the existing path was lost.
/// What: `existing` holds the `media/<kind>/<file>` paths the refused calls'
/// results name ([`gated::already_saved`]). The paragraph is split on
/// [`SENTENCE_END`]. True when at least one sentence claims a save
/// ([`claims_a_save`]) and every such sentence holds one of the `existing`
/// paths and claims ([`claimed_files`]) only their base names; any other
/// claiming sentence keeps the paragraph a false claim.
/// Test: `super::tests::source_lookup_tests::a_refused_duplicate_save_keeps_its_path_through_both_settles`,
/// `super::tests::source_lookup_tests::a_new_save_claim_beside_a_refused_duplicate_is_still_replaced`,
/// `super::tests::source_lookup_tests::a_noun_only_save_claim_beside_a_refused_duplicate_is_replaced`,
/// `super::tests::source_lookup_tests::a_name_before_its_save_verb_beside_a_refused_duplicate_is_replaced`.
fn cites_existing(paragraph: &str, existing: &[&str]) -> bool {
    let folded = paragraph.replace(['\u{2019}', '\u{2018}'], "'");
    let refused = |file: &String| {
        existing
            .iter()
            .any(|path| path.rsplit('/').next() == Some(file.as_str()))
    };
    // #13345: each claiming sentence on its own, so a new claim beside the citation fails.
    let claims: Vec<&str> = SENTENCE_END
        .split(&folded)
        .filter(|sentence| claims_a_save(sentence))
        .collect();
    !claims.is_empty()
        && claims.iter().all(|sentence| {
            existing.iter().any(|path| sentence.contains(path))
                && claimed_files(sentence).iter().all(refused)
        })
}

/// Whether `paragraph` says a file was saved: a first-person save, a passive
/// save beside a [`FILE_NOUN`], or a file name after a save verb.
fn claims_a_save(paragraph: &str) -> bool {
    let folded = paragraph.replace(['\u{2019}', '\u{2018}'], "'");
    FIRST_PERSON_SAVE.is_match(&folded)
        || (PASSIVE_SAVE.is_match(&folded) && FILE_NOUN.is_match(&folded))
        || !claimed_files(&folded).is_empty()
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
