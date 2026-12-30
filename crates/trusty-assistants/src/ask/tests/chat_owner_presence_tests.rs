//! An owner chat turn and the write-approval gate (#12975 PR 2b, slice A).
//!
//! Why: the console's verified owner asks as `chat` plus `owner_channel`,
//! which the daemon runs as `AskOrigin::ChatOwner`. Its yes grants one
//! pending action only after a presence answer at this Mac, with a proof
//! bound to that action, used once and checked again under the store lock.
//! #13600: a memory change alone needs only the typed yes.
//! What: gate tests over the real `propose` and `permission`, with
//! [`FakeTouchId`] installed for the test's own instance home through the
//! presence seam; no test reaches a prompt, the Keychain or the clock.
//! Test: this module IS the test surface.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::presence_local::{Authenticator, PresenceOutcome};

use super::decline_reply_tests::{ask_from, proposed, stored};
use super::live_state_tests::as_window_sends;
use super::{Scripted, instance, text};
use crate::ask::approval::presence::test_seam::{self, Installed};
use crate::ask::approval::presence::{ActionFacts, ActionPresence, binding};
use crate::ask::approval::{
    ApprovalCtx, AskTurn, Refused, payload_hash, pending_in_turn, permission, propose, store_path,
};
use crate::ask::bound_account::{AccountBinding, AccountError};
use crate::ask::mail::{Draft, MailError, MailSender, SendEmailTool};
use crate::ask::memory_change::CHANGE_KIND;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::threads::thread_id;
use crate::ask::tools::approved_write::store::ActionState;
use crate::ask::tools::approved_write::{ACTION_AUDIENCE, ActionRunner, LiveRunner, StoredAction};
use crate::ask::{AskOrigin, Origin, SAVE_MARKDOWN_TOOL_NAME, ThreadRef, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;
use crate::assistants::home::STORES_DIR;
use crate::handoff::approval_gate::{GateError, KeySource, PresenceGate};
use crate::handoff::architect::{self, ask_thread_id};
use crate::handoff::proof::{
    self, ApprovalProof, Binding, PROOF_LIFETIME_SECS, ProofKey, UrandomNonces, VerifyError,
};

const MAIL: &str = "send_mail";
const DRAFT_ASK: &str = "Email foo about lunch";
const ACCOUNT: &str = "ada@example.com";
/// The key of the owner thread file the tests write.
const KEY: &str = "k1";
/// The HMAC key every fake seals with.
const FAKE_KEY: [u8; 32] = [9; 32];
/// The clock every fake reads, Unix seconds.
const NOW: i64 = 1_800_000_000;

/// A step that runs while the fake prompt is up.
type During = Box<dyn FnOnce() + Send>;

/// A presence check that answers one outcome, records every prompt, and
/// runs an optional step while the prompt is up (#12975).
pub(crate) struct FakeTouchId {
    outcome: PresenceOutcome,
    asked: Mutex<Vec<String>>,
    /// The session runs over SSH.
    ssh: bool,
    /// The Keychain has no approval key.
    no_key: bool,
    /// Unix seconds when the proof is sealed.
    sealed_at: i64,
    /// Unix seconds at the check under the store lock.
    checked_at: i64,
    during: Mutex<Option<During>>,
}

impl FakeTouchId {
    /// A fake answering `outcome` at [`NOW`].
    pub(crate) fn new(outcome: PresenceOutcome) -> Self {
        Self {
            outcome,
            asked: Mutex::new(Vec::new()),
            ssh: false,
            no_key: false,
            sealed_at: NOW,
            checked_at: NOW,
            during: Mutex::new(None),
        }
    }

    /// A fake that grants.
    pub(crate) fn granted() -> Arc<Self> {
        Arc::new(Self::new(PresenceOutcome::Granted))
    }

    /// Run `step` while the prompt is up, before the answer.
    fn during(self, step: impl FnOnce() + Send + 'static) -> Self {
        *self.during.lock().expect("during") = Some(Box::new(step));
        self
    }

    /// Every prompt text the fake was asked with.
    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("asked").clone()
    }
}

impl Authenticator for FakeTouchId {
    fn authenticate(&self, reason: &str) -> PresenceOutcome {
        self.asked.lock().expect("asked").push(reason.to_string());
        let step = self.during.lock().expect("during").take();
        if let Some(step) = step {
            step();
        }
        self.outcome.clone()
    }
}

impl KeySource for FakeTouchId {
    fn load_or_create(&self) -> Result<ProofKey, GateError> {
        if self.no_key {
            return Err(GateError::Key("no approval key exists".into()));
        }
        Ok(ProofKey::from_bytes(FAKE_KEY))
    }
}

impl ActionPresence for FakeTouchId {
    fn seal(
        &self,
        assistant: &str,
        id: &str,
        request: &str,
        binding: Binding<'_>,
    ) -> Result<ApprovalProof, GateError> {
        let ssh = self.ssh;
        let env = move |name: &str| {
            let ssh = ssh && name == "SSH_CONNECTION";
            ssh.then(|| OsString::from("10.0.0.2 51000 10.0.0.1 22"))
        };
        let owner = || -> Result<String, String> { Ok("owner".to_string()) };
        let clock = || self.sealed_at;
        let show = |_: &str| {};
        let gate = PresenceGate {
            presence: self,
            owner: &owner,
            keys: self,
            nonces: &UrandomNonces,
            env: &env,
            clock: &clock,
            show: &show,
        };
        gate.seal(assistant, id, request, binding)
    }

