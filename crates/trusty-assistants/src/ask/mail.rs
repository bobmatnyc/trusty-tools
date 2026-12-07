//! `send_email`: the ask path's one mail tool, sent only after the owner's
//! typed yes (#12453).
//!
//! Why: an assistant may draft an email, but it sends only after the owner
//! replies `yes` to that exact draft in the same chat thread. Without that
//! permission nothing is sent.
//! What: [`SendEmailTool`] follows the caller pattern of
//! [`crate::ask::approval`]. The account comes from
//! [`crate::ask::bound_account::forced_account`] only; an `account` argument
//! from the model is ignored, and with no binding the tool fails closed.
//! The ask turn is read on the async task, before `spawn_blocking`.
//! Without `approval_id` it validates the draft, records it with `propose`
//! and returns the exact draft text, its id and the reply-`yes` step; nothing
//! is sent. With `approval_id` it rebuilds the same canonical payload, asks
//! `permission` (kind [`SEND_MAIL_KIND`], one-shot) and only on `Ok` sends
//! through a [`MailSender`]. [`GworkspaceSender`] is the production sender:
//! it calls the loaded `gworkspace` MCP `compose_email` tool with
//! `action: send` directly, from a private registry the model never sees.
//! Test: `super::tests::mail_tests` — the whole module.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use thiserror::Error;
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::approval::{ApprovalCtx, permission, propose};
use super::bound_account::{AccountBinding, forced_account};
use crate::assistants::AssistantHome;
use crate::handoff::architect::ask_thread_id;

/// The tool's registered name.
pub const SEND_EMAIL_TOOL_NAME: &str = "send_email";
/// The approval-gate action kind; fixed here, never taken from the model.
pub const SEND_MAIL_KIND: &str = "send_mail";
/// The provider whose bound account sends the mail.
/// See #12453: the gworkspace binding the ask's read tools use, never a second one.
pub const MAIL_PROVIDER: &str = super::gw_backend::GWORKSPACE_PROVIDER;
/// The server-config name of the Google Workspace MCP server.
pub const GWORKSPACE_SERVER: &str = "gworkspace";
/// The Google Workspace MCP tool that sends mail.
pub const COMPOSE_EMAIL_TOOL: &str = "compose_email";

/// The refusal when no account is bound to the assistant.
pub const NO_BINDING: &str = "no account is bound to this assistant";

const MAX_RECIPIENTS: usize = 20;
const MAX_ADDRESS_LEN: usize = 254;
const MAX_SUBJECT_CHARS: usize = 200;
const MAX_BODY_BYTES: usize = 50_000;

/// Why a draft was refused or a send failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MailError {
    /// The draft's arguments do not form a sendable email.
    #[error("{0}")]
    Invalid(String),
    /// The mail service answered and refused the send: nothing was sent.
    #[error("the mail service refused the send: {0}")]
    Rejected(String),
    /// The send did not complete (transport failure or timeout): the mail
    /// may or may not have gone out.
    #[error("the send did not complete: {0}")]
    Transport(String),
}

/// Whether `c` is invisible yet changes how text reads: a Unicode format
/// character (category Cf: zero-width, bidirectional embedding and isolate
/// controls, soft hyphen, byte-order mark, tags) or the line or paragraph
/// separator. The owner must see exactly what is sent.
/// Test: `super::tests::mail_tests::zero_width_characters_are_refused`,
/// `super::tests::mail_tests::line_and_paragraph_separators_are_refused`,
/// `super::tests::mail_tests::bidi_embedding_controls_are_refused`,
/// `super::tests::mail_tests::bidi_isolate_controls_are_refused`,
/// `super::tests::mail_tests::other_format_characters_are_refused`.
pub fn is_hidden_format(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Refuse `text` (argument `key`) holding an [`is_hidden_format`] character.
fn refuse_hidden(key: &str, text: &str) -> Result<(), MailError> {
    match text.chars().find(|c| is_hidden_format(*c)) {
        Some(c) => Err(MailError::Invalid(format!(
            "`{key}` holds the invisible character U+{:04X}; the owner must see exactly \
             what is sent",
            c as u32
        ))),
        None => Ok(()),
    }
}

// See #12453: the chat window strips these from every answer, so a draft
// holding one would hide text from the owner who approves it.
/// A line the window drops as a thread name: `thread_names.py` `_LINE_RE`,
/// any case, after optional whitespace and `-`/`+`/`>` markers.
static THREAD_NAME_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:[-+]\s+|>\s*)*[*_`]{0,3}thread-name[*_`]{0,3}:").expect("static regex")
});
/// The opening of a block the window renders as a chart, not text:
/// `viz.py` `BLOCK_RE`, widened to any case and any following text.
static VIZ_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)```viz").expect("static regex"));

/// Refuse `text` (argument `key`) holding a line the chat window would hide.
/// Test: `super::tests::mail_tests::a_thread_name_line_is_refused`,
/// `super::tests::mail_tests::a_viz_block_is_refused`,
/// `super::tests::mail_tests::a_normal_draft_passes_the_window_check`.
fn refuse_window_hidden(key: &str, text: &str) -> Result<(), MailError> {
    let hidden = if VIZ_OPEN.is_match(text) {
        "a ```viz block"
    } else if text.split('\n').any(|line| THREAD_NAME_LINE.is_match(line)) {
        "a `thread-name:` line"
    } else {
        return Ok(());
    };
    Err(MailError::Invalid(format!(
        "`{key}` holds {hidden}, which the chat window hides; the owner must see exactly \
         what is sent"
    )))
}

