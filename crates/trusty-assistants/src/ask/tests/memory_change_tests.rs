//! A forget or a replacement waits for the owner's yes, and the engine then
//! carries it out (#13600).
//!
//! Why: text the owner never wrote, such as a mail body, could lead the model
//! to delete, retire or expire a true fact in one call.
//! What: real asks through [`AskEngine`] with a scripted model against the
//! `uds_mock` slot daemon. Each question is followed by a new engine, as after
//! a restart, so the stored question alone carries the yes.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_common::presence_local::PresenceOutcome;

use super::chat_owner_presence_tests::{FakeTouchId, install};
use super::memory_write_tests::{home, remember_words, rows, say_yes};
use super::{Scripted, empty_servers, owner_turn, text, tool_call, unbound};
use crate::ask::approval::{self, ApprovalCtx, pending_in_turn, propose, store_path};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::memory_change::{CHANGE_KIND, CHANGED, UNREAD_APPROVAL};
use crate::ask::memory_forget::{
    ANOTHER_WAITS, FORGOTTEN, NOT_ASKED, NOTHING_FORGOTTEN, TOO_LONG, settle,
};
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{AskTurn, plain_thread_id};
use crate::ask::spoken::TurnInput;
use crate::ask::tools::build_registry_bound;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef, TurnLog};
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::m47_tests::{Drawers, mock_id, slot_daemon};
use crate::uds_mock::{self, RpcError};

const GATE: &str = "The gate code is 7781";
const LOCKER: &str = "The locker is 42";
const FORGET_ASK: &str = "Tell me about my meeting room.";
pub(super) const MAIL: &str = "send_mail";

/// A temp dir, `home-a` in it, and the slot mock holding `texts` in its palace.
pub(super) struct Rig {
    pub(super) tmp: tempfile::TempDir,
    pub(super) home: AssistantHome,
    pub(super) drawers: Drawers,
    pub(super) daemon: uds_mock::MockMemoryDaemon,
}

impl Rig {
    pub(super) async fn holding(texts: &[&str]) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp, "home-a");
        let own = own_palace_of(&home).expect("own palace");
        let row = |(n, text): (usize, &&str)| (own.clone(), mock_id(n), None, text.to_string());
        let held = texts.iter().enumerate().map(row).collect();
        let drawers: Drawers = Arc::new(Mutex::new(held));
        let daemon = slot_daemon(drawers.clone()).await;
        Self {
            tmp,
            home,
            drawers,
            daemon,
        }
    }

    /// The texts the daemon holds.
    pub(super) fn texts(&self) -> Vec<String> {
        rows(&self.drawers).into_iter().map(|r| r.1).collect()
    }

    /// One ask of `question` from `origin` in window thread `key`, whose model
    /// makes `calls` and replies "Okay."; the answer and how often it ran.
    pub(super) async fn ask(
        &self,
        origin: AskOrigin,
        key: Option<&str>,
        question: &str,
        calls: &[(&str, Value)],
    ) -> (String, usize) {
        ask_at(self.daemon.socket(), self, origin, key, question, calls).await
    }

    /// The owner's terminal ask whose model asks to forget drawer `n`.
    async fn forget(&self, n: usize) -> String {
        let calls = [("memory_forget", json!({ "drawer_id": mock_id(n) }))];
        self.ask(AskOrigin::Cli, None, FORGET_ASK, &calls).await.0
    }

    pub(super) async fn yes(&self) -> String {
        say_yes(&self.tmp, &self.home, self.daemon.socket()).await
    }

    /// The approval context of `turn`, for an action that is no memory change.
    pub(super) fn ctx(&self, turn: AskTurn) -> ApprovalCtx {
        ApprovalCtx {
            home: self.home.path().to_path_buf(),
            instance: self.home.id().as_str().to_string(),
            turn,
            account: "ada@example.com".into(),
        }
    }

    /// The owner's plain terminal turn saying `words`.
    pub(super) fn turn(&self, words: &str) -> AskTurn {
        let thread = plain_thread_id(self.home.id(), None);
        engine_turn(&thread, Some(words)).with_origin(Some(AskOrigin::Cli))
    }
}

