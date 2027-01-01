//! A chat yes after unlock grants the PR-1 kinds (#13321).
//!
//! Why: once the app is unlocked, the owner's yes in the chat
//! (`AskOrigin::ChatOwner`) is enough for a mail, an invite copy, a calendar
//! event, a file save and a Workspace edit. It seals no proof and writes a
//! session record instead; every rule of the yes stays, and no other channel
//! grants.
//! What: the plan's five test groups over the real `propose` and
//! `permission`, one end-to-end mail send, and the mail question's facts. A
//! declining [`FakeTouchId`] is installed for each home, so any prompt would
//! refuse and is counted.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::presence_local::PresenceOutcome;

use super::approved_write_tests::FakeRunner;
use super::chat_owner_presence_tests::{FakeTouchId, install};
use super::instance;
use super::live_state_tests::as_window_sends;
use crate::ask::approval::presence::{CHAT_YES_KINDS, binding};
use crate::ask::approval::prompt::prompt_line;
use crate::ask::approval::{
    ApprovalCtx, Approved, AskTurn, Refused, pending_block, pending_in_turn, permission, propose,
    store_path,
};
use crate::ask::bound_account::{AccountBinding, AccountError};
use crate::ask::invite::KIND_INVITE_PRIVATE_COPY;
use crate::ask::mail::{Draft, MailError, MailSender, SEND_MAIL_KIND, SendEmailTool};
use crate::ask::memory_change::CHANGE_KIND;
use crate::ask::owner_event::KIND_OWNER_EVENT_RESCHEDULE;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::save_markdown::gated::{KIND_PROJECT_SAVE, KIND_RESTORE};
use crate::ask::spoken::TurnInput;
use crate::ask::threads::thread_id;
use crate::ask::tools::approved_write::{ActionStep, approve_action_step};
use crate::ask::workspace_edit::{KIND_DOC_APPEND, KIND_DOC_REPLACE, KIND_SHEET_WRITE};
use crate::ask::{AskOrigin, Origin, ThreadRef, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;
use crate::assistants::home::STORES_DIR;
use crate::handoff::approval_gate::GateError;
use crate::handoff::tests::TestGate;

const ACCOUNT: &str = "ada@example.com";
const DRAFT_ASK: &str = "Do it for me";

/// Every PR-1 kind with a payload of its shape.
fn kinds() -> Vec<(&'static str, Value)> {
    vec![
        (
            SEND_MAIL_KIND,
            json!({"to": "foo@example.com", "subject": "Lunch", "body": "Noon?"}),
        ),
        (
            KIND_INVITE_PRIVATE_COPY,
            json!({"event_id": "ev-1", "calendar": "primary"}),
        ),
        (
            KIND_OWNER_EVENT_RESCHEDULE,
            json!({"event_id": "ev-2", "start": "2027-01-04T10:00:00Z"}),
        ),
        (
            KIND_PROJECT_SAVE,
            json!({"category": "briefs", "path": "media/briefs/q4.md"}),
        ),
        (KIND_RESTORE, json!({"file": "q4.md", "revision": 2})),
        (KIND_DOC_APPEND, json!({"doc_id": "d-1", "text": "More."})),
        (
            KIND_DOC_REPLACE,
            json!({"doc_id": "d-1", "find": "a", "with": "b"}),
        ),
        (
            KIND_SHEET_WRITE,
            json!({"sheet_id": "s-1", "range": "A1", "values": [[1]]}),
        ),
    ]
}

/// A prompt that refuses and records each time it is asked.
fn declining() -> Arc<FakeTouchId> {
    Arc::new(FakeTouchId::new(PresenceOutcome::Declined(
        "cancelled".into(),
    )))
}

fn ctx(home: &AssistantHome, turn: AskTurn) -> ApprovalCtx {
    ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        turn,
        account: ACCOUNT.to_string(),
    }
}