    fn key(&self) -> Result<ProofKey, GateError> {
        Ok(ProofKey::from_bytes(FAKE_KEY))
    }

    fn now(&self) -> i64 {
        self.checked_at
    }
}

/// Use `fake` for every owner chat grant in `home` until the guard drops.
pub(crate) fn install(home: &Path, fake: &Arc<FakeTouchId>) -> Installed {
    test_seam::install(home, fake.clone())
}

fn mail() -> Value {
    json!({"to": "foo@example.com", "subject": "Lunch", "body": "Noon?"})
}

/// The approval context of `home` for `turn`.
fn ctx(home: &AssistantHome, turn: AskTurn) -> ApprovalCtx {
    ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        turn,
        account: ACCOUNT.to_string(),
    }
}

/// An engine turn from `origin` in `home`'s plain thread with window key
/// `key`, whose current message is `text`.
fn turn_in(home: &AssistantHome, key: Option<&str>, origin: AskOrigin, text: &str) -> AskTurn {
    let thread = crate::ask::owner_turns::plain_thread_id(home.id(), key);
    engine_turn(&thread, Some(text)).with_origin(Some(origin))
}

/// An owner chat turn in `home`'s plain thread whose message is `text`.
fn chat_owner(home: &AssistantHome, text: &str) -> ApprovalCtx {
    ctx(home, turn_in(home, None, AskOrigin::ChatOwner, text))
}

/// Log a finished plain-ask turn of `home` from `origin`, as the engine does.
fn log_turn(home: &AssistantHome, key: Option<&str>, origin: AskOrigin, question: &str) {
    let record = TurnRecord::now(question, "ok")
        .with_thread_key(key.map(str::to_string))
        .with_origin(Some(origin));
    TurnLog::for_home(home).append(&record).expect("log a turn");
}

/// Propose [`mail`] in an owner chat turn of `home`'s thread `key`, then log
/// that turn as `chat_owner`; the id.
fn drafted_in(home: &AssistantHome, key: Option<&str>) -> String {
    drafted_as(home, key, MAIL, &mail())
}

/// [`drafted_in`] the instance's own plain thread.
fn drafted(home: &AssistantHome) -> String {
    drafted_in(home, None)
}

/// Every `consumed` line of `home`'s write-approval store.
fn consumed(home: &AssistantHome) -> Vec<Value> {
    let path = store_path(home.path());
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("store line"))
        .filter(|line| line["rec"] == "consumed")
        .collect()
}

/// Whether `result` is a presence refusal of `id` whose reason holds `why`.
fn presence_refused<T>(result: &Result<T, Refused>, id: &str, why: &str) -> bool {
    match result {
        Err(Refused::Presence { id: who, reason }) => who == id && reason.contains(why),
        _ => false,
    }
}

/// A binding that always resolves to [`ACCOUNT`].
struct Bound;

impl AccountBinding for Bound {
    fn resolve(&self, _: &str, _: &str) -> Result<String, AccountError> {
        Ok(ACCOUNT.to_string())
    }
}

/// Records every send.
#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<(String, Draft)>>,
}

#[async_trait]
impl MailSender for Recording {
    async fn send(&self, account: &str, draft: &Draft) -> Result<(), MailError> {
        let sent = (account.to_string(), draft.clone());
        self.sent.lock().expect("sent").push(sent);
        Ok(())
    }
}

/// A `send_email` tool of `home` bound to [`ACCOUNT`], and its sender.
fn mail_tool(home: &AssistantHome) -> (SendEmailTool, Arc<Recording>) {
    let recording = Arc::new(Recording::default());
    let binding: Option<Arc<dyn AccountBinding + Send + Sync>> = Some(Arc::new(Bound));
    let sender: Arc<dyn MailSender> = recording.clone();
    (SendEmailTool::new(home.clone(), binding, sender), recording)
}

fn draft_args() -> Value {
    json!({"to": ["foo@example.com"], "subject": "Lunch", "body": "Noon works."})
}

/// One `send_email` call in an owner chat turn of `home` whose message is
/// `text`: the JSON result, or the error message.
async fn call(tool: &SendEmailTool, home: &AssistantHome, text: &str, args: Value) -> Outcome {
    let turn = turn_in(home, None, AskOrigin::ChatOwner, text);
    match in_turn(turn, tool.execute(args)).await {
        ToolResult::Success { text, .. } => Ok(serde_json::from_str(&text).expect("json")),
        ToolResult::Error { message, .. } => Err(message),
    }
}

/// A tool call's JSON result, or its error message.
type Outcome = Result<Value, String>;

/// Draft the mail in an owner chat turn of `home`, log that turn as the
/// engine does, and return the approval id.
async fn propose_mail(tool: &SendEmailTool, home: &AssistantHome) -> String {
    let draft = call(tool, home, DRAFT_ASK, draft_args()).await;
    let draft = draft.expect("drafted");
    log_turn(home, None, AskOrigin::ChatOwner, DRAFT_ASK);
    draft["approval_id"]
        .as_str()
        .expect("an approval id")
        .to_string()
}

