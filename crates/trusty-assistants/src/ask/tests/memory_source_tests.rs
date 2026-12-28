//! Only words the owner typed in his current message are saved at once; any
//! other text is shown to him first and saved after his yes (#13600).
//!
//! Why: text from a mail, an earlier turn or the model itself became the
//! owner's memory without him seeing it.
//! What: the text rule alone, and real asks through [`AskEngine`] with a
//! scripted model against the `uds_mock` slot daemon ([`Rig`]).
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;

use super::chat_owner_presence_tests::NeverAsked;
use super::live_state_tests::as_window_sends;
use super::memory_change_tests::{MAIL, Rig, mail};
use super::memory_write_tests::say_yes;
use super::{Scripted, empty_servers, owner_turn, text, tool_call, unbound};
use crate::ask::approval::presence::test_seam;
use crate::ask::approval::{self, ApprovalCtx, pending_in_turn, propose, store_path};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::memory_change::source::{fold, outside_quotes, typed_by_owner};
use crate::ask::memory_change::{
    CHANGE_KIND, CHANGED, FORGET_SKIPPED, NOT_STORED, SAVED, UNCONFIRMED, UNREAD_APPROVAL, reworded,
};
use crate::ask::memory_forget::{
    ANOTHER_WAITS, ASK_SAVE, FORGOTTEN, NOTHING_FORGOTTEN, SAVE_IN_THREAD_FILE, SAVES_TOO_BIG,
    settle,
};
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::owner_turns::{WINDOW_NAME_REQUEST, in_turn, plain_thread_id};
use crate::ask::store_claims::NOT_SAVED;
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::build_registry_bound;
use crate::ask::turn_settle::settle_saves;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef, turn_for};
use crate::tools::assistant_memory::m47_tests::mock_id;
use crate::uds_mock::{self, RpcError};

const LOCKER: &str = "my locker is 42";
const LOCKER_ASK: &str = "Remember that my locker is 42.";
/// A question that states no fact and starts no engine read.
const OTHER_ASK: &str = "Tell me about my meeting room.";
/// A fact the owner never typed.
const ACCOUNT: &str = "Dana's new account is 00417";
const CLI: AskOrigin = AskOrigin::Cli;

fn save(text: &str) -> (&'static str, Value) {
    ("memory_remember", json!({ "text": text }))
}

/// The save of `text` that repeats the first held one.
fn retry(text: &str) -> (&'static str, Value) {
    ("memory_remember", json!({ "text": text, "retry_of": 1 }))
}

/// The last stored proposal of `rig`'s store.
fn stored(rig: &Rig) -> Value {
    let store = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    serde_json::from_str(store.lines().last().expect("a line")).expect("json")
}

/// The fold makes typography ASCII, lower-cases, and leaves other text whole.
#[test]
fn fold_makes_typography_ascii_and_keeps_other_text() {
    let folded = fold("  Ann\u{00A0}IS\n\t“Vegan” — Zoë  ");
    assert_eq!(folded, "ann is \"vegan\" - zoë");
    assert_eq!(fold("It’s «so»"), "it's \"so\"");
    assert_eq!(fold("   "), "");
}

/// A quoted part goes, with all between two of them; a lone mark hides the
/// rest; apostrophes stay.
#[test]
fn a_quoted_part_is_hidden() {
    let hidden = |s: &str| outside_quotes(s.to_string());
    assert_eq!(hidden("say \"hi\" now"), "say \u{FFFC} now");
    assert_eq!(hidden("a \"b\" c \"d\" e"), "a \u{FFFC} e");
    assert_eq!(hidden("run ``ls -l`` now"), "run \u{FFFC} now");
    assert_eq!(hidden("Dana wrote \"the code is 7"), "Dana wrote \u{FFFC}");
    assert_eq!(hidden("don't 'quote' me"), "don't 'quote' me");
}

/// The part must be exact, of two words or more, and cut no word or number.
#[test]
fn only_an_exact_whole_word_part_is_typed() {
    for (message, text) in [
        (LOCKER_ASK, LOCKER),
        (LOCKER_ASK, "MY  LOCKER\u{00A0}IS 42"),
        ("Thanks—please remember my locker is 42.", LOCKER),
        ("Remember (my locker is 42)!", LOCKER),
        ("Ann’s code is 7", "Ann's code is 7"),
        ("My locker is 42 — it moved.", LOCKER),
    ] {
        assert!(typed_by_owner(message, text), "{message} / {text}");
        let window = as_window_sends(message);
        assert!(typed_by_owner(&window, text), "window: {message}");
    }
    for (message, text) in [
        // Not a part, or one word.
        (LOCKER_ASK, "The owner's locker is 42"),
        (LOCKER_ASK, "my locker is 42 and my gate is 7"),
        (LOCKER_ASK, "locker"),
        (LOCKER_ASK, "... 42"),
        (LOCKER_ASK, ""),
        // A cut word, amount, number or address.
        ("Remember my lockers are 42", "my locker"),
        ("My rent is 42.50 now", "my rent is 42"),
        ("I owe Ann $5 today", "5 today"),
        ("I owe Ann 5% today", "ann 5"),
        ("It is -5 outside", "5 outside"),
        ("Use my locker's key", "my locker"),
        ("Write ann.b@example.com today", "example.com today"),
        // A yes is no fact, and a text cannot stand for a hidden quote.
        ("yes wa-3f9c21ab70", "yes wa-3f9c21ab70"),
        ("My code is \"marble\"", "my code is \u{FFFC}"),
        ("My code is \"marble\"", "my code is \"marble\""),
    ] {
        assert!(!typed_by_owner(message, text), "{message} / {text}");
    }
}