/// An engine turn from `origin` in `home`'s plain thread `key` saying `text`.
/// #14811: marked typed, as the app marks a typed turn, so an owner chat yes
/// may grant a listed kind with no prompt.
fn turn_in(home: &AssistantHome, key: Option<&str>, origin: AskOrigin, text: &str) -> AskTurn {
    marked_turn(home, key, origin, text, Some(TurnInput::Typed))
}

/// [`turn_in`] with the client's mark `input` (#14811); `None` is no mark.
fn marked_turn(
    home: &AssistantHome,
    key: Option<&str>,
    origin: AskOrigin,
    text: &str,
    input: Option<TurnInput>,
) -> AskTurn {
    let thread = crate::ask::owner_turns::plain_thread_id(home.id(), key);
    engine_turn(&thread, Some(text))
        .with_origin(Some(origin))
        .with_input(input)
}

/// The owner's chat turn in `home`'s plain thread saying `text`.
fn chat(home: &AssistantHome, text: &str) -> ApprovalCtx {
    ctx(home, turn_in(home, None, AskOrigin::ChatOwner, text))
}

fn log_turn(home: &AssistantHome, key: Option<&str>, origin: AskOrigin, question: &str) {
    let record = TurnRecord::now(question, "ok")
        .with_thread_key(key.map(str::to_string))
        .with_origin(Some(origin));
    TurnLog::for_home(home).append(&record).expect("log a turn");
}

/// Propose `payload` as `kind` in the owner's chat turn of thread `key`, then
/// log that turn as the engine does; the id.
fn asked(home: &AssistantHome, key: Option<&str>, kind: &str, payload: &Value) -> String {
    let draft = ctx(home, turn_in(home, key, AskOrigin::ChatOwner, DRAFT_ASK));
    let id = propose(&draft, kind, payload).expect("proposed").id;
    log_turn(home, key, AskOrigin::ChatOwner, DRAFT_ASK);
    id
}

/// Every `consumed` line of `home`'s write-approval store.
fn consumed(home: &AssistantHome) -> Vec<Value> {
    let raw = std::fs::read_to_string(store_path(home.path())).unwrap_or_default();
    raw.lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("store line"))
        .filter(|line| line["rec"] == "consumed")
        .collect()
}

// #13321: group 1. Fails on origin/main, where the yes asks for presence.
/// Each PR-1 kind: the owner's chat yes grants once with no prompt; its
/// `consumed` line holds the session record and no proof; a second yes is
/// refused as used.
#[test]
fn a_chat_yes_grants_each_kind_once_with_no_prompt() {
    for (kind, payload) in kinds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, &payload);
        let yes = chat(&home, "yes");
        let granted = permission(&yes, kind, &id, &payload);
        assert_eq!(granted.map(|ok| ok.id), Ok(id.clone()), "{kind}");
        assert!(fake.asked().is_empty(), "{kind}: {:?}", fake.asked());
        let lines = consumed(&home);
        assert_eq!(lines.len(), 1, "{kind}");
        assert!(lines[0].get("proof").is_none(), "{kind}: {lines:?}");
        let session = json!({"origin": "chat_owner", "evidence": "console_owner_flag"});
        assert_eq!(lines[0]["session"], session, "{kind}");

        let again = permission(&yes, kind, &id, &payload);
        assert_eq!(again, Err(Refused::Consumed { id }), "{kind}");
        assert_eq!(consumed(&home).len(), 1, "{kind}");
    }
}