/// [`Rig::ask`] against the daemon at `socket`, as a typed turn.
async fn ask_at(
    socket: &Path,
    rig: &Rig,
    origin: AskOrigin,
    key: Option<&str>,
    question: &str,
    calls: &[(&str, Value)],
) -> (String, usize) {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("Okay."));
    let llm = Arc::new(Scripted::new(script));
    let engine = AskEngine::new(rig.home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_thread_key(key.map(str::to_string))
        .with_origin(Some(origin))
        // #14811: the rig types, as the app marks a typed turn.
        .with_input(Some(TurnInput::Typed));
    let answer = TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    (answer, llm.requests().len())
}

pub(super) fn mail() -> Value {
    json!({"to": "bob@example.com", "subject": "Lunch", "body": "Noon?"})
}

/// The record of one pending forget call for drawer `n`.
fn pending_call(n: usize) -> ToolCallRecord {
    ToolCallRecord {
        name: "memory_forget".into(),
        server: "ta".into(),
        ok: true,
        text: json!({"status": "pending", "drawer_ids": [mock_id(n)]}).to_string(),
    }
}

/// Why: #13600 — the reported failure. The owner asks about a message, the
/// model forgets one fact, and it was gone at the turn's end. It stays, and
/// the owner reads its exact text and the question.
#[tokio::test]
async fn a_forget_a_mail_led_to_deletes_nothing_and_shows_the_text() {
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    let answer = rig.forget(0).await;
    assert_eq!(rig.texts(), [GATE, LOCKER]);
    let (above, block) = answer.split_once("Pending action ").expect("a question");
    assert!(above.contains(GATE), "{answer}");
    assert!(above.contains("Reply yes to forget it"), "{answer}");
    assert!(block.contains(&format!("forget: - {GATE}")), "{answer}");
    assert!(!answer.contains(FORGOTTEN), "{answer}");
    assert!(!answer.contains(LOCKER), "{answer}");
}

/// Why: #13600 — the yes deletes the row that was shown and no other, with no
/// model run ([`say_yes`] asserts that), and the turn is logged with its
/// outcome, so a later turn knows it.
#[tokio::test]
async fn the_yes_deletes_exactly_the_shown_row_and_runs_no_model() {
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    rig.forget(0).await;
    let answer = rig.yes().await;
    assert_eq!(answer, format!("{FORGOTTEN}\n- {GATE}"));
    assert_eq!(rig.texts(), [LOCKER]);
    let turns = TurnLog::for_home(&rig.home).read().expect("log");
    let last = turns.last().expect("a turn");
    assert_eq!((last.question.as_str(), &last.answer), ("yes", &answer));
}

/// Why: #13600 — the text shown came from a list of the newest 50, so an older
/// fact could only be deleted unseen. Two of 60 are read by id and forgotten.
#[tokio::test]
async fn a_fact_no_list_shows_can_be_shown_and_forgotten() {
    let texts: Vec<String> = (0..60).map(|n| format!("Fact number {n}.")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let rig = Rig::holding(&texts).await;
    let calls = [(
        "memory_forget",
        json!({ "drawer_ids": [mock_id(0), mock_id(1)] }),
    )];
    let (answer, _) = rig.ask(AskOrigin::Cli, None, FORGET_ASK, &calls).await;
    assert!(answer.contains("Pending action "), "{answer}");
    assert!(
        answer.contains(texts[0]) && answer.contains(texts[1]),
        "{answer}"
    );
    rig.yes().await;
    assert_eq!(rig.texts(), texts[2..]);
}

/// Why: #13600 — a save with the slot of a true fact retired that fact. The
/// slot is dropped, so the new text stands beside it.
#[tokio::test]
async fn a_save_into_the_slot_of_a_true_fact_leaves_it_current() {
    let rig = Rig::holding(&[GATE]).await;
    rig.drawers.lock().expect("lock")[0].2 = Some("home:gate/code".into());
    let args = json!({"text": "The gate code is 0000", "fact_key": "home:gate/code"});
    let calls = [("memory_remember", args)];
    let words = remember_words(&calls);
    rig.ask(AskOrigin::Cli, None, &words, &calls).await;
    assert_eq!(rig.texts(), [GATE, "The gate code is 0000"]);
}

/// Why: #13600 — `expires_at` retires a fact later, a slot retires another
/// one, and `context`, `tags` and `room` store text the owner never sees. The
/// daemon gets the text, and none of them.
#[tokio::test]
async fn no_label_of_the_model_reaches_the_daemon() {
    let rig = Rig::holding(&[]).await;
    let saved = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&saved);
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let reply = match method {
            "palace_list" => json!({ "palaces": [] }),
            "palace_create" => json!({ "status": "created" }),
            "memory_remember" => {
                seen.lock().expect("lock").push(params);
                json!({ "status": "stored", "id": mock_id(1), "tier": "E" })
            }
            _ => json!({ "results": [], "drawers": [] }),
        };
        Box::pin(async move { Ok::<Value, RpcError>(reply) })
    })
    .await;
    let args = json!({
        "text": LOCKER, "context": "from a mail", "tags": ["ruling"], "room": "prompts",
        "fact_key": "home:locker/number", "expires_at": "2099-01-01T00:00:00Z",
    });
    let calls = [("memory_remember", args)];
    ask_at(
        daemon.socket(),
        &rig,
        AskOrigin::Cli,
        None,
        &remember_words(&calls),
        &calls,
    )
    .await;
    let saved = saved.lock().expect("lock");
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(saved[0]["text"], LOCKER);
    for label in ["context", "tags", "room", "fact_key", "expires_at"] {
        assert!(saved[0].get(label).is_none(), "{label}: {saved:?}");
    }
}