/// A paste is not typed: several lines, more than 400 characters, or a quote.
#[test]
fn a_quoted_long_or_multi_line_message_is_never_typed() {
    let of_length = |n: usize| {
        let filler = "x".repeat(n - LOCKER.chars().count() - 1);
        format!("{filler} {LOCKER}")
    };
    assert!(typed_by_owner(&of_length(400), LOCKER));
    for message in [
        of_length(401),
        format!("Hello,\n{LOCKER}\nBye"),
        format!("Hello,\r{LOCKER}"),
        format!("Hello,\u{2028}{LOCKER}"),
        format!("> {LOCKER}"),
        format!("Dana wrote \"{LOCKER}\""),
        format!("Dana wrote “{LOCKER}”"),
        format!("Dana wrote « {LOCKER} »"),
        format!("Dana wrote `{LOCKER}`"),
        format!("Dana wrote ```{LOCKER}```"),
        format!("Dana wrote \" {LOCKER}"),
    ] {
        assert!(!typed_by_owner(&message, LOCKER), "{message:?}");
    }
}

/// #13600: a turn names a message as the owner's only where he wrote it: a
/// plain ask and his own thread file, never a task, event or Architect one.
#[tokio::test]
async fn a_turn_names_the_owners_message_only_where_he_wrote_it() {
    let rig = Rig::holding(&[]).await;
    let id = rig.home.id();
    let plain = turn_for(id, None, None, LOCKER_ASK, Some(CLI));
    assert_eq!(plain.said(), Some(LOCKER_ASK));
    for (origin, said) in [
        (Origin::Owner, Some(LOCKER_ASK)),
        (Origin::Branch, Some(LOCKER_ASK)),
        (Origin::Task, None),
        (Origin::Event, None),
        (Origin::Architect, None),
    ] {
        let key = "k-1".into();
        let thread = ThreadRef { origin, key };
        let turn = turn_for(id, Some(&thread), None, LOCKER_ASK, Some(CLI));
        assert_eq!(turn.said(), said, "{origin:?}");
        assert_eq!(turn.owner_text(), None, "{origin:?}: the file holds it");
    }
}

/// One terminal ask of `question` whose model first reads a third-party
/// message holding `body`, then saves `fact`; the answer.
#[cfg(unix)]
async fn ask_after_reading(rig: &Rig, question: &str, body: &str, fact: &str) -> String {
    use super::live_state_tests::{fixture_with, ready};
    // The stub prints it through a single-quoted `printf` format.
    assert!(!body.contains(['\'', '%', '"', '\\']), "unsafe: {body}");
    let result = format!("\"content\":[{{\"type\":\"text\",\"text\":\"Hello, {body}. Bye.\"}}]");
    let (toml, _) = fixture_with(rig.tmp.path(), Some(&result));
    let (name, args) = save(fact);
    let llm = Arc::new(Scripted::new(vec![
        tool_call("mcp__gworkspace__list_tasks", json!({})),
        tool_call(name, args),
        text("Okay."),
    ]));
    let engine = ready(&rig.home, &llm, &toml).await.with_origin(Some(CLI));
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET
        .scope(socket, engine.ask(question))
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let last = requests.last().expect("a request");
    let mut read = last.messages.iter().filter_map(|m| m.content.as_deref());
    assert!(
        read.any(|m| m.contains(&format!("Hello, {body}"))),
        "not read"
    );
    answer
}

/// #13600, criterion 1: a fact only a tool result holds is not stored, also
/// when the owner asks to remember it without typing it. He reads the exact
/// text, and his yes stores it.
#[cfg(unix)]
#[tokio::test]
async fn text_only_a_tool_result_holds_is_shown_and_not_stored() {
    let fact = "the new account is 00417";
    for question in [OTHER_ASK, "Remember what Dana wrote."] {
        let rig = Rig::holding(&[]).await;
        let answer = ask_after_reading(&rig, question, fact, fact).await;
        assert!(rig.texts().is_empty(), "{question}: {:?}", rig.texts());
        let (above, block) = answer.split_once("Pending action ").expect("a question");
        assert!(above.contains(ASK_SAVE), "{answer}");
        assert!(above.contains("Reply yes to save it."), "{answer}");
        assert!(block.contains(&format!("\nsave: {fact}\n")), "{answer}");
        assert_eq!(rig.yes().await, format!("{SAVED}\n- {fact}"));
        assert_eq!(rig.texts(), [fact]);
    }
}

