//! `gmail_draft` and `drive_create`: the Google writes that make something
//! new on the assistant's bound account (#13317).
//!
//! Why: the owner's proposal frees the writes that change nothing already
//! there: a Gmail draft (sent by no one) and a new Doc or folder. They run
//! behind the approved-write wrapper like every other Google write, which
//! classes them from `[write_classes]`; this module only does the write.
//! What: [`GmailDraftTool`] and [`DriveCreateTool`] each refuse any account
//! or calendar argument and any argument outside their own, validate the
//! rest (no line break in a mail header, bounded lengths), resolve the bound
//! account ([`AccountSource`]), then make exactly one [`CreateBackend`] call.
//! The result carries Google's ids as JSON fields only. Neither tool takes a
//! local path, an attachment, a recipient list for sending, or a parent
//! folder, so neither can upload, send or write into someone else's folder.
//! Test: `crate::ask::tests::google_writes_tests` — the tool tests.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_gworkspace::api::services::docs::core::create_document;
use trusty_gworkspace::api::services::drive::files::manage_drive_file;
use trusty_gworkspace::api::services::gmail::messages::compose_email;

use crate::ask::calendar::STEERING_KEYS;
use crate::ask::gw_backend::{
    AccountSource, BackendError, accepted, account_refusal, backend_refusal, require_account,
    user_client,
};
use crate::assistants::AssistantHome;

/// The Gmail draft tool's registered name.
pub const GMAIL_DRAFT_TOOL_NAME: &str = "gmail_draft";

/// The new Doc or folder tool's registered name.
pub const DRIVE_CREATE_TOOL_NAME: &str = "drive_create";

/// Every tool name [`register_google_creates`] registers.
pub const GOOGLE_CREATE_TOOLS: &[&str] = &[GMAIL_DRAFT_TOOL_NAME, DRIVE_CREATE_TOOL_NAME];

/// The only argument keys `gmail_draft` reads.
const DRAFT_KEYS: &[&str] = &["to", "cc", "bcc", "subject", "body"];

/// The only argument keys `drive_create` reads.
const CREATE_KEYS: &[&str] = &["kind", "title"];

/// Longest header value (`to`, `cc`, `bcc`, `subject`), in characters.
const MAX_HEADER_CHARS: usize = 2_000;

/// Longest draft body, in characters.
const MAX_BODY_CHARS: usize = 50_000;

/// Longest Doc or folder title, in characters.
const MAX_TITLE_CHARS: usize = 255;

/// One validated Gmail draft. Built before any account or backend call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftFields {
    pub to: String,
    pub cc: Option<String>,
    pub bcc: Option<String>,
    pub subject: String,
    pub body: String,
}

/// What `drive_create` makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewFile {
    /// A new, empty Google Doc.
    Doc,
    /// A new Drive folder in the account's own Drive root.
    Folder,
}

/// The seam over the Google create calls; every method takes the account.
#[async_trait]
pub trait CreateBackend: Send + Sync {
    /// Save `draft` as a Gmail draft of `account`; nothing is sent.
    async fn create_draft(&self, account: &str, draft: &DraftFields)
    -> Result<Value, BackendError>;
    /// Create a new `kind` named `title` in `account`'s Drive.
    async fn create_file(
        &self,
        account: &str,
        kind: NewFile,
        title: &str,
    ) -> Result<Value, BackendError>;
}

/// The production backend: `trusty_gworkspace` with the account on every call.
pub struct LiveCreate;

#[async_trait]
impl CreateBackend for LiveCreate {
    async fn create_draft(
        &self,
        account: &str,
        draft: &DraftFields,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        // #13317: only these keys reach compose_email: no attachment, no path.
        let mut args = json!({
            "action": "draft",
            "account": account,
            "to": draft.to,
            "subject": draft.subject,
            "body": draft.body,
        });
        for (key, value) in [("cc", &draft.cc), ("bcc", &draft.bcc)] {
            if let Some(value) = value {
                args[key] = json!(value);
            }
        }
        let body = compose_email(&client, args)
            .await
            .map_err(|_| BackendError::Request)?;
        accepted(body)
    }