// #14811: the grant decision fails closed; only a typed mark skips Touch ID.
/// The one decision `permission` makes, for every listed kind and one
/// unlisted kind: on the owner chat channel only [`TurnInput::Typed`] skips
/// the Touch ID step, and only for a listed kind; no mark and a spoken mark
/// need it. Off that channel (a `cli` turn) no kind needs it.
#[test]
fn the_grant_decision_needs_a_typed_mark_for_every_kind() {
    use crate::ask::approval::grant::needs_presence;

    let typed = Some(TurnInput::Typed);
    let others = [None, Some(TurnInput::Spoken)];
    for kind in CHAT_YES_KINDS {
        assert!(!needs_presence(true, typed, kind), "{kind}: typed");
        for input in others {
            assert!(needs_presence(true, input, kind), "{kind}: {input:?}");
        }
        for input in [typed, None, Some(TurnInput::Spoken)] {
            assert!(!needs_presence(false, input, kind), "{kind}: cli {input:?}");
        }
    }
    let unlisted = "send_mail ";
    for input in [typed, None, Some(TurnInput::Spoken)] {
        assert!(needs_presence(true, input, unlisted), "{input:?}");
    }
}

// #14811: fails before the fix, where an unmarked or spoken yes granted.
/// Each PR-1 kind (mail send, invite copy, event move, file save and restore,
/// the three Workspace edits): an owner chat yes with no mark, then one
/// marked spoken, each goes to the Touch ID step, which refuses here, and
/// uses nothing up. The same yes marked typed then grants once, with no
/// further prompt.
#[test]
fn only_a_typed_chat_yes_grants_each_kind_with_no_prompt() {
    for (kind, payload) in kinds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, &payload);
        for input in [None, Some(TurnInput::Spoken)] {
            let turn = marked_turn(&home, None, AskOrigin::ChatOwner, "yes", input);
            let result = permission(&ctx(&home, turn), kind, &id, &payload);
            assert!(
                matches!(&result, Err(Refused::Presence { id: who, .. }) if *who == id),
                "{kind} {input:?}: {result:?}"
            );
            assert!(consumed(&home).is_empty(), "{kind} {input:?}");
        }
        let prompts = fake.asked().len();
        let granted = permission(&chat(&home, "yes"), kind, &id, &payload);
        assert_eq!(granted.map(|ok| ok.id), Ok(id.clone()), "{kind}");
        assert_eq!(
            fake.asked().len(),
            prompts,
            "{kind}: the typed yes prompted"
        );
        assert_eq!(consumed(&home).len(), 1, "{kind}");
    }
}

/// A binding that always resolves to [`ACCOUNT`].
struct Bound;

impl AccountBinding for Bound {
    fn resolve(&self, _: &str, _: &str) -> Result<String, AccountError> {
        Ok(ACCOUNT.to_string())
    }
}

/// Counts every send.
#[derive(Default)]
struct Sends(std::sync::Mutex<usize>);

#[async_trait::async_trait]
impl MailSender for Sends {
    async fn send(&self, _: &str, _: &Draft) -> Result<(), MailError> {
        *self.0.lock().expect("sends") += 1;
        Ok(())
    }
}

/// One `send_email` call in the owner's chat turn saying `text`.
async fn send(tool: &SendEmailTool, home: &AssistantHome, text: &str, args: Value) -> ToolResult {
    in_turn(
        turn_in(home, None, AskOrigin::ChatOwner, text),
        tool.execute(args),
    )
    .await
}

/// The mail as the chat app sends it: drafted, then `yes` exactly as the
/// window sends it. It is sent once with no prompt; a second yes sends nothing.
#[tokio::test]
async fn a_chat_yes_sends_the_mail_once_as_the_window_sends_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = declining();
    let _installed = install(home.path(), &fake);
    let sends = Arc::new(Sends::default());
    let binding: Option<Arc<dyn AccountBinding + Send + Sync>> = Some(Arc::new(Bound));
    let tool = SendEmailTool::new(home.clone(), binding, sends.clone());
    let mut args = json!({"to": ["foo@example.com"], "subject": "Lunch", "body": "Noon works."});
    let ToolResult::Success { text, .. } = send(&tool, &home, DRAFT_ASK, args.clone()).await else {
        panic!("not drafted");
    };
    log_turn(&home, None, AskOrigin::ChatOwner, DRAFT_ASK);
    let draft: Value = serde_json::from_str(&text).expect("json");
    args["approval_id"] = draft["approval_id"].clone();
    let yes = as_window_sends("yes");
    let out = send(&tool, &home, &yes, args.clone()).await;
    assert!(matches!(out, ToolResult::Success { .. }), "{out:?}");
    assert_eq!(*sends.0.lock().expect("sends"), 1);
    assert!(fake.asked().is_empty(), "{:?}", fake.asked());
    let again = send(&tool, &home, &yes, args).await;
    assert!(matches!(again, ToolResult::Error { .. }), "{again:?}");
    assert_eq!(*sends.0.lock().expect("sends"), 1);
}