/// [`draft_args`] plus `approval_id`.
fn with_id(id: &str) -> Value {
    let mut args = draft_args();
    args["approval_id"] = json!(id);
    args
}

// #12975: 2b criterion 5, an owner chat yes sends once after Touch ID.
/// A `chat_owner` yes to a pending `send_email` draft prompts once at this
/// Mac, naming the action, and after Granted sends exactly once.
#[tokio::test]
async fn a_chat_owner_yes_with_touch_id_approves_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let (tool, sender) = mail_tool(&home);
    let id = propose_mail(&tool, &home).await;
    assert!(fake.asked().is_empty(), "a proposal shows no prompt");
    let out = call(&tool, &home, "yes", with_id(&id)).await;
    assert_eq!(out.expect("sent")["status"], "sent");
    assert_eq!(sender.sent.lock().expect("sent").len(), 1);
    let asked = fake.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains(&id), "{asked:?}");
    assert_eq!(consumed(&home).len(), 1);
}

/// The prompt for a mail names the action, the recipient and the subject.
#[tokio::test]
async fn the_prompt_names_the_recipients_and_the_subject() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let (tool, _sender) = mail_tool(&home);
    let id = propose_mail(&tool, &home).await;
    let out = call(&tool, &home, "yes", with_id(&id)).await;
    assert_eq!(out.expect("sent")["status"], "sent");
    let line = r#"Send a mail to foo@example.com; subject "Lunch"; text of 11 characters"#;
    let want = format!("approve request `{id}`: {line}");
    assert_eq!(fake.asked(), [want]);
}

/// Draft [`mail`] in a fresh home, change its stored line with `edit`, then
/// say yes: the id, the answer and every prompt.
fn yes_after_edit(
    edit: impl FnOnce(&mut Value),
) -> (
    String,
    Result<crate::ask::approval::Approved, Refused>,
    Vec<String>,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let path = store_path(home.path());
    let raw = std::fs::read_to_string(&path).expect("store");
    let mut line: Value = serde_json::from_str(raw.trim_end()).expect("one line");
    edit(&mut line);
    std::fs::write(&path, format!("{line}\n")).expect("changed");
    let result = permission(&chat_owner(&home, "yes"), MAIL, &id, &mail());
    (id, result, fake.asked())
}

/// The prompt text is read from the stored payload the proof binds: a changed
/// display does not reach it, and a stored payload that is missing or does
/// not match its hash is refused before any prompt, whatever the yes carries.
#[test]
fn the_prompt_text_comes_from_the_stored_action() {
    let (_, result, asked) = yes_after_edit(|line| line["display"] = json!("action: other"));
    assert!(result.is_ok(), "{result:?}");
    assert!(asked[0].contains("foo@example.com"), "{asked:?}");
    assert!(!asked[0].contains("other"), "{asked:?}");

    let (id, result, asked) =
        yes_after_edit(|line| line["payload"]["to"] = json!("eve@example.com"));
    assert!(presence_refused(&result, &id, "do not match"), "{result:?}");
    assert!(asked.is_empty(), "{asked:?}");

    let (id, result, asked) = yes_after_edit(|line| {
        line.as_object_mut().expect("a line").remove("payload");
    });
    assert!(presence_refused(&result, &id, "no facts"), "{result:?}");
    assert!(asked.is_empty(), "{asked:?}");
}

// #12975: 2b criterion 6, a declined prompt sends nothing.
/// A `chat_owner` yes whose prompt is declined sends nothing and leaves the
/// action unconsumed.
#[tokio::test]
async fn a_declined_presence_sends_nothing_and_consumes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = Arc::new(FakeTouchId::new(PresenceOutcome::Declined(
        "cancelled".into(),
    )));
    let _installed = install(home.path(), &fake);
    let (tool, sender) = mail_tool(&home);
    let id = propose_mail(&tool, &home).await;
    let out = call(&tool, &home, "yes", with_id(&id)).await;
    let refused = out.expect_err("refused");
    assert!(refused.contains("not approved at this Mac"), "{refused}");
    assert!(sender.sent.lock().expect("sent").is_empty());
    assert!(consumed(&home).is_empty());
    assert_eq!(fake.asked().len(), 1);
}