/// A validated email draft. Addresses are trimmed; order is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
}

impl Draft {
    /// The draft in the model's arguments, or why it is refused.
    ///
    /// What: `to` must be a non-empty list, `cc` an optional list; every
    /// address must look like one ([`looks_like_address`]); at most
    /// 20 recipients; `subject` non-empty, at most 200 characters, no control
    /// characters (a line break would add a header); `body` non-empty, at most
    /// 50,000 bytes, CRLF normalised to LF, then no control character but LF
    /// and tab (a lone CR is refused). Neither may hold an
    /// [`is_hidden_format`] character, and no field may hold a line the chat
    /// window hides ([`refuse_window_hidden`]). Every other argument, `account`
    /// included, is ignored. Runs before `propose`, so a refusal records
    /// nothing.
    /// Test: `super::tests::mail_tests::invalid_drafts_are_refused_and_nothing_is_recorded`,
    /// `super::tests::mail_tests::a_lone_carriage_return_is_refused_and_crlf_is_normalised`.
    pub fn from_args(args: &Value) -> Result<Self, MailError> {
        let invalid = |m: String| MailError::Invalid(m);
        let to = address_list(args, "to")?.unwrap_or_default();
        if to.is_empty() {
            return Err(invalid("`to` must list at least one address".into()));
        }
        let cc = address_list(args, "cc")?.unwrap_or_default();
        refuse_window_hidden("to", &to.join(", "))?;
        refuse_window_hidden("cc", &cc.join(", "))?;
        if to.len() + cc.len() > MAX_RECIPIENTS {
            return Err(invalid(format!(
                "at most {MAX_RECIPIENTS} recipients are allowed"
            )));
        }
        let subject = text_arg(args, "subject")?;
        if subject.trim().is_empty() || subject.chars().count() > MAX_SUBJECT_CHARS {
            return Err(invalid(format!(
                "`subject` must be 1 to {MAX_SUBJECT_CHARS} characters"
            )));
        }
        if subject.chars().any(char::is_control) {
            return Err(invalid(
                "`subject` may not contain control characters".into(),
            ));
        }
        refuse_hidden("subject", &subject)?;
        refuse_window_hidden("subject", &subject)?;
        // #12453: CRLF becomes LF; a lone CR left after that is refused.
        let body = text_arg(args, "body")?.replace("\r\n", "\n");
        if body.trim().is_empty() || body.len() > MAX_BODY_BYTES {
            return Err(invalid(format!(
                "`body` must be 1 to {MAX_BODY_BYTES} bytes"
            )));
        }
        if body.contains('\r') {
            return Err(invalid(
                "`body` holds a carriage return that does not end a line".into(),
            ));
        }
        if body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err(invalid(
                "`body` may not contain control characters other than line breaks and tabs".into(),
            ));
        }
        refuse_hidden("body", &body)?;
        refuse_window_hidden("body", &body)?;
        Ok(Self {
            to,
            cc,
            subject,
            body,
        })
    }

    /// The canonical payload the owner approves: `to`, `cc` (only when set),
    /// `subject`, `body`. The same draft always yields the same payload.
    pub fn payload(&self) -> Value {
        let mut payload = json!({
            "to": self.to.join(", "),
            "subject": self.subject,
            "body": self.body,
        });
        if !self.cc.is_empty() {
            payload["cc"] = json!(self.cc.join(", "));
        }
        payload
    }
}