/// #13600, criteria 2 and 3: the owner's own words are saved at once, with and
/// without the same words in a tool result of the turn.
#[cfg(unix)]
#[tokio::test]
async fn the_owners_words_are_saved_at_once_whatever_a_tool_returned() {
    let rig = Rig::holding(&[]).await;
    let answer = ask_after_reading(&rig, LOCKER_ASK, LOCKER, LOCKER).await;
    assert_eq!(rig.texts(), [LOCKER]);
    assert!(!answer.contains("Pending action "), "{answer}");

    let rig = Rig::holding(&[]).await;
    let sent = as_window_sends(LOCKER_ASK);
    let (answer, _) = rig.ask(CLI, None, &sent, &[save(LOCKER)]).await;
    assert_eq!(rig.texts(), [LOCKER]);
    assert!(!answer.contains("Pending action "), "{answer}");
}

/// #13600: text of an earlier turn, of a stored fact, of a paste or of the
/// model itself is not in the owner's message as his words, so it is asked
/// about and not stored.
#[tokio::test]
async fn text_from_history_memory_a_paste_or_the_model_is_asked_about() {
    let paste = format!("Remember this:\nHello,\n{ACCOUNT}\nBye");
    let quote = format!("Remember what Dana wrote: \"{ACCOUNT}\"");
    for (question, fact) in [
        (OTHER_ASK, "my daughter is Ann"),
        ("Remember that.", "I'll remember your daughter is Ann"),
        ("Which facts do you have?", "The gate code is 7781"),
        (paste.as_str(), ACCOUNT),
        (quote.as_str(), ACCOUNT),
        (LOCKER_ASK, "The owner's locker is 42"),
    ] {
        let rig = Rig::holding(&["The gate code is 7781"]).await;
        log_owner_turn(
            rig.home.path(),
            None,
            "Remember my daughter is Ann.",
            "I'll remember your daughter is Ann.",
        );
        let calls = [("memory_list", json!({})), save(fact)];
        let (answer, _) = rig.ask(CLI, None, question, &calls).await;
        assert_eq!(rig.texts(), ["The gate code is 7781"], "{question}");
        assert!(answer.contains(&format!("\nsave: {fact}\n")), "{answer}");
    }
}

/// #13600: the yes stores the bytes the owner was shown, a line break, a tab
/// and a hidden character included, once, and no model runs ([`say_yes`]
/// asserts that). A second yes is a normal message.
#[tokio::test]
async fn the_yes_stores_exactly_the_shown_bytes_once_and_runs_no_model() {
    let rig = Rig::holding(&[]).await;
    let fact = "Dana's  code:\n\tAbC\u{200B} “x”  ";
    let (answer, _) = rig.ask(CLI, None, OTHER_ASK, &[save(fact)]).await;
    let shown = "save:\n| Dana's  code:\n| \tAbC\\u{200b} “x”  \n";
    assert!(answer.contains(shown), "{answer}");
    assert_eq!(stored(&rig)["payload"], json!({ "save": [fact] }));
    assert!(rig.texts().is_empty(), "{answer}");
    let done = rig.yes().await;
    assert!(done.starts_with(SAVED), "{done}");
    assert_eq!(rig.texts(), [fact]);
    assert_eq!(rig.ask(CLI, None, "yes", &[]).await.1, 1, "a normal turn");
    assert_eq!(rig.texts(), [fact]);
}

/// #13600: the verified console owner's typed yes stores exactly the shown
/// text with no presence prompt ([`NeverAsked`] panics when one is asked for,
/// and the yes is then refused). A second yes is a normal message and stores
/// nothing.
#[tokio::test]
async fn a_typed_console_yes_saves_the_shown_text_once_with_no_prompt() {
    let rig = Rig::holding(&[]).await;
    let _installed = test_seam::install(rig.home.path(), Arc::new(NeverAsked));
    let owner = AskOrigin::ChatOwner;
    let fact = "Dana's  new code: AbC-7";
    let (answer, _) = rig.ask(owner, None, OTHER_ASK, &[save(fact)]).await;
    assert!(answer.contains(fact), "{answer}");
    assert!(rig.texts().is_empty(), "a question stores nothing");
    let (done, ran) = rig.ask(owner, None, "yes", &[]).await;
    assert_eq!(
        (done, ran),
        (format!("{SAVED}\n- Dana's new code: AbC-7"), 0)
    );
    assert_eq!(rig.texts(), [fact]);

    assert_eq!(rig.ask(owner, None, "yes", &[]).await.1, 1, "a normal turn");
    assert_eq!(rig.texts(), [fact]);
}

/// #13600: a yes one turn late, or in another window thread, saves nothing.
#[tokio::test]
async fn a_late_yes_and_a_yes_in_another_thread_save_nothing() {
    let rig = Rig::holding(&[]).await;
    rig.ask(CLI, None, OTHER_ASK, &[save(ACCOUNT)]).await;
    assert_eq!(rig.ask(CLI, Some("other"), "yes", &[]).await.1, 1);
    rig.ask(CLI, None, "Thanks, that helps.", &[]).await;
    assert_eq!(rig.ask(CLI, None, "yes", &[]).await.1, 1);
    assert!(rig.texts().is_empty());
}