// #14561: a web decline is no logged turn, so it closes no draft.
/// With a mail draft open, `no k-1` as the chat window sends it declines the
/// handoff k-1, sends nothing and leaves the draft open. The window's later
/// `yes` sends the draft, only after a presence answer at this Mac.
#[tokio::test]
async fn a_web_decline_leaves_an_open_mail_draft_for_a_later_yes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = Arc::new(FakeTouchId::new(PresenceOutcome::Declined(
        "cancelled".into(),
    )));
    let refusing = install(home.path(), &fake);
    let (tool, sender) = mail_tool(&home);
    let sent = || sender.sent.lock().expect("sent").len();
    // The draft a yes as the thread's next owner turn would grant.
    let open = || {
        let turn = engine_turn(&ask_thread_id(home.id()), None);
        pending_in_turn(home.path(), home.id().as_str(), &turn)
            .expect("read the store")
            .map(|action| action.id)
    };
    proposed(&home, "k-1").await;
    let id = propose_mail(&tool, &home).await;
    assert_eq!(open(), Some(id.clone()));

    // The decline: a whole ask, which reaches no model.
    let no = as_window_sends("no k-1");
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    let owner = Some(AskOrigin::ChatOwner);
    let answer = ask_from(&home, &tmp, llm.clone(), owner, &no).await;
    let answer = answer.expect("a decline reply");
    assert!(llm.requests().is_empty(), "a decline reached the model");
    assert!(answer.contains("`k-1` is declined"), "{answer}");
    assert!(stored(&home, "k-1").await.declined_at.is_some());
    assert_eq!(open(), Some(id.clone()), "the decline closed the draft");
    assert_eq!(sent(), 0);

    // The decline's own words are no yes for the draft.
    let refused = call(&tool, &home, &no, with_id(&id)).await;
    let refused = refused.expect_err("sent without a yes");
    assert!(refused.contains("not a single yes"), "{refused}");
    assert!(fake.asked().is_empty(), "a prompt without a yes");
    assert_eq!(sent(), 0);

    // The yes alone does not send: the presence check must grant too.
    let yes = as_window_sends("yes");
    let refused = call(&tool, &home, &yes, with_id(&id)).await;
    let refused = refused.expect_err("sent without presence");
    assert!(refused.contains("not approved at this Mac"), "{refused}");
    assert_eq!(fake.asked().len(), 1);
    assert_eq!(sent(), 0);
    assert!(consumed(&home).is_empty());

    drop(refusing);
    let fake = FakeTouchId::granted();
    let _granting = install(home.path(), &fake);
    let out = call(&tool, &home, &yes, with_id(&id)).await;
    assert_eq!(out.expect("sent")["status"], "sent");
    assert_eq!(sent(), 1);
    let asked = fake.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains(&id), "{asked:?}");
    assert_eq!(consumed(&home).len(), 1);
}

/// A `chat_owner` yes in a fresh home with `fake` installed is a presence
/// refusal whose reason holds `why`, and consumes nothing.
fn assert_refused(case: &str, fake: FakeTouchId, why: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = Arc::new(fake);
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let result = permission(&chat_owner(&home, "yes"), MAIL, &id, &mail());
    assert!(presence_refused(&result, &id, why), "{case}: {result:?}");
    assert!(consumed(&home).is_empty(), "{case}");
}

// #12975: 2b criterion 6, the table of every outcome but Granted.
/// Declined, timed out, Unavailable, an SSH session and a missing key each
/// refuse with the gate's reason and consume nothing.
#[test]
fn every_failed_presence_outcome_refuses_and_consumes_nothing() {
    let declined = |why: &str| FakeTouchId::new(PresenceOutcome::Declined(why.to_string()));
    assert_refused("declined", declined("cancelled"), "declined");
    assert_refused("timed out", declined("the prompt timed out"), "timed out");
    let unavailable = FakeTouchId::new(PresenceOutcome::Unavailable("no GUI session".into()));
    assert_refused("unavailable", unavailable, "unavailable");
    let ssh = FakeTouchId {
        ssh: true,
        ..FakeTouchId::new(PresenceOutcome::Granted)
    };
    assert_refused("ssh", ssh, "SSH");
    let no_key = FakeTouchId {
        no_key: true,
        ..FakeTouchId::new(PresenceOutcome::Granted)
    };
    assert_refused("missing key", no_key, "no approval key");
}

/// A presence that fails the test when a grant uses it (#13600).
pub(super) struct NeverAsked;

impl ActionPresence for NeverAsked {
    fn seal(&self, _: &str, id: &str, _: &str, _: Binding<'_>) -> Result<ApprovalProof, GateError> {
        panic!("presence was asked for `{id}`")
    }

    fn key(&self) -> Result<ProofKey, GateError> {
        panic!("the presence key was read")
    }

    fn now(&self) -> i64 {
        panic!("the presence clock was read")
    }
}

/// The payload of a memory change.
fn change() -> Value {
    json!({"forget": [{"id": "d-1", "text": "The gate code is 7781"}]})
}

/// Propose `payload` as an action of `kind` in an owner chat turn of `home`'s
/// thread `key`, then log that turn; the id.
fn drafted_as(home: &AssistantHome, key: Option<&str>, kind: &str, payload: &Value) -> String {
    let draft = ctx(home, turn_in(home, key, AskOrigin::ChatOwner, DRAFT_ASK));
    let id = propose(&draft, kind, payload).expect("proposed").id;
    log_turn(home, key, AskOrigin::ChatOwner, DRAFT_ASK);
    id
}

/// Why: #13600 — the owner's typed yes in the console is enough for a memory
/// change. It grants once, presence is never used, and the stored grant holds
/// no proof.
#[test]
fn a_chat_owner_yes_to_a_memory_change_grants_once_with_no_prompt() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let _installed = test_seam::install(home.path(), Arc::new(NeverAsked));
    let id = drafted_as(&home, None, CHANGE_KIND, &change());
    let yes = chat_owner(&home, "yes");
    let granted = permission(&yes, CHANGE_KIND, &id, &change());
    assert_eq!(granted.map(|ok| ok.id), Ok(id.clone()));
    let lines = consumed(&home);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].get("proof").is_none(), "{lines:?}");

    let again = permission(&yes, CHANGE_KIND, &id, &change());
    assert_eq!(again, Err(Refused::Consumed { id }));
    assert_eq!(consumed(&home).len(), 1);
}