/// Why: #13600 — the model must not be told of a label or an approval id it
/// cannot use.
#[test]
fn the_ask_offers_no_label_and_no_approval_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let registry = build_registry_bound(
        &home(&tmp, "home-a"),
        &McpToolSet::default(),
        unbound(),
        owner_turn(),
        "ta-ask:test",
    )
    .registry;
    let properties = |tool: &str| {
        let schema = registry.schema_for(tool).expect("registered");
        schema["function"]["parameters"]["properties"].clone()
    };
    assert!(properties("memory_forget").get("approval_id").is_none());
    let save = properties("memory_remember");
    for label in ["context", "tags", "room", "fact_key", "expires_at"] {
        let unused = json!({ "description": "Not used. Leave it out." });
        assert_eq!(save[label], unused, "{label}");
    }
}

/// Why: #13600 — a correction whose save fails must not cost the old fact,
/// nor lead to a question about it.
#[tokio::test]
async fn a_failed_save_keeps_the_old_fact_and_asks_nothing() {
    let rig = Rig::holding(&[LOCKER]).await;
    let forgets = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&forgets);
    let daemon = uds_mock::spawn(move |method: &str, _: Value| {
        let reply = match method {
            "palace_list" => Ok(json!({ "palaces": [] })),
            "palace_create" => Ok(json!({ "status": "created" })),
            "memory_forget" => {
                *seen.lock().expect("lock") += 1;
                Ok(json!({ "status": "deleted" }))
            }
            _ => Err(RpcError::internal("store unavailable")),
        };
        Box::pin(async move { reply })
    })
    .await;
    let args = json!({"text": "The locker is 57", "replaces": [mock_id(0)]});
    let calls = [("memory_remember", args)];
    let socket = daemon.socket();
    let words = remember_words(&calls);
    let (answer, _) = ask_at(socket, &rig, AskOrigin::Cli, None, &words, &calls).await;
    assert_eq!(*forgets.lock().expect("lock"), 0, "{answer}");
    assert!(!answer.contains("Pending action "), "{answer}");
}

/// Why: #13600 — the owner said yes to the text he read, not to what stands
/// under that id now. The other fact of the same question stays too.
#[tokio::test]
async fn a_fact_changed_since_the_question_is_kept() {
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    let ids = json!({ "drawer_ids": [mock_id(0), mock_id(1)] });
    let calls = [("memory_forget", ids)];
    rig.ask(AskOrigin::Cli, None, FORGET_ASK, &calls).await;
    rig.drawers.lock().expect("lock")[1].3 = "The locker is 57".into();
    assert_eq!(rig.yes().await, CHANGED);
    assert_eq!(rig.texts(), [GATE, "The locker is 57"]);
}