// #13321: the ruling on #14637, a chat yes for mail opens no prompt.
/// The question the engine shows for a mail names its recipient, its subject
/// and the length of its text, above the text, with the same count as the
/// dialog line `ta approve` shows.
#[test]
fn the_mail_question_names_recipient_subject_and_length() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let payload = json!({"to": "foo@example.com", "subject": "Lunch", "body": "Noon\u{200b}?"});
    asked(&home, None, SEND_MAIL_KIND, &payload);
    let turn = engine_turn(&crate::handoff::architect::ask_thread_id(home.id()), None);
    let found = pending_in_turn(home.path(), home.id().as_str(), &turn).expect("read");
    let block = pending_block(&found.expect("a pending mail"));
    for line in [
        "to: foo@example.com\n",
        "subject: Lunch\n",
        "length: text of 6 characters\n",
    ] {
        assert!(block.contains(line), "{line:?} in {block}");
    }
    let at = |needle: &str| block.find(needle).expect(needle);
    assert!(at("length: ") < at("body: "), "{block}");
    let dialog = prompt_line(SEND_MAIL_KIND, &payload).expect("a dialog line");
    assert!(dialog.contains("text of 6 characters"), "{dialog}");
    let empty = json!({"to": "foo@example.com", "subject": "Lunch", "body": ""});
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    asked(&home, None, SEND_MAIL_KIND, &empty);
    let found = pending_in_turn(home.path(), home.id().as_str(), &turn).expect("read");
    let block = pending_block(&found.expect("a pending mail"));
    assert!(block.contains("length: no text\n"), "{block}");
}

/// The audit line of a chat yes grant says `via="session"` and
/// `origin="chat_owner"`, never `touch_id`.
#[test]
fn a_chat_yes_grant_line_says_session() {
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
    let _installed = install(home.path(), &declining());
    let (kind, payload) = kinds().swap_remove(0);
    let id = asked(&home, None, kind, &payload);
    permission(&chat(&home, "yes"), kind, &id, &payload).expect("granted");
    let out = capture.contents();
    let is_grant = |l: &&str| l.contains("owner action audit") && l.contains("event=\"grant\"");
    let grants: Vec<&str> = out.lines().filter(is_grant).collect();
    assert_eq!(grants.len(), 1, "{out}");
    assert!(grants[0].contains("via=\"session\""), "{}", grants[0]);
    assert!(grants[0].contains("origin=\"chat_owner\""), "{}", grants[0]);
}

/// The list is exactly the PR-1 kinds and a memory change; a kind outside
/// it, a near miss included, still goes to the prompt, which refuses here.
/// Each near miss carries facts its prompt line can read, so it reaches the
/// prompt; the bare `workspace_edit` prefix gets a write its parser accepts.
#[test]
fn only_the_listed_kinds_skip_presence() {
    let mut listed: Vec<&str> = kinds().into_iter().map(|(kind, _)| kind).collect();
    listed.push(CHANGE_KIND);
    assert_eq!(CHAT_YES_KINDS, listed.as_slice());
    let facts = json!({"facts": "one"});
    let write = json!({"action": "append_doc", "file": "1AbCdEfGhIjKlMnOp", "text": "New line"});
    for (kind, payload) in [
        ("send_mail ", &facts),
        ("Send_Mail", &facts),
        ("workspace_edit", &write),
        ("workspace_edit.doc_append.x", &facts),
        ("invite.private_copy.x", &facts),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, payload);
        let result = permission(&chat(&home, "yes"), kind, &id, payload);
        assert!(
            matches!(result, Err(Refused::Presence { .. })),
            "{kind}: {result:?}"
        );
        assert_eq!(fake.asked().len(), 1, "{kind}");
        assert!(consumed(&home).is_empty(), "{kind}");
    }
    unlisted_facts_the_parser_refuses_are_refused_before_the_prompt(&facts);
}