/// Why: #13600 — only the stored kind of a memory change needs no presence. A
/// mail, an unknown kind and a kind that only looks alike are refused when the
/// prompt is declined, and calling one a memory change grants nothing.
#[test]
fn every_kind_but_a_memory_change_needs_presence() {
    let unknown = ["a_new_kind", "memory_changes", "Memory_Change"];
    for kind in [MAIL].into_iter().chain(unknown) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let declined = PresenceOutcome::Declined("cancelled".into());
        let fake = Arc::new(FakeTouchId::new(declined));
        let _installed = install(home.path(), &fake);
        // A mail needs a mail's facts, or it is refused before the prompt.
        let payload = if kind == MAIL { mail() } else { change() };
        let id = drafted_as(&home, None, kind, &payload);
        let yes = chat_owner(&home, "yes");
        let renamed = permission(&yes, CHANGE_KIND, &id, &payload);
        assert_eq!(renamed, Err(Refused::KindMismatch { id: id.clone() }));
        assert!(fake.asked().is_empty(), "{kind}");
        let result = permission(&yes, kind, &id, &payload);
        assert!(
            presence_refused(&result, &id, "declined"),
            "{kind}: {result:?}"
        );
        assert_eq!(fake.asked().len(), 1, "{kind}");
        assert!(consumed(&home).is_empty(), "{kind}");
    }
}

/// Why: #13600 — a memory change skips the presence step alone: a yes from a
/// console user who is not the verified owner, from MCP, a plan or an event
/// still grants nothing.
#[test]
fn a_yes_off_the_owner_channel_never_grants_a_memory_change() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = drafted_as(&home, None, CHANGE_KIND, &change());
    for origin in [
        AskOrigin::Chat,
        AskOrigin::Mcp,
        AskOrigin::Plan,
        AskOrigin::Event,
    ] {
        let turn = crate::ask::turn_for(home.id(), None, None, "yes", Some(origin));
        let result = permission(&ctx(&home, turn), CHANGE_KIND, &id, &change());
        let refused = Err(Refused::NotOwnerChannel { id: id.clone() });
        assert_eq!(result, refused, "{origin:?}");
    }
    assert!(consumed(&home).is_empty());
}

// #12975: 2b criterion 7, the proof binds one action.
/// The `consumed` line of an owner chat grant holds a proof for audience
/// `assistant-action`, keyed by the action id and sealed for the instance.
/// It verifies against the stored proposal and fails for another id,
/// payload, thread or account.
#[test]
fn the_proof_binds_one_action_and_fails_for_any_other() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let granted = permission(&chat_owner(&home, "yes"), MAIL, &id, &mail());
    granted.expect("granted");
    let lines = consumed(&home);
    assert_eq!(lines.len(), 1);
    let raw = lines[0]["proof"].clone();
    let proof: ApprovalProof = serde_json::from_value(raw).expect("a proof");
    assert_eq!(proof.aud, ACTION_AUDIENCE);
    assert_eq!(proof.key, id);
    assert_eq!(proof.assistant, home.id().as_str());

    let sender = architect::sender(home.id());
    let payload = payload_hash(&mail());
    let anchor = format!("{:x}", Sha256::digest(DRAFT_ASK.as_bytes()));
    let thread = ask_thread_id(home.id());
    let stored = ActionFacts {
        id: &id,
        instance: home.id().as_str(),
        thread_id: &thread,
        account: ACCOUNT,
        kind: MAIL,
        payload_sha256: &payload,
        owner_turns: 1,
        anchor_sha256: Some(&anchor),
    };
    let key = ProofKey::from_bytes(FAKE_KEY);
    let check = |facts: ActionFacts<'_>| {
        let text = facts.text();
        proof::verify(&key, &proof, binding(&sender, MAIL, &text), NOW)
    };
    assert_eq!(check(stored), Ok(()));
    let other_payload = payload_hash(&json!({"to": "eve@example.com"}));
    let other_thread = format!("{thread}:w2");
    let others = [
        ActionFacts {
            id: "wa-0000000000",
            ..stored
        },
        ActionFacts {
            payload_sha256: &other_payload,
            ..stored
        },
        ActionFacts {
            thread_id: &other_thread,
            ..stored
        },
        ActionFacts {
            account: "eve@example.com",
            ..stored
        },
    ];
    for facts in others {
        assert_eq!(check(facts), Err(VerifyError::BodyMismatch), "{facts:?}");
    }
}

// #12975: 2b criterion 8, a used id never prompts or grants again.
/// After one owner chat grant, a second `permission` for the same id is
/// [`Refused::Consumed`] and shows no prompt.
#[test]
fn a_consumed_id_cannot_be_granted_again() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let yes = chat_owner(&home, "yes");
    let first = permission(&yes, MAIL, &id, &mail());
    assert!(first.is_ok(), "{first:?}");
    let again = permission(&yes, MAIL, &id, &mail());
    assert_eq!(again, Err(Refused::Consumed { id: id.clone() }));
    assert_eq!(fake.asked().len(), 1, "no prompt for a used id");
    assert_eq!(consumed(&home).len(), 1);
}

