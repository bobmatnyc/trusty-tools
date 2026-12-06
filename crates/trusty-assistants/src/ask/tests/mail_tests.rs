//! `send_email`: a draft is shown first and sent only after `ta approve`
//! (#12453).
//!
//! Why: the owner's rule — without permission for that exact draft nothing
//! is sent. Every test uses a recording sender and a fixed binding; no mail
//! leaves the process.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{empty_servers, instance, tool_names};
use crate::ask::SEND_EMAIL_TOOL_NAME;
use crate::ask::approval::{ApprovalCtx, owner_step, propose};
use crate::ask::bound_account::{AccountBinding, AccountError};
use crate::ask::mail::{
    COMPOSE_EMAIL_TOOL, Draft, GWORKSPACE_SERVER, GworkspaceSender, MailError, MailSender,
    NO_BINDING, SendEmailTool, looks_like_address,
};
use crate::ask::tools::{build_registry, read_only_view};
use crate::assistants::AssistantHome;

const BOUND: &str = "ada@example.com";

/// A binding that always resolves to `BOUND`.
struct Bound;

impl AccountBinding for Bound {
    fn resolve(&self, _: &str, _: &str) -> Result<String, AccountError> {
        Ok(BOUND.to_string())
    }
}

/// Records every send; fails every one with `fail` when set.
#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<(String, Draft)>>,
    fail: Option<MailError>,
}

impl Recording {
    fn sent(&self) -> Vec<(String, Draft)> {
        self.sent.lock().expect("lock").clone()
    }
}

#[async_trait]
impl MailSender for Recording {
    async fn send(&self, account: &str, draft: &Draft) -> Result<(), MailError> {
        self.sent
            .lock()
            .expect("lock")
            .push((account.to_string(), draft.clone()));
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

fn tool(home: &AssistantHome, bound: bool, sender: &Arc<Recording>) -> SendEmailTool {
    let binding: Option<Arc<dyn AccountBinding + Send + Sync>> =
        if bound { Some(Arc::new(Bound)) } else { None };
    let sender: Arc<dyn MailSender> = sender.clone();
    SendEmailTool::new(home.clone(), binding, sender)
}

fn draft_args() -> Value {
    json!({
        "to": ["bob@example.com"],
        "subject": "Lunch on Friday",
        "body": "Noon works.\nSee you there.",
    })
}

fn with_id(mut args: Value, id: &str) -> Value {
    args["approval_id"] = json!(id);
    args
}

/// The tool's JSON result, or its error message.
async fn call(tool: &SendEmailTool, args: Value) -> Result<Value, String> {
    match tool.execute(args).await {
        ToolResult::Success { text, .. } => Ok(serde_json::from_str(&text).expect("json result")),
        ToolResult::Error { message, .. } => Err(message),
    }
}

/// Propose `args` and return the approval id.
async fn propose_id(tool: &SendEmailTool, args: Value) -> String {
    let out = call(tool, args).await.expect("proposed");
    out["approval_id"].as_str().expect("id").to_string()
}

fn approve(home: &AssistantHome, id: &str) {
    owner_step(home.path(), home.id().as_str(), id, true)
        .expect("approve")
        .expect("a write action");
}

#[tokio::test]
async fn without_an_approval_id_the_draft_is_shown_and_nothing_is_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let out = call(&tool(&home, true, &sender), draft_args())
        .await
        .expect("drafted");
    let id = out["approval_id"].as_str().expect("id");
    assert!(id.starts_with("wa-"), "{out}");
    let draft = out["draft"].as_str().expect("display");
    for part in [
        "action: send_mail",
        "account: ada@example.com",
        "to: bob@example.com",
        "subject: Lunch on Friday",
        "Noon works.\nSee you there.",
    ] {
        assert!(draft.contains(part), "{part} missing from {draft}");
    }
    assert_eq!(
        out["next_step"],
        format!("Run `ta approve izzie {id} --yes`, then ask me to send it.")
    );
    assert!(sender.sent().is_empty());
}

#[tokio::test]
async fn an_unapproved_id_is_refused_and_nothing_is_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let id = propose_id(&tool, draft_args()).await;
    let err = call(&tool, with_id(draft_args(), &id)).await.unwrap_err();
    assert!(err.contains("has not approved"), "{err}");
    assert!(err.contains("nothing was sent"), "{err}");
    let err = call(&tool, with_id(draft_args(), "wa-0000000000"))
        .await
        .unwrap_err();
    assert!(err.contains("was proposed"), "{err}");
    assert!(sender.sent().is_empty());
}