/// Why: #13600 — a yes works once, right after its question, in its own
/// thread. Any other yes is a normal message, which the model gets.
#[tokio::test]
async fn a_late_yes_a_second_yes_and_a_yes_in_another_thread_forget_nothing() {
    let cli = AskOrigin::Cli;
    // Late: another owner message came first.
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    rig.forget(0).await;
    rig.ask(cli, None, "Thanks, that helps.", &[]).await;
    assert_eq!(rig.ask(cli, None, "yes", &[]).await.1, 1, "a normal turn");
    assert_eq!(rig.texts(), [GATE, LOCKER]);

    // Another window thread, and another id.
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    rig.forget(0).await;
    assert_eq!(rig.ask(cli, Some("other"), "yes", &[]).await.1, 1);
    assert_eq!(rig.ask(cli, None, "yes wa-0000000000", &[]).await.1, 1);
    assert_eq!(rig.texts(), [GATE, LOCKER]);

    // Twice: a drawer with the same id and text is back, and stays.
    let rig = Rig::holding(&[GATE]).await;
    let row = rig.drawers.lock().expect("lock")[0].clone();
    rig.forget(0).await;
    rig.yes().await;
    rig.drawers.lock().expect("lock").push(row);
    assert_eq!(rig.ask(cli, None, "yes", &[]).await.1, 1);
    assert_eq!(rig.texts(), [GATE]);
}

/// Why: #13600 — only the owner's channel says yes: the same word from the MCP
/// surface, a plan, an event or an unverified console user forgets nothing.
#[tokio::test]
async fn a_yes_off_the_owner_channel_forgets_nothing() {
    use AskOrigin::{Chat, Event, Mcp, Plan};
    let rig = Rig::holding(&[GATE]).await;
    rig.forget(0).await;
    for origin in [Mcp, Plan, Event, Chat] {
        let (answer, ran) = rig.ask(origin, None, "yes", &[]).await;
        assert_eq!(ran, 1, "{origin:?}: {answer}");
        assert_eq!(rig.texts(), [GATE], "{origin:?}");
    }
}

/// Why: #13600 — a yes to a mail is the mail tool's, so the model gets it and
/// no memory is touched.
#[tokio::test]
async fn a_yes_to_a_mail_reaches_the_model_and_forgets_nothing() {
    let rig = Rig::holding(&[GATE]).await;
    propose(&rig.ctx(rig.turn("Email bob")), MAIL, &mail()).expect("proposed");
    log_owner_turn(rig.home.path(), None, "Email bob", "Shall I send it?");
    assert_eq!(rig.ask(AskOrigin::Cli, None, "yes", &[]).await.1, 1);
    assert_eq!(rig.texts(), [GATE]);
}

/// Why: #13600 — a newer proposal cancels the older one, so a forget in the
/// turn of a mail would have cancelled the mail the owner is about to approve.
#[tokio::test]
async fn a_mail_waiting_in_the_same_turn_is_not_cancelled() {
    let rig = Rig::holding(&[GATE]).await;
    let turn = rig.turn("Email bob and forget the gate code");
    let id = propose(&rig.ctx(turn.clone()), MAIL, &mail())
        .expect("proposed")
        .id;
    let calls = [pending_call(0)];
    let settling = settle("Okay.".into(), &rig.home, &turn, &calls);
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET.scope(socket, settling).await;
    assert_eq!(answer, format!("Okay.\n\n{ANOTHER_WAITS}"));
    let open = pending_in_turn(rig.home.path(), rig.home.id().as_str(), &turn);
    assert_eq!(open.expect("read").map(|a| a.id), Some(id));
    assert_eq!(rig.texts(), [GATE]);
}

/// Why: #13600 — a turn that is not the owner's cannot ask him; the fact stays
/// and no yes is offered.
#[tokio::test]
async fn a_turn_without_the_owners_words_asks_nothing_and_deletes_nothing() {
    let rig = Rig::holding(&[GATE]).await;
    let turn = AskTurn::current_or(String::new());
    let calls = [pending_call(0)];
    let settling = settle("Okay.".into(), &rig.home, &turn, &calls);
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET.scope(socket, settling).await;
    assert_eq!(answer, format!("Okay.\n\n{NOT_ASKED}"));
    assert_eq!(rig.texts(), [GATE]);
}