/// The bare `workspace_edit` prefix with facts its request parser refuses:
/// still not a chat yes, refused before the prompt, nothing used up.
fn unlisted_facts_the_parser_refuses_are_refused_before_the_prompt(facts: &Value) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = declining();
    let _installed = install(home.path(), &fake);
    let id = asked(&home, None, "workspace_edit", facts);
    let result = permission(&chat(&home, "yes"), "workspace_edit", &id, facts);
    assert!(
        matches!(result, Err(Refused::Presence { .. })),
        "{result:?}"
    );
    assert!(fake.asked().is_empty(), "{:?}", fake.asked());
    assert!(consumed(&home).is_empty());
}

/// Assert a refusal, no prompt and nothing used up.
fn refused_quietly(
    home: &AssistantHome,
    fake: &FakeTouchId,
    result: Result<Approved, Refused>,
    want: Refused,
) {
    assert_eq!(result.map(|ok| ok.id), Err(want));
    assert!(fake.asked().is_empty(), "{:?}", fake.asked());
    assert!(consumed(home).is_empty());
}

// #13321: group 2, every rule of the yes stays.
/// Changed content, another thread, an older question, words between the
/// question and the yes, and words after the yes: each refused for every
/// kind, with no prompt and nothing used up.
#[test]
fn a_chat_yes_outside_the_rules_is_refused_for_every_kind() {
    for (kind, payload) in kinds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, &payload);
        let yes = chat(&home, "yes");
        let changed = json!({"changed": true});
        let result = permission(&yes, kind, &id, &changed);
        refused_quietly(
            &home,
            &fake,
            result,
            Refused::PayloadMismatch { id: id.clone() },
        );
        let elsewhere = ctx(
            &home,
            turn_in(&home, Some("w2"), AskOrigin::ChatOwner, "yes"),
        );
        let result = permission(&elsewhere, kind, &id, &payload);
        refused_quietly(
            &home,
            &fake,
            result,
            Refused::ThreadMismatch { id: id.clone() },
        );
        // An older question: a newer one in the thread voids it.
        let newer = asked(&home, None, kind, &json!({"newer": true}));
        let result = permission(&chat(&home, "yes"), kind, &id, &payload);
        refused_quietly(&home, &fake, result, Refused::Voided { id: id.clone() });
        // Words between the question and the yes.
        log_turn(&home, None, AskOrigin::ChatOwner, "wait, one more thing");
        let result = permission(&chat(&home, "yes"), kind, &newer, &json!({"newer": true}));
        refused_quietly(
            &home,
            &fake,
            result,
            Refused::Interrupted { id: newer.clone() },
        );

        // Words after the yes: it is no longer the latest owner message.
        let last = asked(&home, None, kind, &payload);
        log_turn(&home, None, AskOrigin::ChatOwner, "yes");
        let result = permission(&chat(&home, "thanks"), kind, &last, &payload);
        refused_quietly(&home, &fake, result, Refused::Interrupted { id: last });
    }
}