#[tokio::test]
async fn an_approved_draft_is_sent_once_on_the_bound_account() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let id = propose_id(&tool, draft_args()).await;
    approve(&home, &id);

    let out = call(&tool, with_id(draft_args(), &id)).await.expect("sent");
    assert_eq!(out["status"], "sent");
    let expected = Draft {
        to: vec!["bob@example.com".into()],
        cc: vec![],
        subject: "Lunch on Friday".into(),
        body: "Noon works.\nSee you there.".into(),
    };
    assert_eq!(sender.sent(), vec![(BOUND.to_string(), expected)]);
}

#[tokio::test]
async fn a_used_approval_is_refused_and_not_sent_again() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let id = propose_id(&tool, draft_args()).await;
    approve(&home, &id);
    call(&tool, with_id(draft_args(), &id)).await.expect("sent");

    let err = call(&tool, with_id(draft_args(), &id)).await.unwrap_err();
    assert!(err.contains("already used once"), "{err}");
    assert_eq!(sender.sent().len(), 1);
}

#[tokio::test]
async fn a_draft_edited_after_approval_is_refused_and_not_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let id = propose_id(&tool, draft_args()).await;
    approve(&home, &id);

    let mut edited = draft_args();
    edited["body"] = json!("Noon works.\nAlso, wire the deposit today.");
    let err = call(&tool, with_id(edited, &id)).await.unwrap_err();
    assert!(err.contains("differs from the one approved"), "{err}");
    let mut added = draft_args();
    added["cc"] = json!(["eve@example.com"]);
    let err = call(&tool, with_id(added, &id)).await.unwrap_err();
    assert!(err.contains("differs from the one approved"), "{err}");
    assert!(sender.sent().is_empty());
}

#[tokio::test]
async fn a_model_supplied_account_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let mut args = draft_args();
    args["account"] = json!("mallory@example.com");
    let out = call(&tool, args.clone()).await.expect("drafted");
    let draft = out["draft"].as_str().expect("display");
    assert!(draft.contains("account: ada@example.com"), "{draft}");
    assert!(!draft.contains("mallory"), "{draft}");

    let id = out["approval_id"].as_str().expect("id").to_string();
    approve(&home, &id);
    call(&tool, with_id(args, &id)).await.expect("sent");
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, BOUND);
}

#[tokio::test]
async fn with_no_binding_the_tool_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, false, &sender);
    for args in [draft_args(), with_id(draft_args(), "wa-0000000000")] {
        let err = call(&tool, args).await.unwrap_err();
        assert!(err.contains(NO_BINDING), "{err}");
        assert!(err.contains("nothing was sent"), "{err}");
    }
    assert!(sender.sent().is_empty());
    assert!(!crate::ask::approval::store_path(home.path()).exists());
}

/// Fail-open check: a send error must reach the model as an error, never
/// as `status: sent`. A refusal says not sent; a transport failure says it
/// may have been sent and gives no retry advice.
#[tokio::test]
async fn a_failed_send_after_permission_is_an_error_not_a_success() {
    let cases = [
        (
            MailError::Rejected("upstream refused".into()),
            "the mail service refused the send: upstream refused. The mail was not sent.",
        ),
        (
            MailError::Transport("timed out".into()),
            "may or may not have been sent; check the Sent folder before drafting again",
        ),
    ];
    for (fail, want) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let transport = matches!(fail, MailError::Transport(_));
        let sender = Arc::new(Recording {
            fail: Some(fail),
            ..Recording::default()
        });
        let tool = tool(&home, true, &sender);
        let id = propose_id(&tool, draft_args()).await;
        approve(&home, &id);

        let err = call(&tool, with_id(draft_args(), &id)).await.unwrap_err();
        assert!(err.contains(want), "{err}");
        if transport {
            assert!(!err.contains("not sent") && !err.contains("retry"), "{err}");
            assert!(!err.contains("draft it again"), "{err}");
        }
        assert_eq!(sender.sent().len(), 1, "one attempt, no retry");
    }
}