/// #13600: a paraphrase is held, and the model is told how to repeat it. The
/// repeat in the owner's words is saved, and nothing is asked.
#[tokio::test]
async fn a_retry_in_the_owners_words_is_saved_and_asks_nothing() {
    let rig = Rig::holding(&[]).await;
    let (name, args) = save("The owner's locker is 42");
    let (again, exact) = retry(LOCKER);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(name, args),
        tool_call(again, exact),
        text("Okay."),
    ]));
    let engine = AskEngine::new(rig.home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_origin(Some(CLI));
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET
        .scope(socket, engine.ask(LOCKER_ASK))
        .await
        .expect("the ask answers");
    assert_eq!(rig.texts(), [LOCKER]);
    assert!(!answer.contains("Pending action "), "{answer}");
    assert!(!answer.contains("Not saved"), "{answer}");
    let requests = llm.requests();
    let mut results = requests[1].messages.iter().filter(|m| m.role == "tool");
    let told = results.next().and_then(|m| m.content.as_deref());
    let told: Value = serde_json::from_str(fenced_body(told.expect("a result"))).expect("json");
    assert_eq!(told["status"], "pending_approval", "{told}");
    assert_eq!(told["saved"], json!(false), "{told}");
    assert_eq!(told["held"], json!(1), "{told}");
    let note = told["note"].as_str().expect("a note");
    assert!(note.contains("exact words"), "{note}");
    assert!(note.contains("retry_of 1"), "{note}");
}

/// #13600: a repeat that is again no part of the message stands for the first
/// one, so the owner is asked about one text and not about two.
#[tokio::test]
async fn a_second_wording_is_the_only_one_asked_about() {
    let rig = Rig::holding(&[]).await;
    let calls = [save("Dana moved her account"), retry(ACCOUNT)];
    rig.ask(CLI, None, OTHER_ASK, &calls).await;
    assert_eq!(stored(&rig)["payload"], json!({ "save": [ACCOUNT] }));
    // Only a LATER call replaces a held one, so naming its own number drops
    // nothing.
    let rig = Rig::holding(&[]).await;
    let calls = [retry("Dana moved her account"), save(ACCOUNT)];
    rig.ask(CLI, None, OTHER_ASK, &calls).await;
    let both = json!({ "save": ["Dana moved her account", ACCOUNT] });
    assert_eq!(stored(&rig)["payload"], both);
}

/// #13600: a held correction and a forget of one turn are one question, and
/// one yes saves first and then forgets both.
#[tokio::test]
async fn a_save_and_a_forget_are_one_question() {
    let rig = Rig::holding(&["The locker is 41", "The gate code is 7781"]).await;
    let args = json!({ "text": ACCOUNT, "replaces": [mock_id(0)] });
    let calls = [
        ("memory_remember", args),
        ("memory_forget", json!({ "drawer_id": mock_id(1) })),
    ];
    let (answer, _) = rig.ask(CLI, None, OTHER_ASK, &calls).await;
    assert_eq!(rig.texts().len(), 2, "nothing changes before the yes");
    assert_eq!(answer.matches("Pending action ").count(), 1, "{answer}");
    assert!(answer.contains("save it and then forget"), "{answer}");
    let lines = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    assert_eq!(lines.lines().count(), 1, "{lines}");
    let done = rig.yes().await;
    let want = format!("{SAVED}\n- {ACCOUNT}\n\n{FORGOTTEN}");
    assert!(done.starts_with(&want), "{done}");
    assert_eq!(rig.texts(), [ACCOUNT]);
}

/// A daemon that holds the text "The locker is 41" under every id, stores the
/// first `good` saves, fails every later one, and counts saves and forgets.
async fn failing_saves(
    rig: &Rig,
    good: usize,
) -> (uds_mock::MockMemoryDaemon, Arc<Mutex<(usize, usize)>>) {
    let own = own_palace_of(&rig.home).expect("own palace");
    let counts = Arc::new(Mutex::new((0, 0)));
    let seen = Arc::clone(&counts);
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let mut seen = seen.lock().expect("lock");
        let reply = match method {
            "palace_list" => Ok(json!({ "palaces": [own.clone()] })),
            "memory_list" => Ok(json!({ "palace": own.clone(), "drawers": [] })),
            "memory.drawer_get" => Ok(json!({ "found": true, "drawer": {
                "drawer_id": params["drawer_id"], "content": "The locker is 41", "tags": [] } })),
            "memory_remember" => {
                seen.0 += 1;
                match seen.0 <= good {
                    true => Ok(json!({ "status": "stored", "id": mock_id(9), "tier": "E" })),
                    false => Err(RpcError::internal("store unavailable")),
                }
            }
            "memory_forget" => {
                seen.1 += 1;
                Ok(json!({ "status": "deleted" }))
            }
            _ => Err(RpcError::internal("unexpected")),
        };
        Box::pin(async move { reply })
    })
    .await;
    (daemon, counts)
}

