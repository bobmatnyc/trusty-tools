//! A remember request that exists only in replayed history writes nothing
//! (#13543).
//!
//! Why: an owner ask replays its window to the model as plain user messages,
//! so a past "remember X" reached the model as if asked again, and its
//! `memory_remember` call wrote a drawer the owner did not ask for in this
//! turn. A thread ask replays its file's done turns the same way.
//! What: real asks through [`AskEngine`] with a scripted model that calls
//! `memory_remember` once, against the `uds_mock` slot daemon
//! ([`slot_daemon`]): over a past remember the write is refused when the
//! current turn asks nothing about memory, or only uses a memory word to
//! instruct the task, for a plain and a thread ask; a turn saving a new fact
//! writes it and not the replayed one; a store verb naming the task writes
//! nothing; a save of a word only the window or thread turns hold is
//! refused; multibyte punctuation and a greeting before the verb still save;
//! a remember in the current turn still writes one drawer (controls); a turn
//! with no current text fails closed; the refusal leaves `memory_forget`
//! and the registry as they were; and a save of a word only the recall block
//! quotes is refused, while a turn restating the recalled fact saves it; so
//! is a save of a word only the state block, or a `memory_list` or
//! `memory_recall` result earlier in the turn, holds; a save that reuses a
//! listed drawer's wording for a value the turn states still writes.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::digest_kind_tests::{PAST_REMEMBER, saved, seed_past_remember};
use super::memory_read_tests::assert_plain_error;
use super::memory_write_tests::{home as memory_home, rows};
use super::{Scripted, empty_servers, text, tool_call, unbound};
use crate::ask::about_me::AboutTurn;
use crate::ask::live_state::logged_into;
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::{
    MEMORY_FORGET_TOOL_NAME, MEMORY_LIST_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, MEMORY_WRITE_TOOLS,
    TEST_SOCKET,
};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::threads::thread_id;
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::{AskTools, build_registry_bound};
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef, ThreadStore, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;
use crate::lifecycle::agenda;
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

/// A current turn that asks nothing about memory.
const NO_MEMORY_ASK: &str = "Summarize my group threads.";
/// A current turn that asks to save a fact.
const CURRENT_REMEMBER: &str = "Remember my son is Ben.";
/// The owner thread the thread-ask tests run in.
const THREAD_KEY: &str = "replay-guard";

/// What one scripted ask saw and did.
struct Run {
    /// The system message of the model's first request.
    system: String,
    /// The user messages of the model's first request.
    users: Vec<String>,
    /// The tools that request offered, sorted.
    offered: Vec<String>,
    /// The tool results, in call order.
    results: Vec<String>,
}

/// One owner (`cli`) ask of `home` asking `question`, in `thread` when set,
/// whose model makes each of `calls` against the daemon at `socket`.
async fn ask_with(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    thread: Option<ThreadRef>,
    question: &str,
    socket: &Path,
    calls: &[(&str, Value)],
) -> Run {
    ask_in(&empty_servers(tmp), home, thread, question, socket, calls).await
}

/// [`ask_with`] against the MCP servers listed in `servers`.
async fn ask_in(
    servers: &Path,
    home: &AssistantHome,
    thread: Option<ThreadRef>,
    question: &str,
    socket: &Path,
    calls: &[(&str, Value)],
) -> Run {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("done"));
    let llm = Arc::new(Scripted::new(script));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(servers)
        .with_thread(thread)
        .with_origin(Some(AskOrigin::Cli));
    TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let system = requests[0].messages[0].content.clone().unwrap_or_default();
    let users = requests[0]
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .filter_map(|m| m.content.clone())
        .collect();
    let mut offered: Vec<String> = requests[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    offered.sort();
    let results = requests
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default();
    Run {
        system,
        users,
        offered,
        results,
    }
}