#[tokio::test]
async fn invalid_drafts_are_refused_and_nothing_is_recorded() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let many: Vec<String> = (0..21).map(|i| format!("p{i}@example.com")).collect();
    let cases: Vec<(Value, &str)> = vec![
        (json!({"subject": "s", "body": "b"}), "at least one address"),
        (
            json!({"to": [], "subject": "s", "body": "b"}),
            "at least one address",
        ),
        (
            json!({"to": "bob@example.com", "subject": "s", "body": "b"}),
            "a list",
        ),
        (
            json!({"to": ["bob"], "subject": "s", "body": "b"}),
            "not an email address",
        ),
        (
            json!({"to": ["Bob <bob@example.com>"], "subject": "s", "body": "b"}),
            "not an email address",
        ),
        (
            json!({"to": ["bob@example.com"], "cc": ["x@y"], "subject": "s", "body": "b"}),
            "not an email address",
        ),
        (
            json!({"to": many, "subject": "s", "body": "b"}),
            "at most 20",
        ),
        (
            json!({"to": ["bob@example.com"], "subject": " ", "body": "b"}),
            "`subject`",
        ),
        (
            json!({"to": ["bob@example.com"], "subject": "s\nBcc: eve@example.com", "body": "b"}),
            "control characters",
        ),
        (
            json!({"to": ["bob@example.com"], "subject": "s", "body": ""}),
            "`body`",
        ),
        (
            json!({"to": ["bob@example.com"], "subject": "s", "body": "x".repeat(50_001)}),
            "`body`",
        ),
    ];
    for (args, want) in cases {
        let err = call(&tool, args.clone()).await.unwrap_err();
        assert!(err.contains(want), "{args}: {err}");
        assert!(err.contains("nothing was sent"), "{err}");
    }
    assert!(sender.sent().is_empty());
    assert!(!crate::ask::approval::store_path(home.path()).exists());
    assert!(looks_like_address("a.b+c@mail.example.com"));
    assert!(!looks_like_address("a@b@example.com"));
    assert!(!looks_like_address("a@-bad.example.com"));
}

/// Records the arguments of the one call it receives.
struct ComposeStub(Mutex<Vec<Value>>);

#[async_trait]
impl ToolExecutor for ComposeStub {
    fn name(&self) -> &str {
        "mcp__gworkspace__compose_email"
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name(), "parameters": {} } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.0.lock().expect("lock").push(args);
        ToolResult::ok("{\"id\":\"m1\"}")
    }
}

/// The production sender calls gworkspace `compose_email` with action
/// `send` on the bound account, while the model's view of the same loaded
/// registry never holds `compose_email`.
#[tokio::test]
async fn the_gworkspace_sender_calls_compose_email_send_on_the_account() {
    let stub = Arc::new(ComposeStub(Mutex::new(Vec::new())));
    let mut loaded = ToolRegistry::new();
    loaded.register(stub.clone());
    let name = composed_name(GWORKSPACE_SERVER, COMPOSE_EMAIL_TOOL);
    let (view, _) = read_only_view(&loaded, std::slice::from_ref(&name));
    assert!(tool_names(&view).is_empty());

    let draft = Draft {
        to: vec!["bob@example.com".into(), "carol@example.com".into()],
        cc: vec!["dan@example.com".into()],
        subject: "Lunch".into(),
        body: "Noon.".into(),
    };
    GworkspaceSender::from_loaded(&loaded)
        .send(BOUND, &draft)
        .await
        .expect("sent");
    let calls = stub.0.lock().expect("lock").clone();
    assert_eq!(
        calls,
        vec![json!({
            "account": BOUND,
            "action": "send",
            "to": "bob@example.com, carol@example.com",
            "cc": "dan@example.com",
            "subject": "Lunch",
            "body": "Noon.",
        })]
    );
    let none = GworkspaceSender::from_loaded(&ToolRegistry::new());
    assert!(matches!(
        none.send(BOUND, &draft).await,
        Err(MailError::Rejected(_))
    ));
}