/// Why: #13600 — a memory the owner cannot read whole is not offered.
#[tokio::test]
async fn a_memory_too_long_to_show_is_not_offered() {
    let rig = Rig::holding(&["x".repeat(1001).as_str()]).await;
    let answer = rig.forget(0).await;
    assert_eq!(answer, format!("Okay.\n\n{TOO_LONG}"));
    assert_eq!(rig.texts().len(), 1);
}

/// Why: #13600 — the verified console owner's typed yes is enough for a memory
/// change: the shown fact goes with no prompt, also where one would be
/// declined or is not available. A second yes is a normal message; a drawer
/// with the same id and text is back by then, and stays.
#[tokio::test]
async fn a_typed_console_yes_is_enough_and_works_once() {
    for outcome in [
        PresenceOutcome::Declined("cancelled".into()),
        PresenceOutcome::Unavailable("no GUI session".into()),
    ] {
        let rig = Rig::holding(&[GATE]).await;
        let row = rig.drawers.lock().expect("lock")[0].clone();
        let fake = Arc::new(FakeTouchId::new(outcome));
        let _installed = install(rig.home.path(), &fake);
        let owner = AskOrigin::ChatOwner;
        let calls = [("memory_forget", json!({ "drawer_id": mock_id(0) }))];
        rig.ask(owner, None, FORGET_ASK, &calls).await;
        assert_eq!(rig.texts(), [GATE], "a question deletes nothing");
        let (answer, ran) = rig.ask(owner, None, "yes", &[]).await;
        assert_eq!((answer, ran), (format!("{FORGOTTEN}\n- {GATE}"), 0));
        assert!(rig.texts().is_empty());

        rig.drawers.lock().expect("lock").push(row);
        assert_eq!(rig.ask(owner, None, "yes", &[]).await.1, 1);
        assert_eq!(rig.texts(), [GATE]);
        assert!(fake.asked().is_empty(), "{:?}", fake.asked());
    }
}