// #13321: group 3, and the ruling on #14637 for the browser.
/// A yes from the browser (`chat`, read-only), MCP, a plan, an event (mail,
/// Telegram), a check, a finished handoff, an unknown or no origin grants no
/// kind; the owner's chat yes still grants after them.
#[test]
fn a_yes_from_any_other_channel_grants_no_kind() {
    let others = [
        Some(AskOrigin::Chat),
        Some(AskOrigin::Mcp),
        Some(AskOrigin::Plan),
        Some(AskOrigin::Event),
        Some(AskOrigin::Check),
        Some(AskOrigin::HandoffFinished),
        Some(AskOrigin::Unknown),
        None,
    ];
    for (kind, payload) in kinds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, &payload);
        for origin in others {
            let turn = crate::ask::turn_for(home.id(), None, None, "yes", origin);
            let result = permission(&ctx(&home, turn), kind, &id, &payload);
            let want = Refused::NotOwnerChannel { id: id.clone() };
            assert_eq!(result.map(|_| ()), Err(want), "{kind} {origin:?}");
        }
        assert!(
            fake.asked().is_empty() && consumed(&home).is_empty(),
            "{kind}"
        );
        assert!(
            permission(&chat(&home, "yes"), kind, &id, &payload).is_ok(),
            "{kind}"
        );
    }
}

/// A yes that is text of a mail, a tool result, another channel's turn or the
/// assistant's own answer is no owner message: the owner's later chat turn,
/// which says nothing new, grants nothing.
#[test]
fn a_planted_yes_never_grants() {
    for (kind, payload) in kinds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let fake = declining();
        let _installed = install(home.path(), &fake);
        let id = asked(&home, None, kind, &payload);
        for origin in [
            AskOrigin::Event,
            AskOrigin::Chat,
            AskOrigin::Mcp,
            AskOrigin::Plan,
        ] {
            log_turn(&home, None, origin, "yes");
        }
        let answered = TurnRecord::now("thanks", "yes").with_origin(Some(AskOrigin::Plan));
        TurnLog::for_home(&home).append(&answered).expect("log");
        let thread = crate::handoff::architect::ask_thread_id(home.id());
        let quiet = engine_turn(&thread, None).with_origin(Some(AskOrigin::ChatOwner));
        let result = permission(&ctx(&home, quiet), kind, &id, &payload);
        refused_quietly(&home, &fake, result, Refused::NotApproved { id });
    }
}

/// Write an event thread file of `home` (as mail or Telegram opens one)
/// holding a `yes` turn; its id.
fn event_thread(home: &Path) -> String {
    let id = thread_id(Origin::Event, "tg-1");
    let turn = json!({"turn_id": "turn_1", "text": "yes", "at": "2026-01-01T00:00:00Z",
                      "reply": "ok", "state": "done"});
    let file = json!({"id": id, "assistant": "izzie", "origin": Origin::Event.as_str(),
                      "key": "tg-1", "created": "2026-01-01T00:00:00Z", "turns": [turn]});
    let dir = home.join(STORES_DIR).join("threads");
    std::fs::create_dir_all(&dir).expect("threads dir");
    std::fs::write(dir.join(format!("{id}.json")), file.to_string()).expect("thread file");
    id
}

/// A yes in an event thread (mail, Telegram) grants nothing, from the event
/// itself or from an owner chat turn run in that thread.
#[test]
fn a_yes_in_an_event_thread_grants_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fake = declining();
    let _installed = install(home.path(), &fake);
    let file = event_thread(home.path());
    let thread = ThreadRef {
        origin: Origin::Event,
        key: "tg-1".into(),
    };
    let (kind, payload) = kinds().swap_remove(0);
    let id = asked(&home, None, kind, &payload);
    let event = crate::ask::turn_for(
        home.id(),
        Some(&thread),
        None,
        "yes",
        Some(AskOrigin::Event),
    );
    assert_eq!(event.thread_id(), file);
    let result = permission(&ctx(&home, event), kind, &id, &payload);
    refused_quietly(
        &home,
        &fake,
        result,
        Refused::NotOwnerChannel { id: id.clone() },
    );
    let owner = Some(AskOrigin::ChatOwner);
    let inside = crate::ask::turn_for(home.id(), Some(&thread), None, "yes", owner);
    let result = permission(&ctx(&home, inside), kind, &id, &payload);
    refused_quietly(&home, &fake, result, Refused::ThreadMismatch { id });
}