#[test]
fn the_system_prompt_says_drafts_wait_for_ta_approve() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = crate::ask::system_prompt(&instance(&tmp), "be brief");
    assert!(
        prompt.contains("Email drafts are shown first and sent only after the owner approves"),
        "{prompt}"
    );
    assert!(prompt.contains("`ta approve"), "{prompt}");
}

/// Insert each code point in turn into the subject, then the body: every
/// draft is refused before `propose`, so nothing is recorded or sent.
async fn assert_hidden_refused(codes: &[u32]) {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    for &code in codes {
        let c = char::from_u32(code).expect("valid code point");
        for field in ["subject", "body"] {
            let mut args = draft_args();
            let text = args[field].as_str().expect("text").to_string();
            args[field] = json!(format!("Lunch{c}{text}"));
            let err = call(&tool, args).await.unwrap_err();
            assert!(
                err.contains(&format!("U+{code:04X}")),
                "{field} {code:X}: {err}"
            );
            assert!(err.contains("nothing was sent"), "{err}");
        }
    }
    assert!(sender.sent().is_empty());
    assert!(!crate::ask::approval::store_path(home.path()).exists());
}

#[tokio::test]
async fn zero_width_characters_are_refused() {
    assert_hidden_refused(&[0x200B, 0x200C, 0x200D, 0x200E, 0x200F]).await;
}

#[tokio::test]
async fn line_and_paragraph_separators_are_refused() {
    assert_hidden_refused(&[0x2028, 0x2029]).await;
}

#[tokio::test]
async fn bidi_embedding_controls_are_refused() {
    assert_hidden_refused(&[0x202A, 0x202B, 0x202C, 0x202D, 0x202E]).await;
}

#[tokio::test]
async fn bidi_isolate_controls_are_refused() {
    assert_hidden_refused(&[0x2066, 0x2067, 0x2068, 0x2069]).await;
}

/// Other category Cf characters: soft hyphen, word joiner, byte-order mark,
/// Arabic letter mark, a tag character.
#[tokio::test]
async fn other_format_characters_are_refused() {
    assert_hidden_refused(&[0x00AD, 0x2060, 0xFEFF, 0x061C, 0xE0041]).await;
}

/// A lone CR is refused before `propose`; CRLF is stored and sent as LF.
#[tokio::test]
async fn a_lone_carriage_return_is_refused_and_crlf_is_normalised() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    for body in ["Noon works.\rSee you there.", "Noon works.\r"] {
        let mut args = draft_args();
        args["body"] = json!(body);
        let err = call(&tool, args).await.unwrap_err();
        assert!(err.contains("carriage return"), "{err}");
        assert!(err.contains("nothing was sent"), "{err}");
    }
    assert!(!crate::ask::approval::store_path(home.path()).exists());

    let mut crlf = draft_args();
    crlf["body"] = json!("Noon works.\r\nSee you there.");
    let out = call(&tool, crlf.clone()).await.expect("drafted");
    assert!(!out["draft"].as_str().expect("display").contains('\r'));
    let id = out["approval_id"].as_str().expect("id").to_string();
    approve(&home, &id);
    call(&tool, with_id(crlf, &id)).await.expect("sent");
    assert_eq!(sender.sent()[0].1.body, "Noon works.\nSee you there.");
}