// #12975: 2b criterion 8, one answer approves one id.
/// With an action pending in each of two window threads, one Granted
/// answer approves the action it was asked for; the turn cannot spend it
/// on the other id, which stays unconsumed.
#[test]
fn one_presence_answer_approves_one_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let first = drafted_in(&home, Some("w1"));
    let second = drafted_in(&home, Some("w2"));
    let yes_turn = turn_in(&home, Some("w1"), AskOrigin::ChatOwner, "yes");
    let yes = ctx(&home, yes_turn);
    let granted = permission(&yes, MAIL, &first, &mail());
    assert!(granted.is_ok(), "{granted:?}");
    let other = permission(&yes, MAIL, &second, &mail());
    assert_eq!(other, Err(Refused::ThreadMismatch { id: second.clone() }));
    assert_eq!(fake.asked().len(), 1);
    let lines = consumed(&home);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["id"], first.as_str());
    assert_eq!(lines[0]["proof"]["key"], first.as_str());
}

// #12975: 2b criterion 9, the proof expires before the append.
/// A proof whose 120 s lifetime has passed when the gate checks it under
/// the store lock is refused, and nothing is consumed.
#[test]
fn an_expired_proof_is_refused_at_the_append() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = Arc::new(FakeTouchId {
        checked_at: NOW + PROOF_LIFETIME_SECS,
        ..FakeTouchId::new(PresenceOutcome::Granted)
    });
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let result = permission(&chat_owner(&home, "yes"), MAIL, &id, &mail());
    assert!(presence_refused(&result, &id, "expired"), "{result:?}");
    assert!(consumed(&home).is_empty());
}

// #12975: 2b criterion 10, the checks run again after the prompt.
/// A second owner yes logged while the prompt is up makes the first yes no
/// longer the latest owner turn: after the relock the grant is
/// [`Refused::Interrupted`] and nothing is consumed.
#[test]
fn a_yes_during_the_prompt_is_refused_after_the_relock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let during_home = home.clone();
    let step = move || log_turn(&during_home, None, AskOrigin::ChatOwner, "yes");
    let fake = Arc::new(FakeTouchId::new(PresenceOutcome::Granted).during(step));
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let result = permission(&chat_owner(&home, "yes"), MAIL, &id, &mail());
    assert_eq!(result, Err(Refused::Interrupted { id: id.clone() }));
    assert_eq!(fake.asked().len(), 1);
    assert!(consumed(&home).is_empty());
}

// #12975: 2b criterion 11, a cancelled turn runs nothing.
/// The prompt is answered Granted only after the ask turn was cancelled
/// (its future dropped): the grant is refused and nothing is consumed.
#[tokio::test]
async fn a_presence_granted_after_cancel_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let step = move || {
        started_tx.send(()).expect("started");
        release_rx.recv().expect("released");
    };
    let fake = Arc::new(FakeTouchId::new(PresenceOutcome::Granted).during(step));
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let yes = chat_owner(&home, "yes");
    let turn = yes.turn.clone();
    let check_id = id.clone();
    let ask = tokio::spawn(in_turn(turn, std::future::pending::<()>()));
    // The ask turn starts running before the prompt.
    tokio::task::yield_now().await;
    let gate = tokio::task::spawn_blocking(move || permission(&yes, MAIL, &check_id, &mail()));
    let started = tokio::task::spawn_blocking(move || started_rx.recv()).await;
    started.expect("join").expect("the prompt is up");
    ask.abort();
    assert!(ask.await.is_err_and(|e| e.is_cancelled()));
    release_tx.send(()).expect("release");
    let result = gate.await.expect("join");
    assert!(presence_refused(&result, &id, "ended"), "{result:?}");
    assert!(consumed(&home).is_empty());
}

/// Write the owner thread file [`KEY`] of `home` holding one turn per text;
/// its id.
fn write_owner_thread(home: &Path, texts: &[&str]) -> String {
    let id = thread_id(Origin::Owner, KEY);
    let turns: Vec<Value> = texts
        .iter()
        .enumerate()
        .map(|(n, text)| {
            json!({"turn_id": format!("turn_{}", n + 1), "text": text,
                   "at": "2026-01-01T00:00:00Z", "reply": "ok", "state": "done"})
        })
        .collect();
    let file = json!({"id": id, "assistant": "izzie", "origin": Origin::Owner.as_str(),
                      "key": KEY, "created": "2026-01-01T00:00:00Z", "turns": turns});
    let dir = home.join(STORES_DIR).join("threads");
    std::fs::create_dir_all(&dir).expect("threads dir");
    std::fs::write(dir.join(format!("{id}.json")), file.to_string()).expect("thread file");
    id
}