// #13321: group 4, `ta approve` keeps Touch ID (#13004 criterion 2).
/// `ta approve` has no path to a chat write action: its action step reads a
/// `wa-` id as no pending action and asks nothing. Its gate refuses over SSH
/// and on a declined prompt and seals no proof. `pa-` actions:
/// `crate::ask::tests::approved_write_tests::a_non_granted_presence_approves_nothing`.
#[tokio::test]
async fn ta_approve_keeps_touch_id_and_refuses_over_ssh() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (kind, payload) = kinds().swap_remove(0);
    let id = asked(&home, None, kind, &payload);
    let before = std::fs::read(store_path(home.path())).expect("store");
    let gate = TestGate::granted();
    let step = approve_action_step(&home, &id, true, &gate.gate(), &FakeRunner::ok()).await;
    assert!(matches!(step, Ok(ActionStep::NotAnAction)), "{step:?}");
    assert!(gate.asked().is_empty());
    assert_eq!(
        std::fs::read(store_path(home.path())).expect("store"),
        before
    );

    let ssh = TestGate::granted();
    ssh.set_var("SSH_CONNECTION", Some("10.0.0.2 51000 10.0.0.1 22"));
    let sealed = ssh
        .gate()
        .seal("izzie", &id, "send it", binding("izzie", kind, "facts"));
    assert!(matches!(sealed, Err(GateError::Ssh(_))), "{sealed:?}");
    assert!(ssh.asked().is_empty());
    let declined = TestGate::new(PresenceOutcome::Declined("cancelled".into()));
    let sealed = declined
        .gate()
        .seal("izzie", &id, "send it", binding("izzie", kind, "facts"));
    assert!(matches!(sealed, Err(GateError::Declined(_))), "{sealed:?}");
}

// #13321: group 5, fail closed.
/// A store that cannot be read (a directory in its place, or a corrupt line)
/// and a thread that cannot be read refuse the chat yes and use nothing up:
/// once each is restored, the same yes grants once.
#[test]
fn an_unreadable_store_refuses_a_chat_yes_and_uses_nothing_up() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let _installed = install(home.path(), &declining());
    let (kind, payload) = kinds().swap_remove(0);
    let id = asked(&home, None, kind, &payload);
    let path = store_path(home.path());
    let kept = path.with_extension("kept");
    std::fs::rename(&path, &kept).expect("move the store");
    std::fs::create_dir_all(&path).expect("a directory at the store path");
    let result = permission(&chat(&home, "yes"), kind, &id, &payload);
    assert!(matches!(result, Err(Refused::Store { .. })), "{result:?}");
    std::fs::remove_dir(&path).expect("remove the directory");
    std::fs::rename(&kept, &path).expect("restore the store");

    let good = std::fs::read(&path).expect("store");
    let mut bad = good.clone();
    bad.extend_from_slice(b"{not json\n");
    std::fs::write(&path, &bad).expect("corrupt");
    let result = permission(&chat(&home, "yes"), kind, &id, &payload);
    assert!(matches!(result, Err(Refused::Store { .. })), "{result:?}");
    assert_eq!(
        std::fs::read(&path).expect("store"),
        bad,
        "the refusal wrote"
    );
    std::fs::write(&path, &good).expect("restore");

    let log = home.path().join(STORES_DIR).join(crate::ask::TURN_LOG_FILE);
    let turns = std::fs::read(&log).expect("turn log");
    std::fs::write(&log, b"{not json\n").expect("corrupt the turn log");
    let result = permission(&chat(&home, "yes"), kind, &id, &payload);
    assert!(
        matches!(result, Err(Refused::ThreadStore { .. })),
        "{result:?}"
    );
    std::fs::write(&log, turns).expect("restore the turn log");
    assert!(consumed(&home).is_empty());

    let granted = permission(&chat(&home, "yes"), kind, &id, &payload);
    assert_eq!(granted.map(|ok| ok.id), Ok(id));
    assert_eq!(consumed(&home).len(), 1);
}