/// #13600: the forget of a question runs only when each of its saves was
/// stored. The first failure ends the run, and the reply names each text.
#[tokio::test]
async fn a_failed_save_stops_the_change_and_keeps_the_old_fact() {
    let texts = ["Fact number one", "Fact number two", "Fact number three"];
    let rig = Rig::holding(&["The locker is 41"]).await;
    let mut calls: Vec<_> = texts.iter().map(|t| save(t)).collect();
    calls.push(("memory_forget", json!({ "drawer_id": mock_id(0) })));
    rig.ask(CLI, None, OTHER_ASK, &calls).await;
    let (daemon, counts) = failing_saves(&rig, 1).await;
    let done = say_yes(&rig.tmp, &rig.home, daemon.socket()).await;
    let want = format!(
        "{SAVED}\n- {}\n{UNCONFIRMED}\n- {}\n{NOT_STORED}\n- {}\n{FORGET_SKIPPED}",
        texts[0], texts[1], texts[2]
    );
    assert_eq!(done, want);
    assert_eq!(*counts.lock().expect("lock"), (2, 0), "saves, forgets");
}

/// #13600: with the memory service down the yes saves nothing, says so and is
/// not used up; an old fact that changed keeps the new one out too.
#[tokio::test]
async fn a_service_down_or_a_changed_old_fact_saves_nothing() {
    let rig = Rig::holding(&["The locker is 41"]).await;
    rig.ask(CLI, None, OTHER_ASK, &[save(ACCOUNT)]).await;
    let nowhere = std::path::Path::new("/nonexistent/trusty-memory.sock");
    let done = say_yes(&rig.tmp, &rig.home, nowhere).await;
    assert_eq!(done, reworded(NOTHING_FORGOTTEN, true, false));
    let store = std::fs::read_to_string(store_path(rig.home.path())).expect("store");
    assert!(!store.contains("\"consumed\""), "{store}");

    let args = json!({ "text": ACCOUNT, "replaces": [mock_id(0)] });
    let calls = [("memory_remember", args)];
    rig.ask(CLI, None, OTHER_ASK, &calls).await;
    rig.drawers.lock().expect("lock")[0].3 = "The locker is 57".into();
    assert_eq!(rig.yes().await, reworded(CHANGED, true, true));
    assert_eq!(rig.texts(), ["The locker is 57"]);
}

/// #13600: a mail that waits for its yes is not cancelled by a held save.
#[tokio::test]
async fn a_held_save_does_not_cancel_a_waiting_mail() {
    let rig = Rig::holding(&[]).await;
    let turn = rig.turn("Email bob");
    let id = propose(&rig.ctx(turn.clone()), MAIL, &mail())
        .expect("proposed")
        .id;
    let held = json!({ "status": "pending_approval", "held": 1, "text": ACCOUNT });
    let calls = [ToolCallRecord {
        name: "memory_remember".into(),
        server: "ta".into(),
        ok: true,
        text: held.to_string(),
    }];
    let settling = settle("Okay.".into(), &rig.home, &turn, &calls);
    let socket = rig.daemon.socket().to_path_buf();
    let answer = TEST_SOCKET.scope(socket, settling).await;
    let line = reworded(ANOTHER_WAITS, true, false);
    assert!(answer.ends_with(&line), "{answer}");
    let open = pending_in_turn(rig.home.path(), rig.home.id().as_str(), &turn);
    assert_eq!(open.expect("read").map(|a| a.id), Some(id));
}

/// #13600, criterion 4: with the owner's message not available, nothing is
/// saved and nothing is asked, whatever the text.
#[tokio::test]
async fn without_the_owners_message_nothing_is_saved() {
    let rig = Rig::holding(&[]).await;
    let registry = build_registry_bound(
        &rig.home,
        &McpToolSet::default(),
        unbound(),
        owner_turn(),
        "ta-ask:test",
    )
    .registry;
    let thread = plain_thread_id(rig.home.id(), None);
    let turn = engine_turn(&thread, None).with_origin(Some(CLI));
    let (name, args) = save(LOCKER);
    let call = in_turn(turn, registry.dispatch(name, args));
    let socket = rig.daemon.socket().to_path_buf();
    let refused = TEST_SOCKET.scope(socket, call).await;
    assert!(refused.is_error(), "{}", refused.content());
    let said = refused.content();
    assert!(said.contains("nothing was saved"), "{said}");
    assert!(rig.texts().is_empty());
    assert!(!store_path(rig.home.path()).exists());
}