    async fn create_file(
        &self,
        account: &str,
        kind: NewFile,
        title: &str,
    ) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let client = user_client()?;
        let body = match kind {
            NewFile::Doc => {
                create_document(&client, json!({"account": account, "title": title})).await
            }
            // #13317: no `parent_id`: the folder lands in the account's own root.
            NewFile::Folder => {
                let args = json!({"action": "create_folder", "account": account, "name": title});
                manage_drive_file(&client, args).await
            }
        };
        accepted(body.map_err(|_| BackendError::Request)?)
    }
}

/// Register each of `gmail_draft` and `drive_create` that `wanted` names,
/// for `home`.
/// Test: `crate::ask::tests::google_writes_tests::a_google_write_is_registered_only_where_a_row_names_it`.
pub fn register_google_creates(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    wanted: &dyn Fn(&str) -> bool,
) {
    let backend: Arc<dyn CreateBackend> = Arc::new(LiveCreate);
    if wanted(GMAIL_DRAFT_TOOL_NAME) {
        registry.register(Arc::new(GmailDraftTool::new(
            AccountSource::for_home(home),
            Arc::clone(&backend),
        )));
    }
    if wanted(DRIVE_CREATE_TOOL_NAME) {
        registry.register(Arc::new(DriveCreateTool::new(
            AccountSource::for_home(home),
            backend,
        )));
    }
}

/// Refuse a steering key, then any key outside `allowed`.
fn only_keys(args: &Value, allowed: &[&str]) -> Result<(), String> {
    if let Some(key) = STEERING_KEYS.iter().find(|k| args.get(**k).is_some()) {
        return Err(format!(
            "`{key}` is not an argument: this tool acts only as the account the owner \
             bound to this assistant"
        ));
    }
    let map = args.as_object().ok_or("arguments must be an object")?;
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(format!("`{key}` is not an argument of this tool")),
        None => Ok(()),
    }
}

/// The string `key` of `args`, trimmed, at most `max` characters; `None`
/// when absent or null. A header value may hold no control character, so it
/// cannot add a header line.
fn bounded(args: &Value, key: &str, max: usize, header: bool) -> Result<Option<String>, String> {
    let text = match args.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(text)) => text.trim(),
        Some(_) => return Err(format!("`{key}` must be a string")),
    };
    if text.chars().count() > max {
        return Err(format!("`{key}` is longer than {max} characters"));
    }
    if header && text.chars().any(char::is_control) {
        return Err(format!(
            "`{key}` may not hold a line break or control character"
        ));
    }
    Ok(Some(text.to_string()))
}

/// Validate `gmail_draft` arguments, before any account or backend call.
/// Test: `crate::ask::tests::google_writes_tests::invalid_create_arguments_never_reach_google`.
pub fn parse_draft(args: &Value) -> Result<DraftFields, String> {
    only_keys(args, DRAFT_KEYS)?;
    let to = bounded(args, "to", MAX_HEADER_CHARS, true)?
        .filter(|to| !to.is_empty())
        .ok_or("`to` is required")?;
    Ok(DraftFields {
        to,
        cc: bounded(args, "cc", MAX_HEADER_CHARS, true)?.filter(|v| !v.is_empty()),
        bcc: bounded(args, "bcc", MAX_HEADER_CHARS, true)?.filter(|v| !v.is_empty()),
        subject: bounded(args, "subject", MAX_HEADER_CHARS, true)?.unwrap_or_default(),
        body: bounded(args, "body", MAX_BODY_CHARS, false)?.unwrap_or_default(),
    })
}

/// Validate `drive_create` arguments, before any account or backend call.
/// Test: `crate::ask::tests::google_writes_tests::invalid_create_arguments_never_reach_google`.
pub fn parse_create(args: &Value) -> Result<(NewFile, String), String> {
    only_keys(args, CREATE_KEYS)?;
    let kind = match args.get("kind").and_then(Value::as_str) {
        Some("doc") => NewFile::Doc,
        Some("folder") => NewFile::Folder,
        _ => return Err("`kind` must be doc or folder".into()),
    };
    let title = bounded(args, "title", MAX_TITLE_CHARS, true)?
        .filter(|title| !title.is_empty())
        .ok_or("`title` is required")?;
    Ok((kind, title))
}