// #12975: 2b criterion 13, thread files carry no per-turn origin yet.
/// A `chat_owner` turn is on the owner channel, but in a `thr_` thread file
/// the gate cannot tell its turns from anyone else's, so its yes is refused
/// at the thread read, before any prompt, and consumes nothing: the owner's
/// typed `cli` yes in the same thread still grants once.
#[test]
fn a_chat_owner_yes_in_a_thread_file_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let thread = ThreadRef {
        origin: Origin::Owner,
        key: KEY.into(),
    };
    let file_id = write_owner_thread(home.path(), &[DRAFT_ASK]);
    let cli = Some(AskOrigin::Cli);
    let draft_turn = crate::ask::turn_for(home.id(), Some(&thread), None, DRAFT_ASK, cli);
    let drafting = ctx(&home, draft_turn);
    assert_eq!(drafting.turn.thread_id(), file_id);
    let pending = propose(&drafting, MAIL, &mail()).expect("propose");
    write_owner_thread(home.path(), &[DRAFT_ASK, "yes"]);

    let owner = Some(AskOrigin::ChatOwner);
    let turn = crate::ask::turn_for(home.id(), Some(&thread), None, "yes", owner);
    assert!(turn.from_engine() && turn.owner_channel(), "{turn:?}");
    let refused = permission(&ctx(&home, turn), MAIL, &pending.id, &mail());
    assert!(
        matches!(refused, Err(Refused::ThreadStore { .. })),
        "{refused:?}"
    );
    assert!(fake.asked().is_empty());

    let typed_turn = crate::ask::turn_for(home.id(), Some(&thread), None, "yes", cli);
    let typed = ctx(&home, typed_turn);
    assert!(permission(&typed, MAIL, &pending.id, &mail()).is_ok());
}

// #12975: 2b criterion 14, MCP and plan turns never grant.
/// `scope_for` registers the write tools for `mcp` and `plan` turns, but
/// neither is an owner channel: their yes is [`Refused::NotOwnerChannel`],
/// with no prompt and nothing consumed.
#[test]
fn an_mcp_or_plan_yes_never_grants() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    for origin in [AskOrigin::Mcp, AskOrigin::Plan] {
        let turn = crate::ask::turn_for(home.id(), None, None, "yes", Some(origin));
        let result = permission(&ctx(&home, turn), MAIL, &id, &mail());
        assert_eq!(
            result,
            Err(Refused::NotOwnerChannel { id: id.clone() }),
            "{origin:?}"
        );
    }
    assert!(fake.asked().is_empty());
    assert!(consumed(&home).is_empty());
}

/// A tool result's text, or its error message.
fn result_text(result: &ToolResult) -> String {
    match result {
        ToolResult::Success { text, .. } => text.clone(),
        ToolResult::Error { message, .. } => message.clone(),
    }
}

// #12975: 2b criterion 15, `ta approve`'s run cannot grant a `wa-` id.
/// `run_approved` dispatches a stored call inside its own `cli` turn. A
/// gated write it dispatches with a `wa-` id nobody proposed is refused as
/// missing: no prompt, nothing consumed, nothing written. The propose half:
/// `run_approved_cannot_record_a_new_proposal`.
#[tokio::test]
async fn run_approved_cannot_grant_or_propose_through_permission() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let root = tmp.path().join("trusty-agents");
    crate::assistants::project::set_project_dir(&root, &home, &project).expect("project dir");
    let args = json!({
        "category": "briefs",
        "title": "Q4 brief",
        "content": "# Q4\n\nUp.\n",
        "approval_id": "wa-0000000000",
    });
    let action = StoredAction {
        id: "pa-0000000000".into(),
        tool: SAVE_MARKDOWN_TOOL_NAME.into(),
        args_sha256: payload_hash(&args),
        args,
        instance: home.id().as_str().to_string(),
        thread_id: ask_thread_id(home.id()),
        session: "thr_00000000000012e5".into(),
        account: None,
        facts_check: None,
        state: ActionState::Pending,
    };
    let result = LiveRunner.run(&home, &action).await;
    let text = result_text(&result);
    assert!(text.contains("no write action with id"), "{text}");
    assert!(!project.join("media").exists(), "{text}");
    assert!(fake.asked().is_empty());
    assert!(consumed(&home).is_empty());
}