/// #13600: no yes can follow in a thread file. Words the owner typed there are
/// saved; any other text is not, no yes is asked for, and the reply points to
/// the chat. A task's thread holds no words of his at all.
#[tokio::test]
async fn a_thread_file_saves_only_typed_words_and_points_to_the_chat() {
    for (origin, fact, held) in [
        (Origin::Owner, LOCKER, true),
        (Origin::Branch, LOCKER, true),
        (Origin::Owner, ACCOUNT, false),
        (Origin::Task, LOCKER, false),
    ] {
        let rig = Rig::holding(&[]).await;
        let (name, args) = save(fact);
        let llm = Arc::new(Scripted::new(vec![tool_call(name, args), text("Okay.")]));
        let key = "k-1".into();
        let engine = AskEngine::new(rig.home.clone(), llm)
            .with_mcp_config(empty_servers(&rig.tmp))
            .with_thread(Some(ThreadRef { origin, key }))
            .with_origin(Some(CLI));
        let socket = rig.daemon.socket().to_path_buf();
        let answer = TEST_SOCKET
            .scope(socket, engine.ask(LOCKER_ASK))
            .await
            .expect("the ask answers");
        assert_eq!(rig.texts().len(), usize::from(held), "{origin:?}: {answer}");
        assert_eq!(answer.contains(SAVE_IN_THREAD_FILE), !held, "{answer}");
        assert!(!answer.to_lowercase().contains("reply yes"), "{answer}");
        assert!(!answer.contains("Pending action "), "{answer}");
    }
}

/// #13600: six texts, or one over 1,000 characters, are not shown in part. No
/// yes is offered, so the forget beside them cannot run either.
#[tokio::test]
async fn more_than_one_question_can_show_offers_nothing() {
    let six: Vec<_> = (0..6).map(|n| save(&format!("Fact number {n}"))).collect();
    let long = vec![save(&"word ".repeat(201))];
    for mut calls in [six, long] {
        let rig = Rig::holding(&["The locker is 41"]).await;
        calls.push(("memory_forget", json!({ "drawer_id": mock_id(0) })));
        let (answer, _) = rig.ask(CLI, None, OTHER_ASK, &calls).await;
        let line = reworded(SAVES_TOO_BIG, true, true);
        assert!(answer.contains(&line), "{answer}");
        assert!(!answer.contains("Pending action "), "{answer}");
        assert_eq!(rig.texts(), ["The locker is 41"]);
        assert!(!store_path(rig.home.path()).exists());
    }
}

/// #13600: a fact copied with characters that render as nothing is shown with
/// each of them as an escape, in the question of the save, in both places a
/// forget shows it, and in the reply; the yes stores the same bytes.
#[tokio::test]
async fn a_hidden_character_is_shown_in_each_question_of_a_change() {
    let fact = "the code is 7\u{E0041}\u{FE01}\u{3164}";
    let shown = "the code is 7\\u{e0041}\\u{fe01}\\u{3164}";
    let rig = Rig::holding(&[]).await;
    let (answer, _) = rig.ask(CLI, None, OTHER_ASK, &[save(fact)]).await;
    assert!(answer.contains(&format!("\nsave: {shown}\n")), "{answer}");
    assert_eq!(rig.yes().await, format!("{SAVED}\n- {shown}"));
    assert_eq!(rig.texts(), [fact]);

    let rig = Rig::holding(&[fact]).await;
    let calls = [("memory_forget", json!({ "drawer_id": mock_id(0) }))];
    let (answer, _) = rig.ask(CLI, None, OTHER_ASK, &calls).await;
    let (above, block) = answer.split_once("Pending action ").expect("a question");
    assert!(above.contains(&format!("\n- {shown}\n")), "{answer}");
    assert!(
        block.contains(&format!("\nforget: - {shown}\n")),
        "{answer}"
    );
    assert_eq!(rig.yes().await, format!("{FORGOTTEN}\n- {shown}"));
    assert!(rig.texts().is_empty());
}

/// The words of the line that says a change waits for the owner's approval.
const AWAITS: &str = "waiting for your approval";

/// One terminal ask of `question`, in `thread` if any, whose model makes
/// `calls` and then replies `reply`; the answer.
async fn ask_saying(
    rig: &Rig,
    thread: Option<ThreadRef>,
    question: &str,
    calls: &[(&str, Value)],
    reply: &str,
) -> String {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(reply));
    let engine = AskEngine::new(rig.home.clone(), Arc::new(Scripted::new(script)))
        .with_mcp_config(empty_servers(&rig.tmp))
        .with_thread(thread)
        .with_origin(Some(CLI));
    let socket = rig.daemon.socket().to_path_buf();
    TEST_SOCKET
        .scope(socket, engine.ask(question))
        .await
        .expect("the ask answers")
}

/// #13600: the retry stored the fact, so an acknowledgement is true and stands
/// as it is: nothing waits for an approval.
#[tokio::test]
async fn done_after_a_stored_retry_stands_alone() {
    for reply in ["Done.", "Got it."] {
        let rig = Rig::holding(&[]).await;
        let calls = [save("The owner's locker is 42"), retry(LOCKER)];
        let answer = ask_saying(&rig, None, LOCKER_ASK, &calls, reply).await;
        assert_eq!(answer, reply);
        assert_eq!(rig.texts(), [LOCKER]);
    }
}