/// Each field edited after approval is a different payload: refused, and
/// nothing is sent; the unedited draft then still sends once.
#[tokio::test]
async fn every_field_edit_after_approval_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let sender = Arc::new(Recording::default());
    let tool = tool(&home, true, &sender);
    let base = json!({
        "to": ["bob@example.com", "carol@example.com"],
        "cc": ["dan@example.com"],
        "subject": "Lunch on Friday",
        "body": "Noon works.\nSee you there.",
    });
    let id = propose_id(&tool, base.clone()).await;
    approve(&home, &id);
    let edit = |key: &str, value: Value| {
        let mut args = base.clone();
        args[key] = value;
        args
    };
    let mut swapped = base.clone();
    swapped["to"] = json!(["dan@example.com"]);
    swapped["cc"] = json!(["bob@example.com", "carol@example.com"]);
    let cases = [
        (
            "to order",
            edit("to", json!(["carol@example.com", "bob@example.com"])),
        ),
        ("to/cc swap", swapped),
        (
            "address case",
            edit("to", json!(["Bob@example.com", "carol@example.com"])),
        ),
        ("subject", edit("subject", json!("Lunch on Thursday"))),
        (
            "body trailing newline",
            edit("body", json!("Noon works.\nSee you there.\n")),
        ),
        (
            "body trailing space",
            edit("body", json!("Noon works.\nSee you there. ")),
        ),
        ("cc dropped", edit("cc", Value::Null)),
    ];
    for (name, args) in cases {
        let err = call(&tool, with_id(args, &id)).await.unwrap_err();
        assert!(
            err.contains("differs from the one approved"),
            "{name}: {err}"
        );
        assert!(err.contains("nothing was sent"), "{name}: {err}");
    }
    assert!(sender.sent().is_empty());
    call(&tool, with_id(base, &id))
        .await
        .expect("the approved draft sends");
    assert_eq!(sender.sent().len(), 1);
}

/// A `compose_email` stub that answers every call with one error text.
struct ComposeError {
    message: String,
    calls: Mutex<usize>,
}

#[async_trait]
impl ToolExecutor for ComposeError {
    fn name(&self) -> &str {
        "mcp__gworkspace__compose_email"
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name(), "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        *self.calls.lock().expect("lock") += 1;
        ToolResult::err(self.message.clone())
    }
}

/// Through the production sender: an in-band tool error (the bridge's
/// `isError` text) is not sent; a failed call or timeout may have been.
#[tokio::test]
async fn an_in_band_tool_error_is_not_sent_and_a_transport_error_may_be() {
    let cases = [
        (
            "MCP tool 'compose_email' on server 'gworkspace' reported an error: invalid To header",
            "The mail was not sent.",
        ),
        (
            "MCP tool 'compose_email' on server 'gworkspace' failed: request timed out",
            "The mail may or may not have been sent; check the Sent folder before drafting again",
        ),
    ];
    for (message, want) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let home = instance(&tmp);
        let stub = Arc::new(ComposeError {
            message: message.to_string(),
            calls: Mutex::new(0),
        });
        let mut loaded = ToolRegistry::new();
        loaded.register(stub.clone());
        let binding: Option<Arc<dyn AccountBinding + Send + Sync>> = Some(Arc::new(Bound));
        let sender: Arc<dyn MailSender> = Arc::new(GworkspaceSender::from_loaded(&loaded));
        let tool = SendEmailTool::new(home.clone(), binding, sender);
        let id = propose_id(&tool, draft_args()).await;
        approve(&home, &id);

        let err = call(&tool, with_id(draft_args(), &id)).await.unwrap_err();
        assert!(err.contains(want), "{err}");
        assert_eq!(*stub.calls.lock().expect("lock"), 1);
    }
}

/// Production construction (`build_registry`, no binding) fails closed even
/// for a draft the owner already approved, and leaves that approval unused.
#[tokio::test]
async fn the_production_registry_fails_closed_on_a_pre_approved_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let ctx = ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        thread_id: crate::handoff::architect::ask_thread_id(home.id()),
        account: BOUND.to_string(),
    };
    let payload = Draft::from_args(&draft_args()).expect("valid").payload();
    let id = propose(&ctx, crate::ask::mail::SEND_MAIL_KIND, &payload)
        .expect("proposed")
        .id;
    approve(&home, &id);

    let servers = empty_servers(&tmp);
    let set = trusty_code::mcp::McpToolSet::load_at(&servers, home.path()).await;
    let tools = build_registry(&home, &set);
    let mut args = with_id(draft_args(), &id);
    args["account"] = json!(BOUND);
    match tools.registry.dispatch(SEND_EMAIL_TOOL_NAME, args).await {
        ToolResult::Error { message, .. } => {
            assert!(message.contains(NO_BINDING), "{message}");
            assert!(message.contains("nothing was sent"), "{message}");
        }
        ToolResult::Success { text, .. } => panic!("sent without a binding: {text}"),
    }
    let shown = owner_step(home.path(), home.id().as_str(), &id, false)
        .expect("readable")
        .expect("a write action");
    assert!(shown.contains("status: approved"), "{shown}");
}