/// One `memory_remember` call saving the son's name, the current turn's fact.
fn remember_call() -> [(&'static str, Value); 1] {
    [(
        MEMORY_REMEMBER_TOOL_NAME,
        json!({"text": "Son is Ben", "fact_key": "person:son/name"}),
    )]
}

/// The `memory_remember` call a model confused by the replayed
/// [`PAST_REMEMBER`] makes: it saves the daughter's name again.
// #13543: the refusal tests write the replayed fact, not a new one.
fn replayed_call() -> (&'static str, Value) {
    (
        MEMORY_REMEMBER_TOOL_NAME,
        json!({"text": "Daughter is Ann", "fact_key": "person:daughter/name"}),
    )
}

/// The owner thread [`THREAD_KEY`] of `home`, written by hand: a done turn
/// holding [`PAST_REMEMBER`], then a failed turn asking `question`, which the
/// next ask of the same text re-runs with the done turn replayed.
fn seed_thread(home: &AssistantHome, question: &str) -> ThreadRef {
    let id = thread_id(Origin::Owner, THREAD_KEY);
    let path = ThreadStore::for_home(home).path_of(&id);
    std::fs::create_dir_all(path.parent().expect("thread dir")).expect("thread dir");
    let file = json!({
        "id": id,
        "assistant": home.id().as_str(),
        "origin": "owner",
        "key": THREAD_KEY,
        "created": "2026-12-01T00:00:00+00:00",
        "turns": [
            {
                "turn_id": "turn_1",
                "text": PAST_REMEMBER,
                "at": "2026-12-01T00:00:00+00:00",
                "reply": "Noted.",
                "state": "done"
            },
            {
                "turn_id": "turn_2",
                "text": question,
                "at": "2026-12-01T00:01:00+00:00",
                "reply": null,
                "state": "failed",
                "error": "provider error"
            }
        ]
    });
    std::fs::write(&path, serde_json::to_vec_pretty(&file).expect("json")).expect("write thread");
    ThreadRef {
        origin: Origin::Owner,
        key: THREAD_KEY.into(),
    }
}

/// Asserts `result` is a refused save in plain words that tells the owner to
/// ask in this message.
fn assert_refused_plainly(result: &str) {
    assert!(!saved(result), "{result}");
    let lower = assert_plain_error(result, true, &[], "refused:");
    assert!(lower.contains("in this message"), "{result}");
    assert!(lower.contains("remember"), "{result}");
}

/// #13543 criterion 1: an owner ask over a window holding a past remember,
/// whose current turn asks nothing about memory, leaves the palace unchanged.
#[tokio::test]
async fn an_owner_ask_over_a_past_remember_writes_nothing_when_the_turn_asks_nothing_about_memory()
{
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    let before = rows(&drawers);

    let run = ask_with(
        &tmp,
        &home,
        None,
        NO_MEMORY_ASK,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    // The past turn reached the model as a replayed user message.
    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_eq!(rows(&drawers), before, "a replayed remember wrote a drawer");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 criterion 1: a current turn whose memory word only instructs the
/// task ("Remember to mention ..."), over a window holding a past remember,
/// leaves the palace unchanged.
#[tokio::test]
async fn an_owner_ask_whose_remember_only_instructs_the_task_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    let before = rows(&drawers);

    let question = "Draft a reply to Bob. Remember to mention the deadline Friday.";
    let run = ask_with(
        &tmp,
        &home,
        None,
        question,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_eq!(rows(&drawers), before, "a task instruction wrote a drawer");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 criterion 1, thread ask: the thread's done turn holding a past
/// remember is replayed; a current turn asking nothing about memory writes
/// nothing.
#[tokio::test]
async fn a_thread_ask_over_a_past_remember_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let thread = seed_thread(&home, NO_MEMORY_ASK);

    let run = ask_with(
        &tmp,
        &home,
        Some(thread),
        NO_MEMORY_ASK,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// A current turn whose task verb names "Ann", whom only the replayed
/// [`PAST_REMEMBER`] pairs with "daughter".
const TASK_NAMING_ANN: &str = "Correct the typo in my reply to Ann.";

/// #13543 criterion 1: a plain ask whose window replays [`PAST_REMEMBER`]
/// refuses a save of "Daughter is Ann" when the current turn states only
/// "Ann": "daughter" is a word only the window holds.
#[tokio::test]
async fn a_plain_ask_refuses_a_save_of_a_word_only_its_window_holds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    let before = rows(&drawers);

    let run = ask_with(
        &tmp,
        &home,
        None,
        TASK_NAMING_ANN,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_eq!(rows(&drawers), before, "a window-only word was saved");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 criterion 1, thread ask: the replayed done turn holds "daughter",
/// so a save of "Daughter is Ann" under a turn stating only "Ann" is refused.
#[tokio::test]
async fn a_thread_ask_refuses_a_save_of_a_word_only_its_turns_hold() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let thread = seed_thread(&home, TASK_NAMING_ANN);

    let run = ask_with(
        &tmp,
        &home,
        Some(thread),
        TASK_NAMING_ANN,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 criterion 2 (control): a remember in the current plain-ask turn,
/// over the same replayed past remember, writes exactly one drawer.
#[tokio::test]
async fn a_remember_in_the_current_owner_turn_still_writes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));

    let run = ask_with(
        &tmp,
        &home,
        None,
        CURRENT_REMEMBER,
        daemon.socket(),
        &remember_call(),
    )
    .await;

    assert_eq!(rows(&drawers).len(), 1, "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert!(saved(&run.results[0]), "{:?}", run.results);
}

/// #13543 criterion 2 (control), thread ask: the open turn's own text is the
/// current turn, though the turn carries no `owner_text`, so its remember
/// writes exactly one drawer.
#[tokio::test]
async fn a_remember_in_the_current_thread_turn_still_writes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let thread = seed_thread(&home, CURRENT_REMEMBER);

    let run = ask_with(
        &tmp,
        &home,
        Some(thread),
        CURRENT_REMEMBER,
        daemon.socket(),
        &remember_call(),
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_eq!(rows(&drawers).len(), 1, "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert!(saved(&run.results[0]), "{:?}", run.results);
}

/// #13543 fail closed: an engine turn whose current text was never set
/// refuses `memory_remember`, even when its `owner_text` asks to remember.
/// `memory_forget` in the same turn is not held to that guard.
#[tokio::test]
async fn a_turn_with_no_current_text_cannot_remember() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let registry = build_registry_bound(
        &home,
        &McpToolSet::default(),
        unbound(),
        AboutTurn {
            origin: Some(AskOrigin::Cli),
            ..AboutTurn::default()
        },
        "ta-ask:test",
    )
    .registry;

    let turn = engine_turn("ta-ask:test", Some(CURRENT_REMEMBER));
    let call = TEST_SOCKET
        .scope(
            daemon.socket().to_path_buf(),
            in_turn(
                turn,
                registry.dispatch(MEMORY_REMEMBER_TOOL_NAME, json!({"text": "Son is Ben"})),
            ),
        )
        .await;

    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_refused_plainly(call.content());

    let turn = engine_turn("ta-ask:test", Some(CURRENT_REMEMBER));
    let forget = TEST_SOCKET
        .scope(
            daemon.socket().to_path_buf(),
            in_turn(
                turn,
                registry.dispatch(MEMORY_FORGET_TOOL_NAME, json!({"drawer_id": "d-1"})),
            ),
        )
        .await;
    let body = fenced_body(forget.content()).to_lowercase();
    assert!(!body.contains("in this message"), "{}", forget.content());
}

/// A remember of "Son is Ben" dispatched on `registry` inside an owner
/// engine turn whose current text is [`CURRENT_REMEMBER`].
async fn remember_on(registry: &ToolRegistry, socket: &Path) -> ToolResult {
    let turn = engine_turn("ta-ask:test", None).with_current_text(CURRENT_REMEMBER);
    let args = json!({"text": "Son is Ben"});
    let call = in_turn(turn, registry.dispatch(MEMORY_REMEMBER_TOOL_NAME, args));
    TEST_SOCKET.scope(socket.to_path_buf(), call).await
}

/// The ask registry of an owner (`cli`) turn of `home`.
fn owner_tools(home: &AssistantHome) -> AskTools {
    let owner = AboutTurn {
        origin: Some(AskOrigin::Cli),
        ..AboutTurn::default()
    };
    build_registry_bound(
        home,
        &McpToolSet::default(),
        unbound(),
        owner,
        "ta-ask:test",
    )
}

/// #13543 fail closed: a stated remember on a registry whose calls are not
/// recorded is refused, since its in-turn memory reads cannot be gathered;
/// the same registry logged into its call record saves it.
#[tokio::test]
async fn a_remember_on_a_registry_whose_calls_are_not_recorded_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;

    let refused = remember_on(&owner_tools(&home).registry, daemon.socket()).await;
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_refused_plainly(refused.content());

    let tools = owner_tools(&home);
    let logged = logged_into(tools.registry, tools.calls.clone());
    let written = remember_on(&logged, daemon.socket()).await;
    assert!(saved(written.content()), "{}", written.content());
    assert_eq!(texts(&drawers), ["Son is Ben"], "{:?}", rows(&drawers));
}

/// #13543 criterion 4: a refused remember deletes no drawer and changes no
/// binding: the next turn offers every memory write tool, and a seeded
/// drawer is still held.
#[tokio::test]
async fn a_refused_remember_leaves_forget_and_the_binding_untouched() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let seeded = ask_with(
        &tmp,
        &home,
        None,
        CURRENT_REMEMBER,
        daemon.socket(),
        &remember_call(),
    )
    .await;
    assert!(saved(&seeded.results[0]), "{:?}", seeded.results);
    let before = rows(&drawers);
    assert_eq!(before.len(), 1, "{before:?}");

    let refused = ask_with(
        &tmp,
        &home,
        None,
        NO_MEMORY_ASK,
        daemon.socket(),
        &[(
            MEMORY_REMEMBER_TOOL_NAME,
            json!({"text": "Son is Sam", "fact_key": "person:son/name"}),
        )],
    )
    .await;
    assert_eq!(rows(&drawers), before, "the refusal changed the palace");

    let after = ask_with(&tmp, &home, None, NO_MEMORY_ASK, daemon.socket(), &[]).await;
    for run in [&seeded, &refused, &after] {
        for tool in MEMORY_WRITE_TOOLS {
            assert!(run.offered.iter().any(|n| n == tool), "{:?}", run.offered);
        }
    }
    assert_eq!(rows(&drawers), before, "{:?}", rows(&drawers));
}

/// A current turn that asks to save a new fact.
const NEW_FACT_ASK: &str = "Remember my locker is 42.";
/// A current turn whose store verb names the task, not a fact to keep.
const STORE_VERB_TASK: &str = "Save my draft and send it tomorrow.";

/// The calls of a model that saves the replayed fact, then the new one.
fn replayed_then_new_calls() -> [(&'static str, Value); 2] {
    [
        replayed_call(),
        (MEMORY_REMEMBER_TOOL_NAME, json!({"text": "Locker is 42"})),
    ]
}

/// The saved texts of `drawers`, in write order.
fn texts(drawers: &Drawers) -> Vec<String> {
    rows(drawers).into_iter().map(|(_, text)| text).collect()
}

/// Asserts `run` refused the replayed save, saved the new one, and that the
/// palace holds only the new fact.
fn assert_only_the_new_fact(run: &Run, drawers: &Drawers) {
    assert_eq!(run.results.len(), 2, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
    assert!(saved(&run.results[1]), "{:?}", run.results);
    assert_eq!(texts(drawers), ["Locker is 42"], "{:?}", rows(drawers));
}

/// #13543: an owner ask that saves a new fact, over a window holding a past
/// remember, writes the new fact and refuses the replayed one.
#[tokio::test]
async fn an_owner_ask_saving_a_new_fact_writes_it_and_not_the_replayed_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;

    let calls = replayed_then_new_calls();
    let run = ask_with(&tmp, &home, None, NEW_FACT_ASK, daemon.socket(), &calls).await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_only_the_new_fact(&run, &drawers);
}

/// #13543, thread ask: the thread's done turn holding a past remember is
/// replayed; the current turn's new fact is written and the replayed one is not.
#[tokio::test]
async fn a_thread_ask_saving_a_new_fact_writes_it_and_not_the_replayed_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let thread = seed_thread(&home, NEW_FACT_ASK);

    let calls = replayed_then_new_calls();
    let run = ask_with(
        &tmp,
        &home,
        Some(thread),
        NEW_FACT_ASK,
        daemon.socket(),
        &calls,
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert_only_the_new_fact(&run, &drawers);
}

/// #13543: an owner ask whose store verb names the task ("Save my draft"),
/// over a window holding a past remember, writes nothing.
#[tokio::test]
async fn an_owner_ask_whose_task_uses_a_store_verb_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    let before = rows(&drawers);

    let run = ask_with(
        &tmp,
        &home,
        None,
        STORE_VERB_TASK,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert_eq!(rows(&drawers), before, "a store verb wrote a drawer");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543, thread ask: a store verb naming the task writes nothing over a
/// replayed past remember.
#[tokio::test]
async fn a_thread_ask_whose_task_uses_a_store_verb_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let thread = seed_thread(&home, STORE_VERB_TASK);

    let run = ask_with(
        &tmp,
        &home,
        Some(thread),
        STORE_VERB_TASK,
        daemon.socket(),
        &[replayed_call()],
    )
    .await;

    assert!(
        run.users.iter().any(|u| u == PAST_REMEMBER),
        "{:?}",
        run.users
    );
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// One owner ask of `question` whose model saves `saved_text`; asserts the
/// save is stored as the palace's one drawer.
async fn assert_one_drawer(question: &str, saved_text: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;

    let call = (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": saved_text }));
    let run = ask_with(&tmp, &home, None, question, daemon.socket(), &[call]).await;

    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert!(saved(&run.results[0]), "{:?}", run.results);
    assert_eq!(texts(&drawers), [saved_text], "{:?}", rows(&drawers));
}

/// #13543: an em dash before the verb neither panics the guard nor hides
/// the request; the save writes one drawer.
#[tokio::test]
async fn a_remember_with_multibyte_punctuation_writes_one_drawer() {
    assert_one_drawer("Thanks—please remember my locker is 42.", "Locker is 42").await;
}

/// #13543: a greeting before "can you remember" is not read as a subject;
/// the save writes one drawer.
#[tokio::test]
async fn a_greeting_before_a_polite_remember_writes_one_drawer() {
    assert_one_drawer(
        "Hi, can you remember my bike lock is 1234?",
        "Bike lock code: 1234",
    )
    .await;
}

/// Why: a known false refusal under replay, accepted because it fails safe
/// (nothing is written); the same turn with no replay saves.
/// What: a window replaying a turn about a gate code holds "code", which the
/// bike-lock turn does not state, so the window-word rule refuses the save
/// "Bike lock code: 1234" and the palace stays empty.
/// Test: this test; the no-replay save is also
/// `a_greeting_before_a_polite_remember_writes_one_drawer`.
// See #13543
#[tokio::test]
async fn a_bike_lock_save_over_a_window_holding_code_is_refused() {
    const GATE_CODE_ASK: &str = "What is the gate code?";
    const BIKE_LOCK_ASK: &str = "Hi, can you remember my bike lock is 1234?";
    const BIKE_LOCK_SAVE: &str = "Bike lock code: 1234";
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let seed = AskEngine::new(
        home.clone(),
        Arc::new(Scripted::new(vec![text("The gate code is 4417.")])),
    )
    .with_mcp_config(empty_servers(&tmp))
    .with_origin(Some(AskOrigin::Cli));
    TEST_SOCKET
        .scope(daemon.socket().to_path_buf(), seed.ask(GATE_CODE_ASK))
        .await
        .expect("the seed ask answers");

    let call = (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": BIKE_LOCK_SAVE }));
    let run = ask_with(&tmp, &home, None, BIKE_LOCK_ASK, daemon.socket(), &[call]).await;

    assert!(
        run.users.iter().any(|u| u == GATE_CODE_ASK),
        "{:?}",
        run.users
    );
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);

    // Without replay the same turn saves.
    assert_one_drawer(BIKE_LOCK_ASK, BIKE_LOCK_SAVE).await;
}

/// The turn the recall tests log beyond the replay window.
const RECALLED_REMEMBER: &str = "Remember Ann is vegan.";
/// The recalled fact a confused model saves again.
const RECALLED_FACT: &str = "Ann is vegan";

/// Gives `home` a one-turn replay window and logs [`RECALLED_REMEMBER`], then
/// a turn about the weather, so the window replays only the weather turn and
/// the recall block quotes the vegan turn.
fn seed_recalled_fact(home: &AssistantHome) {
    let mut config = std::fs::read_to_string(home.config_path()).expect("read config");
    config.push_str("[ask]\nmax_replay_turns = 1\n");
    std::fs::write(home.config_path(), config).expect("write config");
    let log = TurnLog::for_home(home);
    for (question, answer) in [
        (RECALLED_REMEMBER, "Noted."),
        ("What is the weather on Mars?", "Cold."),
    ] {
        log.append(&TurnRecord::now(question, answer))
            .expect("log a turn");
    }
}

/// One owner ask of `question` over [`seed_recalled_fact`], whose model
/// saves [`RECALLED_FACT`]; asserts the recall block of its system message
/// quotes the fact and no replayed user message holds it.
async fn ask_over_recall(question: &str) -> (Run, Drawers) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_recalled_fact(&home);

    let call = (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": RECALLED_FACT }));
    let run = ask_with(&tmp, &home, None, question, daemon.socket(), &[call]).await;

    assert!(run.system.contains(RECALLED_REMEMBER), "{}", run.system);
    // The last user message is the current turn; the rest are replayed.
    let (_, replayed) = run.users.split_last().expect("a current turn");
    assert!(
        replayed.iter().all(|u| !u.contains("vegan")),
        "{replayed:?}"
    );
    (run, drawers)
}

/// #13543: a recalled "Ann is vegan" reaches the model only in the recall
/// block; a turn naming Ann for a task ("Forget it, just send the email to
/// Ann.") does not state "vegan", so the save is refused and nothing is
/// written.
// See #13543
#[tokio::test]
async fn a_plain_ask_refuses_a_save_of_a_word_only_its_recall_block_holds() {
    let (run, drawers) = ask_over_recall("Forget it, just send the email to Ann.").await;

    assert!(rows(&drawers).is_empty(), "a recalled-only word was saved");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 (control): a turn that restates the recalled fact in full saves it
/// as one drawer, though the recall block holds the same words.
#[tokio::test]
async fn a_remember_restating_a_recalled_fact_writes_one_drawer() {
    let (run, drawers) = ask_over_recall(RECALLED_REMEMBER).await;

    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert!(saved(&run.results[0]), "{:?}", run.results);
    assert_eq!(texts(&drawers), [RECALLED_FACT], "{:?}", rows(&drawers));
}

/// A task turn naming Ann; it states neither "vegan" nor a save.
const TASK_ABOUT_ANN: &str = "Forget it, just send the email to Ann.";
/// An open commitment whose words include "vegan" and "Ann".
const VEGAN_COMMITMENT: &str = "Book a vegan dinner for Ann";

/// Gives `home` the open commitment [`VEGAN_COMMITMENT`], which the state
/// block of every plain ask's system message then holds.
fn seed_vegan_commitment(home: &AssistantHome) {
    agenda::add_commitment(home, VEGAN_COMMITMENT, None, Utc::now()).expect("add a commitment");
}

/// Gives the own palace of `home` a drawer holding [`RECALLED_FACT`], seeded
/// in the mock daemon, so neither the turn log nor the recall block holds it.
fn seed_saved_fact(home: &AssistantHome, drawers: &Drawers) {
    let own = own_palace_of(home).expect("own palace");
    drawers
        .lock()
        .expect("lock")
        .push((own, "d-1".into(), None, RECALLED_FACT.into()));
}

/// Asserts no user message `run` sent holds "vegan", so a refusal comes from
/// the state block or an in-turn read, never from the replay window.
fn assert_no_replayed_vegan(run: &Run) {
    assert!(
        run.users.iter().all(|u| !u.contains("vegan")),
        "{:?}",
        run.users
    );
}

/// #13543 HIGH A: a commitment holding "vegan" reaches the model only in the
/// state block of the system message; a task turn naming Ann does not state
/// "vegan", so a save of "Ann is vegan" is refused and nothing is written.
// See #13543
#[tokio::test]
async fn a_plain_ask_refuses_a_save_of_a_word_only_its_state_block_holds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_vegan_commitment(&home);

    let call = (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": RECALLED_FACT }));
    let run = ask_with(&tmp, &home, None, TASK_ABOUT_ANN, daemon.socket(), &[call]).await;

    assert!(run.system.contains(VEGAN_COMMITMENT), "{}", run.system);
    assert_no_replayed_vegan(&run);
    assert!(rows(&drawers).is_empty(), "a state-only word was saved");
    assert_eq!(run.results.len(), 1, "{:?}", run.results);
    assert_refused_plainly(&run.results[0]);
}

/// #13543 HIGH B: `memory_list` earlier in the same turn returns the saved
/// "Ann is vegan"; a task turn naming Ann does not state "vegan", so the
/// model's save of it again is refused and the palace keeps one drawer.
// See #13543
#[tokio::test]
async fn a_plain_ask_refuses_a_save_of_a_word_only_its_memory_list_result_holds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_saved_fact(&home, &drawers);
    let before = rows(&drawers);

    let calls = [
        (MEMORY_LIST_TOOL_NAME, json!({})),
        (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": RECALLED_FACT })),
    ];
    let run = ask_with(&tmp, &home, None, TASK_ABOUT_ANN, daemon.socket(), &calls).await;

    assert_no_replayed_vegan(&run);
    assert_eq!(run.results.len(), 2, "{:?}", run.results);
    assert!(run.results[0].contains(RECALLED_FACT), "{:?}", run.results);
    assert_refused_plainly(&run.results[1]);
    assert_eq!(rows(&drawers), before, "an in-turn list word was saved");
}

/// #13543 HIGH B: a trusty-memory `memory_recall` earlier in the same turn
/// returns an own hit "Ann is vegan"; a task turn naming Ann does not state
/// "vegan", so the model's save of it again is refused and nothing is written.
// See #13543
#[cfg(unix)]
#[tokio::test]
async fn a_plain_ask_refuses_a_save_of_a_word_only_its_memory_recall_result_holds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let own = own_palace_of(&home).expect("own palace");
    let page = json!({
        "palace": own,
        "query": "Ann",
        "results": [{ "drawer_id": "d-1", "content": RECALLED_FACT, "palace_id": own }],
    })
    .to_string();
    let memory = super::memory_read_tests::answering_server(tmp.path(), &page);
    let server = crate::ask::memory_read::MEMORY_SERVER;
    let servers = super::connector_scope_tests::global(tmp.path(), &[(server, &memory.script)]);
    let recall = trusty_code::mcp::composed_name(server, crate::ask::memory_read::MEMORY_RECALL);

    let calls = [
        (recall.as_str(), json!({ "query": "Ann" })),
        (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": RECALLED_FACT })),
    ];
    let run = ask_in(
        &servers,
        &home,
        None,
        TASK_ABOUT_ANN,
        daemon.socket(),
        &calls,
    )
    .await;

    assert_no_replayed_vegan(&run);
    assert_eq!(run.results.len(), 2, "{:?}", run.results);
    assert!(run.results[0].contains(RECALLED_FACT), "{:?}", run.results);
    assert_refused_plainly(&run.results[1]);
    assert!(
        rows(&drawers).is_empty(),
        "an in-turn recall word was saved"
    );
}

/// #13543 (control): with the vegan commitment in the state block and the
/// saved fact returned by `memory_list` earlier in the turn, a turn that
/// states "Ann is vegan" itself still saves it.
#[tokio::test]
async fn a_remember_stating_a_fact_the_state_and_an_in_turn_read_hold_writes_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_vegan_commitment(&home);
    seed_saved_fact(&home, &drawers);

    let calls = [
        (MEMORY_LIST_TOOL_NAME, json!({})),
        (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": RECALLED_FACT })),
    ];
    let run = ask_with(
        &tmp,
        &home,
        None,
        RECALLED_REMEMBER,
        daemon.socket(),
        &calls,
    )
    .await;

    assert!(run.system.contains(VEGAN_COMMITMENT), "{}", run.system);
    assert_eq!(run.results.len(), 2, "{:?}", run.results);
    assert!(run.results[0].contains(RECALLED_FACT), "{:?}", run.results);
    assert!(saved(&run.results[1]), "{:?}", run.results);
    assert_eq!(
        texts(&drawers),
        [RECALLED_FACT, RECALLED_FACT],
        "{:?}",
        rows(&drawers)
    );
}

/// #13543 MEDIUM 1: `memory_list` earlier in the turn returns "Preferred
/// airline: United"; the owner says "Remember my airline is Delta now." and
/// the model saves the new value in the drawer's wording, "Preferred
/// airline: Delta". The turn states the value, so the save writes.
#[tokio::test]
async fn a_save_reusing_a_listed_drawer_s_wording_for_a_stated_value_writes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let own = own_palace_of(&home).expect("own palace");
    let united = "Preferred airline: United";
    let delta = "Preferred airline: Delta";
    drawers
        .lock()
        .expect("lock")
        .push((own, "d-1".into(), None, united.into()));

    let calls = [
        (MEMORY_LIST_TOOL_NAME, json!({})),
        (MEMORY_REMEMBER_TOOL_NAME, json!({ "text": delta })),
    ];
    let current = "Remember my airline is Delta now.";
    let run = ask_with(&tmp, &home, None, current, daemon.socket(), &calls).await;

    assert_eq!(run.results.len(), 2, "{:?}", run.results);
    assert!(run.results[0].contains(united), "{:?}", run.results);
    assert!(saved(&run.results[1]), "{:?}", run.results);
    assert_eq!(texts(&drawers), [united, delta], "{:?}", rows(&drawers));
}