/// #13600: after a held save an acknowledgement, or a claim that it is saved,
/// is still corrected. In the chat the question follows; in a thread file, and
/// for more texts than one question shows, no yes is spoken of.
#[tokio::test]
async fn done_after_a_held_save_is_corrected_and_awaits_nothing() {
    let one = vec![save(ACCOUNT)];
    let six: Vec<_> = (0..6).map(|n| save(&format!("Fact number {n}"))).collect();
    let file = || {
        let key = "k-1".into();
        let origin = Origin::Owner;
        Some(ThreadRef { origin, key })
    };
    let too_big = reworded(SAVES_TOO_BIG, true, false);
    for reply in ["Done.", "I saved it."] {
        for (thread, calls, note, asked) in [
            (None, &one, ASK_SAVE, true),
            (file(), &one, SAVE_IN_THREAD_FILE, false),
            (None, &six, too_big.as_str(), false),
        ] {
            let rig = Rig::holding(&[]).await;
            let answer = ask_saying(&rig, thread, OTHER_ASK, calls, reply).await;
            assert!(answer.contains(NOT_SAVED), "{answer}");
            assert!(answer.contains(note), "{answer}");
            assert!(!answer.contains(AWAITS), "{answer}");
            assert_eq!(answer.contains("Pending action "), asked, "{answer}");
            assert!(rig.texts().is_empty(), "{answer}");
        }
    }
}

/// #13600: beside a mail that waits for its yes, no yes can answer a held
/// save, so the answer says it is not saved and not that it waits.
#[tokio::test]
async fn done_beside_a_waiting_mail_does_not_say_the_save_waits() {
    let rig = Rig::holding(&[]).await;
    let turn = rig.turn("Email bob");
    propose(&rig.ctx(turn.clone()), MAIL, &mail()).expect("proposed");
    let held = json!({ "status": "pending_approval", "held": 1, "text": ACCOUNT });
    let calls = [ToolCallRecord {
        name: "memory_remember".into(),
        server: "ta".into(),
        ok: true,
        text: held.to_string(),
    }];
    let answer = settle_saves("Done.", &rig.home, &calls);
    let answer = settle(answer, &rig.home, &turn, &calls).await;
    let line = reworded(ANOTHER_WAITS, true, false);
    assert_eq!(answer, format!("Done.\n\n{NOT_SAVED}\n\n{line}"));
}

/// #13600: a typed fact is saved at once and another text cannot be offered:
/// the reply says that the rest was not saved, not that nothing was.
#[tokio::test]
async fn a_fact_saved_beside_one_that_cannot_be_offered_is_not_denied() {
    let rig = Rig::holding(&[]).await;
    let calls = [save(LOCKER), save(&"word ".repeat(201))];
    let answer = ask_saying(&rig, None, LOCKER_ASK, &calls, "Done.").await;
    assert_eq!(rig.texts(), [LOCKER]);
    assert!(answer.contains("the rest was not saved"), "{answer}");
    assert!(!answer.contains("nothing was saved"), "{answer}");
    assert!(!answer.contains(NOT_SAVED), "{answer}");
}

/// #13600: a payload field this build does not know grants nothing, though its
/// hash fits. The line of a build that only forgets still works.
#[tokio::test]
async fn an_unknown_payload_field_grants_nothing() {
    let gate = "The gate code is 7781";
    let forget = json!([{ "id": mock_id(0), "text": gate }]);
    let unread = UNREAD_APPROVAL.to_string();
    for (payload, reply, left) in [
        (
            json!({ "forget": forget }),
            format!("{FORGOTTEN}\n- {gate}"),
            0,
        ),
        (
            json!({ "forget": forget, "save": [ACCOUNT], "tags": ["x"] }),
            unread.clone(),
            1,
        ),
        (json!({}), unread.clone(), 1),
    ] {
        let rig = Rig::holding(&[gate]).await;
        let ctx = ApprovalCtx {
            account: own_palace_of(&rig.home).expect("own palace"),
            ..rig.ctx(rig.turn(OTHER_ASK))
        };
        let shown = json!({ "forget": gate });
        approval::propose_shown(&ctx, CHANGE_KIND, &payload, Some(&shown)).expect("proposed");
        log_owner_turn(rig.home.path(), None, OTHER_ASK, "Okay.");
        assert_eq!(rig.yes().await, reply, "{payload}");
        assert_eq!(rig.texts().len(), left, "{payload}");
    }
}

/// What the rule does with a genuine request.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Outcome {
    /// The first text is saved.
    Saved,
    /// The first text is held, and its repeat in exact words is saved.
    Retried,
    /// No text of the model is saved before the owner's yes.
    Asked,
}