// #12975: the owner-turn filter keeps a `chat_owner` record.
/// A draft turn logged as `chat_owner` is an owner turn: the owner's typed
/// `cli` yes after it grants, with no prompt. Were the record dropped, the
/// proposal's position would no longer match and the yes would be refused.
#[test]
fn a_chat_owner_record_counts_as_an_owner_turn() {
    assert!(AskOrigin::is_owner_channel(Some(AskOrigin::ChatOwner)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted(&home);
    let typed = ctx(&home, turn_in(&home, None, AskOrigin::Cli, "yes"));
    let granted = permission(&typed, MAIL, &id, &mail());
    assert_eq!(granted.map(|ok| ok.id), Ok(id));
    assert!(fake.asked().is_empty(), "a typed yes shows no prompt");
}

// #12975: 2b criterion 17, the grant audit line says how it was granted.
/// A typed `cli` grant's audit line carries `via="typed"`, an owner chat
/// grant's `via="touch_id"`, and #13600 its memory change's `via="typed"`. A thread-local subscriber plus a second
/// dispatcher keeps the callsite interest per thread (see
/// `crate::test_env::CaptureWriter`, #12830).
#[test]
fn the_granted_line_names_how_it_was_granted() {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let draft = ctx(&home, turn_in(&home, None, AskOrigin::Cli, DRAFT_ASK));
    let typed_id = propose(&draft, MAIL, &mail()).expect("proposed").id;
    log_turn(&home, None, AskOrigin::Cli, DRAFT_ASK);
    let typed = ctx(&home, turn_in(&home, None, AskOrigin::Cli, "yes"));
    let granted = permission(&typed, MAIL, &typed_id, &mail());
    granted.expect("a typed grant");
    let touch_id = drafted_in(&home, Some("w1"));
    let yes_turn = turn_in(&home, Some("w1"), AskOrigin::ChatOwner, "yes");
    let granted = permission(&ctx(&home, yes_turn), MAIL, &touch_id, &mail());
    granted.expect("a touch id grant");
    let memory = drafted_as(&home, Some("w2"), CHANGE_KIND, &change());
    let yes_turn = turn_in(&home, Some("w2"), AskOrigin::ChatOwner, "yes");
    let granted = permission(&ctx(&home, yes_turn), CHANGE_KIND, &memory, &change());
    granted.expect("a memory change grant");

    let out = capture.contents();
    let is_grant = |l: &&str| l.contains("owner action audit") && l.contains("event=\"grant\"");
    let grants: Vec<&str> = out.lines().filter(is_grant).collect();
    assert_eq!(grants.len(), 3, "{out}");
    for (line, via) in grants.iter().zip(["typed", "touch_id", "typed"]) {
        assert!(line.contains(&format!("via=\"{via}\"")), "{line}");
    }
}

/// Point `home`'s project dir at a fresh `<tmp>/project`; that dir.
fn project_dir(tmp: &tempfile::TempDir, home: &AssistantHome) -> std::path::PathBuf {
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let root = tmp.path().join("trusty-agents");
    crate::assistants::project::set_project_dir(&root, home, &project).expect("project dir");
    project
}

/// A stored `save_markdown` call with `args` in `home`'s plain thread.
fn stored_save(home: &AssistantHome, args: Value) -> StoredAction {
    StoredAction {
        id: "pa-0000000001".into(),
        tool: SAVE_MARKDOWN_TOOL_NAME.into(),
        args_sha256: payload_hash(&args),
        args,
        instance: home.id().as_str().to_string(),
        thread_id: ask_thread_id(home.id()),
        session: "thr_00000000000012e5".into(),
        account: None,
        facts_check: None,
        state: ActionState::Pending,
    }
}

// #12975: 2b criterion 15, an approved-action run cannot propose.
/// A gated `save_markdown` call with no approval id, dispatched by
/// `run_approved`, is refused because its turn runs an approved action: the
/// approval store keeps its bytes, no prompt is shown and nothing is written.
#[tokio::test]
async fn run_approved_cannot_record_a_new_proposal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let project = project_dir(&tmp, &home);
    drafted(&home);
    let path = store_path(home.path());
    let before = std::fs::read(&path).expect("store");
    let args = json!({"category": "briefs", "title": "Q4 brief", "content": "# Q4\n\nUp.\n"});
    let result = LiveRunner.run(&home, &stored_save(&home, args)).await;
    let text = result_text(&result);
    assert!(text.contains("already approved"), "{text}");
    assert_eq!(std::fs::read(&path).expect("store"), before, "{text}");
    assert!(!project.join("media").exists(), "{text}");
    assert!(fake.asked().is_empty());
}

// #12975: guard, only `run_approved` marks its turn.
/// An owner `cli` turn is not an approved-action run and still records a
/// proposal.
#[test]
fn a_cli_owner_turn_can_still_propose() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let turn = turn_in(&home, None, AskOrigin::Cli, DRAFT_ASK);
    assert!(!turn.approved_run());
    let pending = propose(&ctx(&home, turn), MAIL, &mail()).expect("proposed");
    assert!(pending.id.starts_with("wa-"), "{}", pending.id);
    let path = store_path(home.path());
    let stored = std::fs::read_to_string(path).expect("store");
    assert!(stored.contains(&pending.id), "{stored}");
}

// #12975: the chat app's window key is `thr_<hex>`, but its turns are plain asks.
/// The chat app sends its thread id as the window key, so an owner chat
/// turn's thread is `ta-ask:<instance>:thr_<hex>`. That is a plain-ask
/// thread, not a `thr_` thread file: its `chat_owner` records count as owner
/// turns and a yes there grants after one presence answer.
#[test]
fn a_chat_owner_yes_under_a_thr_prefixed_window_key_is_a_plain_ask_thread() {
    const WINDOW: &str = "thr_0123456789abcdef";
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = FakeTouchId::granted();
    let _installed = install(home.path(), &fake);
    let id = drafted_in(&home, Some(WINDOW));
    let yes_turn = turn_in(&home, Some(WINDOW), AskOrigin::ChatOwner, "yes");
    assert_eq!(
        yes_turn.thread_id(),
        format!("{}:{WINDOW}", ask_thread_id(home.id()))
    );
    let texts = crate::ask::owner_turns::owner_turns(home.path(), home.id().as_str(), &yes_turn);
    assert_eq!(texts, Ok(vec![DRAFT_ASK.to_string(), "yes".to_string()]));
    let granted = permission(&ctx(&home, yes_turn), MAIL, &id, &mail());
    assert_eq!(granted.map(|ok| ok.id), Ok(id));
    assert_eq!(fake.asked().len(), 1);
}