/// The trimmed addresses of list argument `key`, `None` when absent.
fn address_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, MailError> {
    let Some(raw) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let items = raw
        .as_array()
        .ok_or_else(|| MailError::Invalid(format!("`{key}` must be a list of addresses")))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let address = item.as_str().map(str::trim).unwrap_or_default();
        if !looks_like_address(address) {
            return Err(MailError::Invalid(format!(
                "`{key}` holds `{}`, which is not an email address",
                item.as_str().unwrap_or("a non-string value")
            )));
        }
        out.push(address.to_string());
    }
    Ok(Some(out))
}

/// The string argument `key`, or why it is missing.
fn text_arg(args: &Value, key: &str) -> Result<String, MailError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| MailError::Invalid(format!("`{key}` must be a string")))
}

/// Whether `s` looks like one bare address, a local part, `@`, then a domain.
///
/// What: at most 254 bytes, one `@`, a local part of 1 to 64 bytes, a domain
/// of dot-separated non-empty labels (at least two) that neither start nor
/// end with `-`; printable ASCII only, and none of `,;<>()[]\"` or spaces,
/// so one entry is never a list or a display name.
/// Test: `super::tests::mail_tests::invalid_drafts_are_refused_and_nothing_is_recorded`.
pub fn looks_like_address(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_ADDRESS_LEN {
        return false;
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_graphic() && !",;<>()[]\\\"".contains(c))
    {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || local.len() > 64 || domain.contains('@') {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
}

/// Sends one approved draft on one account.
#[async_trait]
pub trait MailSender: Send + Sync {
    /// Send `draft` from `account`; an `Err` means it was not confirmed sent.
    async fn send(&self, account: &str, draft: &Draft) -> Result<(), MailError>;
}

/// The production sender: the loaded `gworkspace` MCP `compose_email` tool.
///
/// Why: reuse the ask's own MCP client path (the set `build_registry`
/// registers into its scratch registry) without exposing the tool to the
/// model.
/// What: keeps a private registry holding only
/// `mcp__gworkspace__compose_email` and dispatches
/// `{account, action: "send", to, cc?, subject, body}` to it. With no
/// gworkspace server loaded, the dispatch fails and so does the send.
/// An error result is [`MailError::Rejected`] when the tool answered or was
/// never reached ([`send_error`]), else [`MailError::Transport`].
/// Test: `super::tests::mail_tests::the_gworkspace_sender_calls_compose_email_send_on_the_account`,
/// `super::tests::mail_tests::an_in_band_tool_error_is_not_sent_and_a_transport_error_may_be`.
pub struct GworkspaceSender {
    inner: ToolRegistry,
}

impl GworkspaceSender {
    /// A sender over the `compose_email` tool in `loaded`, if any.
    pub fn from_loaded(loaded: &ToolRegistry) -> Self {
        Self {
            inner: loaded.gated(&[composed_name(GWORKSPACE_SERVER, COMPOSE_EMAIL_TOOL)]),
        }
    }
}

#[async_trait]
impl MailSender for GworkspaceSender {
    async fn send(&self, account: &str, draft: &Draft) -> Result<(), MailError> {
        let mut args = json!({
            "account": account,
            "action": "send",
            "to": draft.to.join(", "),
            "subject": draft.subject,
            "body": draft.body,
        });
        if !draft.cc.is_empty() {
            args["cc"] = json!(draft.cc.join(", "));
        }
        let name = composed_name(GWORKSPACE_SERVER, COMPOSE_EMAIL_TOOL);
        match self.inner.dispatch(&name, args).await {
            ToolResult::Success { .. } => Ok(()),
            ToolResult::Error { message, .. } => Err(send_error(message)),
        }
    }
}

/// The error-text marker of an MCP tool that answered with `isError`.
const IN_BAND_MARKER: &str = "reported an error:";
/// The error-text prefix of a dispatch to a tool that is not registered.
const NOT_REGISTERED: &str = "no tool registered with name";

/// Classify a `compose_email` error result.
///
/// What: the texts trusty-code's MCP bridge and `ToolRegistry::dispatch`
/// produce. An in-band tool error or an unregistered tool is
/// [`MailError::Rejected`] (the service refused, or was never called); any
/// other text (a failed call, a timeout) is [`MailError::Transport`], the
/// cautious reading.
/// Test: `super::tests::mail_tests::an_in_band_tool_error_is_not_sent_and_a_transport_error_may_be`.
fn send_error(message: String) -> MailError {
    if message.contains(IN_BAND_MARKER) || message.starts_with(NOT_REGISTERED) {
        MailError::Rejected(message)
    } else {
        MailError::Transport(message)
    }
}

/// Drafts an email, and sends it once the owner said yes to that exact draft.
/// Test: `super::tests::mail_tests::an_approved_draft_is_sent_once_on_the_bound_account`.
pub struct SendEmailTool {
    home: AssistantHome,
    binding: Option<Arc<dyn AccountBinding + Send + Sync>>,
    sender: Arc<dyn MailSender>,
}

impl SendEmailTool {
    /// A tool for `home`; `binding` `None` makes every call fail closed.
    pub fn new(
        home: AssistantHome,
        binding: Option<Arc<dyn AccountBinding + Send + Sync>>,
        sender: Arc<dyn MailSender>,
    ) -> Self {
        Self {
            home,
            binding,
            sender,
        }
    }

    /// The tool call: a proposal without `approval_id`, a send with one.
    async fn run(&self, args: &Value) -> Result<Value, String> {
        let draft = Draft::from_args(args).map_err(|e| format!("{e}; nothing was sent"))?;
        let binding = self
            .binding
            .as_deref()
            .ok_or_else(|| format!("{NO_BINDING}; nothing was sent"))?;
        let instance = self.home.id().as_str().to_string();
        // Never an account from `args`.
        let account = forced_account(binding, &instance, MAIL_PROVIDER)
            .map_err(|e| format!("{e}; nothing was sent"))?;
        let ctx = ApprovalCtx {
            home: self.home.path().to_path_buf(),
            instance,
            // #12453: read on this task; a `spawn_blocking` task cannot see it.
            turn: super::approval::AskTurn::current_or(ask_thread_id(self.home.id())),
            account,
        };
        let payload = draft.payload();
        let approval_id = args
            .get("approval_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let Some(id) = approval_id else {
            let pending =
                tokio::task::spawn_blocking(move || propose(&ctx, SEND_MAIL_KIND, &payload))
                    .await
                    .map_err(|e| format!("the draft could not be recorded: {e}; nothing was sent"))?
                    .map_err(|e| format!("{e}; nothing was sent"))?;
            return Ok(json!({
                "status": "draft_awaiting_approval",
                "approval_id": pending.id,
                "draft": pending.display,
                "next_step": format!(
                    "To send it, reply `yes` (or `yes {}`) as your next message in this chat.",
                    pending.id
                ),
                "note": "Nothing was sent. Show the user this draft exactly, its approval_id and \
                         the next step. When the owner's next message is that yes, call \
                         send_email again with the same to, cc, subject and body and this \
                         approval_id.",
            }));
        };
        let check_id = id.clone();
        let approved = tokio::task::spawn_blocking(move || {
            permission(&ctx, SEND_MAIL_KIND, &check_id, &payload)
        })
        .await
        .map_err(|e| format!("the approval could not be checked: {e}; nothing was sent"))?
        .map_err(|refused| format!("{refused}; nothing was sent"))?;
        // #12453: the approval is used now; a failed send needs a new draft.
        self.sender
            .send(&approved.account, &draft)
            .await
            .map_err(|e| match e {
                MailError::Transport(_) => format!(
                    "{e}. Approval `{id}` is used up. The mail may or may not have been \
                     sent; check the Sent folder before drafting again"
                ),
                _ => format!(
                    "{e}. The mail was not sent. Approval `{id}` is used up; draft it again \
                     to send it"
                ),
            })?;
        Ok(json!({
            "status": "sent",
            "approval_id": id,
            "account": approved.account,
            "to": draft.to,
            "cc": draft.cc,
            "subject": draft.subject,
        }))
    }
}

#[async_trait]
impl ToolExecutor for SendEmailTool {
    fn name(&self) -> &str {
        SEND_EMAIL_TOOL_NAME
    }

    fn schema(&self) -> Value {
        let list =
            |what: &str| json!({"type": "array", "items": {"type": "string"}, "description": what});
        json!({
            "type": "function",
            "function": {
                "name": SEND_EMAIL_TOOL_NAME,
                "description": "Draft an email from this assistant's bound account. Without \
                                approval_id this only records the draft and returns it with an \
                                approval_id; nothing is sent. Show the draft to the user. The \
                                owner approves it by replying `yes` (or `yes <approval_id>`) as \
                                the next message in this chat; on that turn call again with the \
                                same to, cc, subject and body plus approval_id to send it once.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "to": list("Recipient addresses."),
                        "cc": list("Optional copy addresses."),
                        "subject": { "type": "string" },
                        "body": { "type": "string", "description": "Plain-text body." },
                        "approval_id": {
                            "type": "string",
                            "description": "The id the owner said yes to; omit to draft."
                        }
                    },
                    "required": ["to", "subject", "body"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        match self.run(&args).await {
            Ok(result) => ToolResult::ok(result.to_string()),
            Err(reason) => ToolResult::err(format!("{SEND_EMAIL_TOOL_NAME}: {reason}")),
        }
    }
}