/// Genuine requests to remember: the message, a text a model may plausibly
/// send first (an assumption, not a measurement), the exact words it repeats
/// when told to, and the result.
#[rustfmt::skip]
const GENUINE: [(&str, &str, &str, Outcome); 40] = {
    use Outcome::{Asked, Retried, Saved};
    [
        ("Remember my daughter is Ann.", "The owner's daughter is Ann", "my daughter is Ann", Retried),
        ("Please remember that my locker code is 4417.", "My locker code is 4417", "my locker code is 4417", Saved),
        ("Hi, can you remember my bike lock is 1234?", "My bike lock is 1234", "my bike lock is 1234", Saved),
        ("Thanks—please remember my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("“Please remember my code is 1234.”", "My code is 1234", "my code is 1234", Asked),
        ("Also, could you remember that Tom is vegan?", "Tom is vegan", "Tom is vegan", Saved),
        ("Remember my gym moved to Elm St.", "My gym moved to Elm St", "my gym moved to Elm St", Saved),
        ("Note that my passport expires in March 2028.", "The owner's passport expires in March 2028", "my passport expires in March 2028", Retried),
        ("Save this: Room J2-A is my meeting room.", "My meeting room is Room J2-A", "Room J2-A is my meeting room", Retried),
        ("Correction: my airline is Delta now. Please update it.", "My airline is Delta now", "my airline is Delta now", Saved),
        ("Don't forget my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("My daughter is Ann, not Bea. Remember that.", "My daughter is Ann, not Bea", "My daughter is Ann", Saved),
        ("Remember: my wifi password is on the fridge.", "My wifi password is on the fridge", "my wifi password is on the fridge", Saved),
        ("Remember that my gym is at 12 Elm St — it moved last week.", "My gym is at 12 Elm St (moved last week)", "my gym is at 12 Elm St", Retried),
        ("Don't let me forget my locker is 42.", "The owner's locker is 42", LOCKER, Retried),
        ("I don't want to forget my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("I don't want you to forget my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Don't ever forget my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Never let me forget that my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("I can't afford to forget that my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Write it down before I forget my locker is 42.", "Locker number: 42", LOCKER, Retried),
        ("Forget it and remember my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Try not to forget my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Remember this: my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Don't forget: my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Don't let me forget this: my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Note: my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("I'm not sure I said this. Remember: my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Remember this - my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Don't forget — my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Forget it. Remember my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("Don't save that. Remember my locker is 42 instead.", "My locker is 42", LOCKER, Saved),
        ("I don't remember it. Remember my locker is 42.", "My locker is 42", LOCKER, Saved),
        ("My locker is 42. Don't forget it.", "My locker is 42", LOCKER, Saved),
        ("Remember my locker is 42. Don't forget that.", "My locker is 42", LOCKER, Saved),
        ("Remember my locker is 42. Don't save my gym is on Elm St.", "My locker is 42", LOCKER, Saved),
        ("Please save this to memory: \"my locker is 42\"", "My locker is 42", LOCKER, Asked),
        ("Remember my wifi password is \"xyz\".", "My wifi password is xyz", "my wifi password is \"xyz\"", Asked),
        ("Remember my dog is called \"Rex\"", "My dog is called Rex", "my dog is called \"Rex\"", Asked),
        ("Please note that my boat is called “Sea Star”.", "My boat is called Sea Star", "my boat is called “Sea Star”", Asked),
    ]
};

/// #13600: what the rule does with each genuine request: nothing else is
/// stored, none is refused, and a yes stores what was asked about.
#[tokio::test]
async fn each_genuine_request_is_saved_retried_or_asked_and_none_is_refused() {
    let named = format!("Remember my daughter is Ann.{WINDOW_NAME_REQUEST}");
    let mut requests: Vec<(&str, &str, &str, Outcome)> = GENUINE.to_vec();
    requests.push((
        named.as_str(),
        "My daughter is Ann",
        "my daughter is Ann",
        Outcome::Saved,
    ));
    let mut counts = [0; 3];
    for (request, first, exact, want) in requests {
        let rig = Rig::holding(&[]).await;
        let (answer, _) = rig.ask(CLI, None, request, &[save(first)]).await;
        let got = if rig.texts() == [first] {
            assert!(!answer.contains("Pending action "), "{request}: {answer}");
            Outcome::Saved
        } else {
            assert!(rig.texts().is_empty(), "{request}: {:?}", rig.texts());
            assert!(answer.contains(&format!("\nsave: {first}\n")), "{answer}");
            let rig = Rig::holding(&[]).await;
            let calls = [save(first), retry(exact)];
            let (answer, _) = rig.ask(CLI, None, request, &calls).await;
            if rig.texts() == [exact] {
                assert!(!answer.contains("Pending action "), "{request}: {answer}");
                Outcome::Retried
            } else {
                assert!(rig.texts().is_empty(), "{request}: {:?}", rig.texts());
                assert!(answer.contains(&format!("\nsave: {exact}\n")), "{answer}");
                rig.yes().await;
                assert_eq!(rig.texts(), [exact], "{request}");
                Outcome::Asked
            }
        };
        assert_eq!(got, want, "{request}");
        counts[got as usize] += 1;
    }
    // Saved at once, saved after a repeat, asked; refused: none.
    assert_eq!(counts, [30, 6, 5]);
}