/// The id field of a Google answer, or `Unexpected` when it has none.
fn id_of(body: &Value, key: &str) -> Result<Value, BackendError> {
    match body.get(key).and_then(Value::as_str) {
        Some(id) if !id.is_empty() => Ok(json!(id)),
        _ => Err(BackendError::Unexpected),
    }
}

/// The Gmail draft tool. Test: `crate::ask::tests::google_writes_tests`.
pub struct GmailDraftTool {
    source: AccountSource,
    backend: Arc<dyn CreateBackend>,
}

impl GmailDraftTool {
    /// A tool over an account source and a backend; touches nothing.
    pub fn new(source: AccountSource, backend: Arc<dyn CreateBackend>) -> Self {
        Self { source, backend }
    }
}

#[async_trait]
impl ToolExecutor for GmailDraftTool {
    fn name(&self) -> &str {
        GMAIL_DRAFT_TOOL_NAME
    }

    fn schema(&self) -> Value {
        let words = |what: &str| json!({"type": "string", "description": what});
        json!({
            "type": "function",
            "function": {
                "name": GMAIL_DRAFT_TOOL_NAME,
                "description": "Save an email as a draft in this assistant's own Gmail. \
                                Nothing is sent. The account is set by the owner; you \
                                cannot choose it. No attachments.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "to": words("Recipient addresses, comma separated."),
                        "cc": words("Cc addresses, comma separated."),
                        "bcc": words("Bcc addresses, comma separated."),
                        "subject": words("The subject line."),
                        "body": words("The plain-text body.")
                    },
                    "required": ["to"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let draft = match parse_draft(&args) {
            Ok(draft) => draft,
            Err(cause) => return ToolResult::err(format!("{GMAIL_DRAFT_TOOL_NAME}: {cause}")),
        };
        let account = match self.source.resolve().await {
            Ok(account) => account,
            Err(e) => return account_refusal(GMAIL_DRAFT_TOOL_NAME, &e),
        };
        let saved = self
            .backend
            .create_draft(&account.identity, &draft)
            .await
            .and_then(|body| id_of(&body, "id"));
        match saved {
            Ok(id) => ToolResult::ok(json!({"status": "drafted", "draft_id": id}).to_string()),
            Err(e) => backend_refusal(GMAIL_DRAFT_TOOL_NAME, &e),
        }
    }
}

/// The new Doc or folder tool. Test: `crate::ask::tests::google_writes_tests`.
pub struct DriveCreateTool {
    source: AccountSource,
    backend: Arc<dyn CreateBackend>,
}

impl DriveCreateTool {
    /// A tool over an account source and a backend; touches nothing.
    pub fn new(source: AccountSource, backend: Arc<dyn CreateBackend>) -> Self {
        Self { source, backend }
    }
}

#[async_trait]
impl ToolExecutor for DriveCreateTool {
    fn name(&self) -> &str {
        DRIVE_CREATE_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": DRIVE_CREATE_TOOL_NAME,
                "description": "Create a new, empty Google Doc or a new folder in this \
                                assistant's own Google Drive. The account is set by the \
                                owner; you cannot choose it. It changes no existing file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["doc", "folder"]},
                        "title": {"type": "string", "description": "The Doc title or folder name."}
                    },
                    "required": ["kind", "title"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let (kind, title) = match parse_create(&args) {
            Ok(request) => request,
            Err(cause) => return ToolResult::err(format!("{DRIVE_CREATE_TOOL_NAME}: {cause}")),
        };
        let account = match self.source.resolve().await {
            Ok(account) => account,
            Err(e) => return account_refusal(DRIVE_CREATE_TOOL_NAME, &e),
        };
        let (key, label) = match kind {
            NewFile::Doc => ("documentId", "doc"),
            NewFile::Folder => ("id", "folder"),
        };
        let made = self
            .backend
            .create_file(&account.identity, kind, &title)
            .await
            .and_then(|body| id_of(&body, key));
        match made {
            Ok(id) => ToolResult::ok(
                json!({"status": "created", "kind": label, "file_id": id, "title": title})
                    .to_string(),
            ),
            Err(e) => backend_refusal(DRIVE_CREATE_TOOL_NAME, &e),
        }
    }
}