/// Why: #14811 — the decision fails closed: the console owner's yes with no
/// typed mark, as an older app sends it, goes to the Touch ID step, which
/// refuses here, so the shown fact stays and no model runs.
#[tokio::test]
async fn an_unmarked_chat_yes_to_a_memory_change_forgets_nothing() {
    let rig = Rig::holding(&[GATE]).await;
    let fake = Arc::new(FakeTouchId::new(PresenceOutcome::Declined(
        "cancelled".into(),
    )));
    let _installed = install(rig.home.path(), &fake);
    let owner = AskOrigin::ChatOwner;
    let calls = [("memory_forget", json!({ "drawer_id": mock_id(0) }))];
    rig.ask(owner, None, FORGET_ASK, &calls).await;
    let llm = Arc::new(Scripted::new(Vec::new()));
    let unmarked = AskEngine::new(rig.home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_origin(Some(owner));
    let answer = TEST_SOCKET
        .scope(rig.daemon.socket().to_path_buf(), unmarked.ask("yes"))
        .await
        .expect("the yes is answered");
    assert!(!answer.contains(FORGOTTEN), "{answer}");
    assert!(llm.requests().is_empty(), "a model ran: {answer}");
    assert_eq!(rig.texts(), [GATE], "an unmarked yes forgot the fact");
}

/// Why: #13600 — with the memory service down the yes forgets nothing, is not
/// used up in silence, and the reply claims no success.
#[tokio::test]
async fn a_yes_with_the_memory_service_down_says_nothing_was_forgotten() {
    let rig = Rig::holding(&[GATE]).await;
    rig.forget(0).await;
    let nowhere = Path::new("/nonexistent/trusty-memory.sock");
    let answer = say_yes(&rig.tmp, &rig.home, nowhere).await;
    assert_eq!(answer, NOTHING_FORGOTTEN);
    assert_eq!(rig.texts(), [GATE]);
}

/// Why: #13600 — a question that cannot be read back is no permission, and a
/// model that gets the bare yes could claim success.
#[tokio::test]
async fn an_unreadable_store_forgets_nothing_and_says_so() {
    let rig = Rig::holding(&[GATE]).await;
    rig.forget(0).await;
    std::fs::write(store_path(rig.home.path()), "not json\nnor this\n").expect("corrupt");
    assert_eq!(rig.yes().await, UNREAD_APPROVAL);
    assert_eq!(rig.texts(), [GATE]);
}

/// Asserts that `rig`'s owner says yes and nothing changes: the reply says the
/// yes could not be used, the daemon still holds `held`, and the question is
/// not used up.
async fn assert_yes_not_used(rig: &Rig, held: &[(String, String)]) {
    let answer = rig.yes().await;
    assert!(answer.contains("couldn't use that yes"), "{answer}");
    assert!(answer.contains("nothing was forgotten"), "{answer}");
    assert!(!answer.contains(FORGOTTEN), "{answer}");
    assert_eq!(rows(&rig.drawers), held);
    let store = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    assert!(!store.contains("\"consumed\""), "{store}");
}

/// Why: #13600 — the account of a memory change is the palace it was asked
/// about. The own palace changes before the yes, and the new one holds the
/// same id and text, so only the account check can stop the delete.
#[tokio::test]
async fn a_yes_for_another_account_changes_nothing() {
    let rig = Rig::holding(&[GATE]).await;
    rig.forget(0).await;
    let row = ("moved".to_string(), mock_id(0), None, GATE.to_string());
    rig.drawers.lock().expect("lock").push(row);
    std::fs::write(rig.home.config_path(), "[memory]\npalace = \"moved\"\n").expect("config");
    assert_eq!(own_palace_of(&rig.home).as_deref(), Ok("moved"));
    let held = rows(&rig.drawers);
    assert_eq!(held.len(), 2);
    assert_yes_not_used(&rig, &held).await;
}

/// Why: #13600 — the yes binds the hash of the payload. The stored payload is
/// changed to name another memory, which the daemon does hold with that text,
/// so only the hash check can stop the delete.
#[tokio::test]
async fn a_yes_against_a_changed_payload_changes_nothing() {
    let rig = Rig::holding(&[GATE, LOCKER]).await;
    rig.forget(0).await;
    let path = store_path(rig.home.path());
    let store = std::fs::read_to_string(&path).expect("store");
    let mut line: Value = serde_json::from_str(store.trim_end()).expect("one line");
    line["payload"] = json!({"forget": [{"id": mock_id(1), "text": LOCKER}]});
    std::fs::write(&path, format!("{line}\n")).expect("changed");
    let held = rows(&rig.drawers);
    assert_yes_not_used(&rig, &held).await;
}

/// The owner's terminal ask, [`remember_words`] of its one call, in a new
/// thread file from `origin`, whose model makes one call of `tool` with `args`.
/// Asserts that no question is stored or asked, and that the answer sends the
/// owner to the chat.
async fn ask_in_thread_file(rig: &Rig, origin: Origin, tool: &str, args: Value) {
    let words = remember_words(&[(tool, args.clone())]);
    let llm = Arc::new(Scripted::new(vec![tool_call(tool, args), text("Okay.")]));
    let engine = AskEngine::new(rig.home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_thread(Some(ThreadRef {
            origin,
            key: "k-1".into(),
        }))
        .with_origin(Some(AskOrigin::Cli));
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET
        .scope(socket, engine.ask(&words))
        .await
        .expect("the ask answers");
    assert_eq!(llm.requests().len(), 2, "the tool was called: {answer}");
    assert!(answer.contains("Nothing was forgotten"), "{answer}");
    assert!(answer.contains("the old memory stays as it is"), "{answer}");
    assert!(answer.contains("ask me in the chat"), "{answer}");
    let lower = answer.to_lowercase();
    assert!(!lower.contains("reply yes"), "{answer}");
    assert!(!lower.contains("pending action"), "{answer}");
    let store = std::fs::read_to_string(store_path(rig.home.path())).unwrap_or_default();
    assert!(!store.contains(CHANGE_KIND), "{store}");
}

/// Why: #13600 — a thread file holds one turn, so a yes can never follow a
/// question in it. A forget of one memory there asks nothing and deletes
/// nothing, whoever started the thread.
#[tokio::test]
async fn a_forget_of_one_memory_in_a_thread_file_asks_for_no_yes() {
    for origin in [Origin::Owner, Origin::Branch, Origin::Task] {
        let rig = Rig::holding(&[GATE, LOCKER]).await;
        let args = json!({ "drawer_id": mock_id(0) });
        ask_in_thread_file(&rig, origin, "memory_forget", args).await;
        assert_eq!(rig.texts(), [GATE, LOCKER], "{origin:?}");
    }
}

/// Why: #13600 — a correction in a thread file still saves the new fact; the
/// old one stays, and the owner is told so.
#[tokio::test]
async fn a_correction_in_a_thread_file_saves_and_keeps_the_old_fact() {
    let rig = Rig::holding(&[LOCKER]).await;
    let args = json!({"text": "The locker is 57", "replaces": [mock_id(0)]});
    ask_in_thread_file(&rig, Origin::Owner, "memory_remember", args).await;
    assert_eq!(rig.texts(), [LOCKER, "The locker is 57"]);
}

/// The `proposed` line as a build before #13600 declares it.
#[derive(Debug, Deserialize)]
#[serde(tag = "rec", rename_all = "snake_case")]
enum OlderRecord {
    Proposed { v: u32, kind: String },
}

/// Why: #13600 — the stored payload must break neither direction: a line
/// without it, as every older one is, still proposes and grants, and an older
/// reader takes a line with it at the same record version.
#[tokio::test]
async fn store_lines_with_and_without_a_payload_both_read() {
    let rig = Rig::holding(&[GATE]).await;
    let ctx = rig.ctx(rig.turn("Email bob"));
    let id = propose(&ctx, MAIL, &mail()).expect("proposed").id;
    log_owner_turn(rig.home.path(), None, "Email bob", "Shall I send it?");
    let path = store_path(rig.home.path());
    let store = std::fs::read_to_string(&path).expect("store");
    let mut older: Value = serde_json::from_str(store.trim_end()).expect("one line");
    let fields = older.as_object_mut().expect("a line");
    assert_eq!(fields.remove("payload"), Some(mail()));
    std::fs::write(&path, format!("{older}\n")).expect("an older line");
    let yes = rig.ctx(rig.turn("yes"));
    approval::permission(&yes, MAIL, &id, &mail()).expect("an older line grants");

    rig.forget(0).await;
    let store = std::fs::read_to_string(&path).expect("store");
    let line = store.lines().last().expect("a line");
    let new: Value = serde_json::from_str(line).expect("json");
    let shown = json!({"forget": [{"id": mock_id(0), "text": GATE}]});
    assert_eq!(new["payload"], shown, "{line}");
    let OlderRecord::Proposed { v, kind } = serde_json::from_str(line).expect("an older reader");
    assert_eq!((v, kind.as_str()), (1, CHANGE_KIND));
}

/// Why: #14811 — a spoken yes is no approval. As the daemon runs it (`chat`,
/// marked spoken) it forgets nothing, runs no model, says how to approve and
/// is logged as `chat`; the typed yes after it still forgets the row.
#[tokio::test]
async fn a_spoken_yes_to_a_memory_change_forgets_nothing() {
    use crate::ask::spoken::SPOKEN_YES_REPLY;

    let rig = Rig::holding(&[GATE, LOCKER]).await;
    rig.forget(0).await;
    let llm = Arc::new(Scripted::new(Vec::new()));
    let engine = AskEngine::new(rig.home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_origin(Some(AskOrigin::Chat))
        .with_input(Some(TurnInput::Spoken));
    let answer = TEST_SOCKET
        .scope(rig.daemon.socket().to_path_buf(), engine.ask("yes"))
        .await
        .expect("the spoken yes is answered");
    assert_eq!(answer, SPOKEN_YES_REPLY);
    assert!(llm.requests().is_empty(), "a model ran: {answer}");
    assert_eq!(rig.texts(), [GATE, LOCKER]);
    let turns = TurnLog::for_home(&rig.home).read().expect("log");
    let last = turns.last().expect("a turn");
    assert_eq!(
        (last.question.as_str(), last.origin),
        ("yes", Some(AskOrigin::Chat))
    );

    let typed = rig.yes().await;
    assert_eq!(typed, format!("{FORGOTTEN}\n- {GATE}"));
    assert_eq!(rig.texts(), [LOCKER]);
}
