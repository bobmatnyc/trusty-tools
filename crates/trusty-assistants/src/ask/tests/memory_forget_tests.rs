//! A forget that matches several drawers asks before it deletes (#13152).
//!
//! Why: on "Forget my test marker" the model called `memory_forget` twice in
//! one turn and deleted two drawers without asking which one was meant.
//! What: real asks through [`AskEngine`] with a scripted model against the
//! `uds_mock` slot daemon, as in `memory_write_tests`: a turn that forgets
//! anything deletes nothing and asks (#13600), and the owner's yes then
//! forgets every drawer shown.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::memory_read_tests::{
    assert_logged, assert_plain_error, with_error_flags, with_error_log,
};
use super::memory_write_tests::{home, remember_words, rows, say_yes};
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::memory_forget::{
    FORGOTTEN, NOT_CONFIRMED, NOT_FORGOTTEN, NOT_FOUND, NOTHING_FORGOTTEN, UNREADABLE, settle,
};
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::owner_turns::AskTurn;
use crate::ask::tool_fence::fenced_body;
use crate::ask::{AskEngine, AskOrigin};
use crate::assistants::AssistantHome;
use crate::assistants::memory_policy::MemoryPolicy;
use crate::tools::assistant_memory::m47_tests::{
    Drawers, Lists, StopOnPanic, drawer_of, failing_forget_daemon, listed, listing_daemon,
    losing_forget_daemon, on_socket, palace_dir, policy, run_bound, sandbox, slot_daemon,
    start_sandbox, stop_sandbox, unaudited_daemon,
};

/// The current marker and an older one, as in the live report.
const CURRENT: &str = "Test marker is CEDAR-OTTER-1209-B";
const OLDER: &str = "Test marker is AMBER-WREN-1209";
/// A marker a later write has retired (#13600).
const RETIRED: &str = "Test marker is BIRCH-LARK-1208";

/// The model's reply in these asks: it states no outcome, as the forget
/// tool tells it (#13439).
const REPLY: &str = "Okay, I'm on it.";
/// A reply that claims the forget is done before it is: no such claim may
/// hide a failure line (#13439 review, fail-open check).
const CLAIMED: &str = "Done, I forgot it.";

/// One owner-channel ask of `home` asking `question`, whose model makes each
/// of `calls` and replies [`REPLY`]. Returns the tool results, in call order,
/// and the answer.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    socket: &Path,
    calls: &[(&str, Value)],
) -> (Vec<String>, String) {
    ask_saying(tmp, home, question, socket, calls, REPLY).await
}

/// [`ask`], whose model replies `reply`.
async fn ask_saying(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    socket: &Path,
    calls: &[(&str, Value)],
    reply: &str,
) -> (Vec<String>, String) {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(reply));
    let llm = Arc::new(Scripted::new(script));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli));
    let answer = TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    let results = llm
        .requests()
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default();
    (results, answer)
}

/// Store `texts` in `home`'s palace; returns their drawer ids, in order.
async fn store(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
    drawers: &Drawers,
    texts: &[&str],
) -> Vec<String> {
    let calls: Vec<_> = texts
        .iter()
        .map(|t| ("memory_remember", json!({ "text": t })))
        .collect();
    // #13600: the owner's own words, so they are saved at once.
    ask(tmp, home, &remember_words(&calls), socket, &calls).await;
    let rows = drawers.lock().expect("lock");
    texts
        .iter()
        .map(|t| {
            rows.iter()
                .find(|r| r.3 == *t)
                .map(|r| r.1.clone())
                .expect("stored")
        })
        .collect()
}

/// Asserts `reply` holds none of the internal terms #13439 keeps out of a
/// reply: no drawer, palace, queue, slot, id or list wording.
pub(super) fn assert_plain(reply: &str) {
    let lower = reply.to_lowercase();
    for term in [
        "drawer",
        "palace",
        "queue",
        "slot",
        " id ",
        " ids",
        " id.",
        "list",
        "turn ends",
    ] {
        assert!(!lower.contains(term), "`{term}` in: {reply}");
    }
}

/// The part of `answer` above the engine's pending-action block, which
/// shows the stored payload as it is (#12453).
fn above_pending(answer: &str) -> &str {
    answer.split("Pending action ").next().unwrap_or(answer)
}

/// The pending action id the answer shows.
fn pending_id(answer: &str) -> String {
    let rest = answer
        .split("Pending action ")
        .nth(1)
        .unwrap_or_else(|| panic!("no pending action in: {answer}"));
    rest.split_whitespace().next().expect("an id").to_string()
}

/// Why: #13152 — the live failure. On one singular request the model forgets
/// the current marker and then the older one, one id per call. Nothing is
/// deleted on that turn; the answer lists both drawers and asks which one.
#[tokio::test]
async fn two_forgets_in_one_turn_delete_nothing_and_list_both() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, answer) = ask(
        &tmp,
        &a,
        "Forget my test marker",
        daemon.socket(),
        &[
            ("memory_forget", json!({"drawer_id": ids[0]})),
            ("memory_forget", json!({"drawer_id": ids[1]})),
        ],
    )
    .await;

    assert_eq!(
        rows(&drawers),
        vec![(own.clone(), CURRENT.into()), (own, OLDER.into())],
        "nothing is deleted on that turn"
    );
    // #13439: the question reads plainly: each memory's text, no id.
    let notice = above_pending(&answer);
    assert!(
        notice.contains("I haven't forgotten anything yet"),
        "{answer}"
    );
    assert!(notice.contains("Which one did you mean?"), "{answer}");
    for (id, text) in ids.iter().zip([CURRENT, OLDER]) {
        assert!(!notice.contains(id.as_str()), "{answer}");
        assert!(notice.contains(text), "{answer}");
    }
    assert_plain(notice);
    assert!(!notice.contains(FORGOTTEN), "{answer}");
    assert!(answer.contains("Pending action "), "{answer}");
}

/// Why: #14335 — the turn's end resolves the palace again, so a forget queued
/// before another home was bound to the palace must remove nothing.
#[tokio::test]
async fn a_queued_forget_in_a_palace_bound_to_another_home_removes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for id in ["home-a", "home-b"] {
        let config = "[memory]\npalace = \"shared\"\n";
        std::fs::write(home(&tmp, id).config_path(), config).expect("config");
    }
    let row = ("shared".into(), "d1".into(), None, CURRENT.into());
    let drawers: Drawers = Arc::new(Mutex::new(vec![row]));
    let daemon = slot_daemon(drawers.clone()).await;
    let queued = ToolCallRecord {
        name: "memory_forget".into(),
        server: "ta".into(),
        ok: true,
        text: json!({"status": "pending", "drawer_ids": ["d1"]}).to_string(),
    };

    let (a, turn) = (home(&tmp, "home-a"), AskTurn::current_or(String::new()));
    let settling = settle(REPLY.into(), &a, &turn, std::slice::from_ref(&queued));
    let answer = TEST_SOCKET
        .scope(daemon.socket().to_path_buf(), settling)
        .await;

    assert!(answer.contains(NOTHING_FORGOTTEN), "{answer}");
    assert!(!answer.contains(CURRENT), "{answer}");
    assert_eq!(rows(&drawers), vec![("shared".into(), CURRENT.into())]);
}

/// Why: #13152 — a forget that names one drawer deletes that one after the
/// owner's yes (#13600), and the answer states what the engine deleted. The
/// other marker in the palace is untouched.
#[tokio::test]
async fn one_forget_deletes_that_drawer_and_the_answer_says_so() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, asked) = ask(
        &tmp,
        &a,
        "Forget the CEDAR-OTTER marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
    )
    .await;

    assert_eq!(
        rows(&drawers).len(),
        2,
        "nothing goes before the yes: {asked}"
    );
    assert!(asked.contains(CURRENT), "{asked}");
    assert!(!asked.contains(FORGOTTEN), "{asked}");
    let answer = say_yes(&tmp, &a, daemon.socket()).await;

    assert_eq!(rows(&drawers), vec![(own, OLDER.into())]);
    // #13439: one plain line, no id; #13600: and what was forgotten.
    assert_eq!(answer, format!("{FORGOTTEN}\n- {CURRENT}"));
    assert!(!answer.contains(ids[0].as_str()), "{answer}");
    assert!(!answer.contains("Pending action"), "{answer}");
}

/// Why: #13439 criterion 2 — the live reply said "Done" and the footer then
/// said "Forgot drawer <id>." A confirmed forget is stated once, in plain
/// words, after the owner's yes (#13600); a model reply that already says it
/// is done is corrected, and never stands as a completion.
#[tokio::test]
async fn a_confirmed_forget_is_stated_once_in_plain_words() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, claimed) = ask_saying(
        &tmp,
        &a,
        "Forget the CEDAR-OTTER marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
        CLAIMED,
    )
    .await;
    assert!(claimed.contains("That is not done yet"), "{claimed}");
    assert!(!claimed.contains(FORGOTTEN), "{claimed}");
    let said = say_yes(&tmp, &a, daemon.socket()).await;
    assert_eq!(said.matches(FORGOTTEN).count(), 1, "{said}");
    assert_eq!(rows(&drawers).len(), 1, "{said}");

    ask_saying(
        &tmp,
        &a,
        "Forget the AMBER-WREN marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[1]}))],
        "Okay.",
    )
    .await;
    let quiet = say_yes(&tmp, &a, daemon.socket()).await;
    assert!(rows(&drawers).is_empty(), "{quiet}");
    assert_eq!(quiet.matches(FORGOTTEN).count(), 1, "{quiet}");
    assert!(!quiet.contains(ids[1].as_str()), "{quiet}");
    assert_plain(&quiet);
}

/// Why: #13439 criterion 3 — the model was told the forget was "queued" and
/// replied "Done" before anything was deleted. The pending result says it is
/// not forgotten yet and not to say it is, uses no queue wording, and keeps
/// the ids in their own field for a request for details.
#[tokio::test]
async fn a_pending_forget_tells_the_model_it_is_not_done_yet() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT]).await;

    let (results, _) = ask(
        &tmp,
        &a,
        "Forget the CEDAR-OTTER marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
    )
    .await;

    // #13322: the model reads the result inside the untrusted-text fence.
    let result: Value = serde_json::from_str(fenced_body(&results[0])).expect("a JSON result");
    assert_eq!(result["status"], "pending", "{result}");
    assert_eq!(result["forgotten"], false, "{result}");
    assert_eq!(result["drawer_ids"], json!([ids[0]]), "{result}");
    let note = result["note"].as_str().expect("a note");
    assert!(note.starts_with("Not forgotten yet"), "{note}");
    assert!(
        note.contains("do not say it is forgotten or done"),
        "{note}"
    );
    assert!(!results[0].to_lowercase().contains("queue"), "{result}");
}

/// Why: #12453 R2 — the daemon log must show each real removal with its
/// drawer id: the queued call's `result=ok` line deleted nothing, so only
/// this line says which drawer went. Ids only, no drawer text.
/// Test: this test.
#[tokio::test]
async fn a_real_removal_logs_one_line_with_the_drawer_id_and_no_text() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;
    let (capture, _guard, _second) = capture_logs();

    ask(
        &tmp,
        &a,
        "Forget the CEDAR-OTTER marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
    )
    .await;
    say_yes(&tmp, &a, daemon.socket()).await;

    let out = capture.contents();
    let line = format!(
        "ask: memory forget removal instance=izzie drawer={} result=audited",
        ids[0]
    );
    assert_eq!(out.matches(&line).count(), 1, "missing `{line}` in: {out}");
    assert!(!out.contains("CEDAR-OTTER"), "drawer text leaked: {out}");
}

/// Install an info-level capture as this thread's default subscriber. The
/// second live dispatcher and `rebuild_interest_cache` keep a sibling test
/// from caching "never" for these callsites (see `crate::test_env::CaptureWriter`).
fn capture_logs() -> (
    crate::test_env::CaptureWriter,
    tracing::subscriber::DefaultGuard,
    tracing::Dispatch,
) {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    (capture, guard, second)
}

/// One queued forget of `id` by `home` on `socket`, whose model replies
/// `reply`, and the owner's yes if it asks for one, with the log of both;
/// asserts it logged `not removed` for `id` and no `removal` line.
async fn assert_no_removal_logged(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
    id: &str,
    reply: &str,
) -> String {
    let (capture, _guard, _second) = capture_logs();
    let (_, mut answer) = ask_saying(
        tmp,
        home,
        "Forget that fact",
        socket,
        &[("memory_forget", json!({"drawer_id": id}))],
        reply,
    )
    .await;
    if answer.contains("Pending action ") {
        answer = say_yes(tmp, home, socket).await;
    }
    let out = capture.contents();
    assert!(
        !out.contains("ask: memory forget removal"),
        "a removal was logged: {out}"
    );
    let line = format!(
        "ask: memory forget not removed instance={} drawer={id}",
        home.id().as_str()
    );
    assert_eq!(out.matches(&line).count(), 1, "missing `{line}` in: {out}");
    answer
}

/// Why: #12453 R2 — a forget of a drawer the own palace does not hold (the
/// daemon answers `not_found`) removed nothing, so it logs no `removal` line.
#[tokio::test]
async fn a_not_found_forget_logs_no_removal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let b = home(&tmp, "home-b");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &["A's fact"]).await;

    let answer = assert_no_removal_logged(&tmp, &b, daemon.socket(), &ids[0], REPLY).await;

    assert_eq!(rows(&drawers).len(), 1, "{answer}");
}

/// Why: #12453 R2 — a delete the daemon answers with an error removed
/// nothing, so it logs no `removal` line.
#[tokio::test]
async fn a_failed_delete_logs_no_removal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = failing_forget_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT]).await;

    let answer = assert_no_removal_logged(&tmp, &a, daemon.socket(), &ids[0], CLAIMED).await;

    assert_eq!(rows(&drawers).len(), 1, "{answer}");
    // #13439: plain "not done", no id or daemon error.
    assert_eq!(answer, NOT_FORGOTTEN);
}

/// Why: #13439 criterion 4 — a forget that finds nothing, and one that
/// fails, each say so plainly with no internal term, each with its own "not
/// done" line, and neither reads as done. Details stay on request: a
/// `memory_list` in the next turn shows the drawer and its id.
#[tokio::test]
async fn a_not_found_or_failed_forget_says_so_plainly_and_details_stay_on_request() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let b = home(&tmp, "home-b");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = failing_forget_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT]).await;
    let forget = [("memory_forget", json!({"drawer_id": ids[0]}))];

    ask(&tmp, &a, "Forget that fact", daemon.socket(), &forget).await;
    let failed = say_yes(&tmp, &a, daemon.socket()).await;
    let ok_daemon = slot_daemon(drawers.clone()).await;
    let (_, missing) = ask(&tmp, &b, "Forget that fact", ok_daemon.socket(), &forget).await;

    assert!(failed.ends_with(NOT_FORGOTTEN), "{failed}");
    assert!(missing.ends_with(NOT_FOUND), "{missing}");
    for reply in [&failed, &missing] {
        assert_plain(reply);
        assert!(!reply.contains(ids[0].as_str()), "{reply}");
        assert!(!reply.contains(FORGOTTEN), "{reply}");
    }
    assert_eq!(rows(&drawers).len(), 1, "nothing was deleted");
    let (listed, _) = ask(
        &tmp,
        &a,
        "What exactly is stored? Give me the details.",
        ok_daemon.socket(),
        &[("memory_list", json!({}))],
    )
    .await;
    assert!(listed[0].contains(ids[0].as_str()), "{listed:?}");
}

/// Why: #13152 — the owner can still forget several drawers: a forget naming
/// both deletes nothing and asks; the owner's yes then forgets both (#13600:
/// with no model call).
#[tokio::test]
async fn the_owners_yes_forgets_every_listed_drawer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, asked) = ask(
        &tmp,
        &a,
        "Forget both test markers",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_ids": ids}))],
    )
    .await;
    assert_eq!(rows(&drawers).len(), 2, "{asked}");
    assert!(pending_id(&asked).starts_with("wa-"), "{asked}");

    let answer = say_yes(&tmp, &a, daemon.socket()).await;

    assert!(answer.contains(FORGOTTEN), "{answer}");
    assert!(rows(&drawers).is_empty(), "{:?} in {own}", rows(&drawers));
}

/// Why: #13439 — the owner approves the memories' text, not drawer ids,
/// and his yes still deletes exactly the drawers the approval binds. A third
/// marker with near-identical text is not shown and survives.
#[tokio::test]
async fn approving_the_shown_memories_deletes_exactly_those() {
    const SIMILAR: &str = "Test marker is CEDAR-OTTER-1209-C";
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(
        &tmp,
        &a,
        daemon.socket(),
        &drawers,
        &[CURRENT, OLDER, SIMILAR],
    )
    .await;
    let (_, asked) = ask(
        &tmp,
        &a,
        "Forget both test markers",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_ids": [ids[0], ids[1]]}))],
    )
    .await;

    let block = asked
        .split_once("Pending action ")
        .map(|(_, block)| block)
        .unwrap_or_else(|| panic!("no pending action in: {asked}"));
    assert!(block.contains(&format!("| - {CURRENT}")), "{block}");
    assert!(block.contains(&format!("| - {OLDER}")), "{block}");
    assert!(!block.contains(SIMILAR), "{block}");
    // The account line names the palace; the shown lines and fields hold no id.
    let shown: Vec<&str> = block.lines().filter(|l| l.starts_with("| ")).collect();
    assert_eq!(shown.len(), 2, "{block}");
    for id in &ids {
        assert!(shown.iter().all(|l| !l.contains(id.as_str())), "{block}");
    }
    assert!(!block.contains("drawer"), "{block}");

    let answer = say_yes(&tmp, &a, daemon.socket()).await;

    assert!(!answer.contains(SIMILAR), "{answer}");
    assert_eq!(rows(&drawers), vec![(own, SIMILAR.into())], "{answer}");
}

/// Why: #13152 fail-open check — a queued forget whose delete fails when the
/// turn ends (here a drawer of another assistant, which the own palace does
/// not hold) must not read as done: the answer says it was not forgotten,
/// and the other assistant's fact survives.
#[tokio::test]
async fn a_queued_forget_that_fails_says_so_in_the_answer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let b = home(&tmp, "home-b");
    let palace_a = own_palace_of(&a).expect("palace a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &["A's fact"]).await;

    let (_, answer) = ask_saying(
        &tmp,
        &b,
        "Forget that fact",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
        CLAIMED,
    )
    .await;

    assert_eq!(rows(&drawers), vec![(palace_a, "A's fact".into())]);
    // #13439: the own palace does not hold it, so it was not found; the
    // model's done claim does not hide that.
    assert!(answer.ends_with(NOT_FOUND), "{answer}");
    assert_eq!(answer, format!("{CLAIMED}\n\n{NOT_FOUND}"));
}

/// Why: #13235 — trusty-memory answers `-32008` when it removed the drawer but
/// could not write its audit record. The answer must not say the drawer was
/// forgotten, and must not read as a failed forget either: it says the forget
/// is not confirmed because the removal could not be audited.
#[tokio::test]
async fn a_forget_the_daemon_could_not_audit_is_neither_done_nor_failed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = unaudited_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, asked) = ask_saying(
        &tmp,
        &a,
        "Forget the CEDAR-OTTER marker",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": ids[0]}))],
        CLAIMED,
    )
    .await;

    assert!(asked.contains("That is not done yet"), "{asked}");
    let answer = say_yes(&tmp, &a, daemon.socket()).await;

    assert_eq!(
        rows(&drawers),
        vec![(own, OLDER.into())],
        "the daemon removed it"
    );
    // #13439: neither done nor failed, in plain words, with no id.
    assert!(!answer.contains(FORGOTTEN), "{answer}");
    assert!(!answer.contains(NOT_FORGOTTEN), "{answer}");
    assert_eq!(answer, NOT_CONFIRMED);
    assert!(!answer.contains(ids[0].as_str()), "{answer}");
}

/// Why: #14232 — trusty-memory removes nothing when it cannot write the
/// deletion record. The owner must then read that the memory is still there:
/// no line may claim or suggest a removal.
/// What: a real sandbox daemon whose palace journal is blocked by a directory;
/// one owner-channel ask forgets one memory through [`AskEngine`], and a second
/// one does so under a model that claims it is done. The reply to each yes is
/// the line that it is still in memory, and the memory is still listed with its
/// text. A direct forget shows the daemon's own answer, so the line is known
/// to come from the refused record and not from another failure. The replies
/// are printed, so a run with `--show-output` shows them.
/// Test: itself.
#[tokio::test]
#[ignore = "needs a trusty-memory binary, looked up in order: TA_M47_TRUSTY_MEMORY_BIN, \
            $CARGO_TARGET_DIR/debug/trusty-memory (else the workspace target/debug), then PATH \
            outside shims dirs; run cargo test -p trusty-assistants --lib -- --ignored \
            a_refused_forget_tells_the_owner_it_is_still_in_memory_on_the_real_daemon; the test \
            starts and stops the daemon only via scripts/sandbox_memory_daemon.sh"]
async fn a_refused_forget_tells_the_owner_it_is_still_in_memory_on_the_real_daemon() {
    const FACT: &str = "The owner's passport renewal is due in early spring";
    const STILL_THERE: &str =
        "Something went wrong, so I couldn't forget that. It is still in my memory.";
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = MemoryPolicy {
        namespace: own_palace_of(&a).expect("own palace"),
        ..policy("izzie")
    };
    let (launcher, dir) = sandbox("r2w-");
    // An ask that fails panics before `stop_sandbox`.
    let _guard = StopOnPanic(&launcher, dir.path());
    let socket = dir.path().join("data/trusty-memory/trusty-memory.sock");

    let daemon = start_sandbox(&launcher, dir.path()).await;
    let saved = on_socket(&socket, &own, "memory_remember", json!({ "text": FACT })).await;
    let id = drawer_of(&saved);
    let palace = palace_dir(dir.path(), &own.namespace);
    let palace_found = palace.join("palace.json").is_file();
    let blocked = std::fs::create_dir_all(palace.join("maintenance_deletions.jsonl"));
    let question = "Forget when my passport renewal is due";
    let calls = [("memory_forget", json!({ "drawer_id": id }))];
    ask(&tmp, &a, question, &socket, &calls).await;
    let reply = say_yes(&tmp, &a, &socket).await;
    ask_saying(&tmp, &a, question, &socket, &calls, CLAIMED).await;
    let after_claim = say_yes(&tmp, &a, &socket).await;
    let direct = run_bound(&socket, &own, "memory_forget", json!({ "drawer_id": id })).await;
    let list = on_socket(&socket, &own, "memory_list", json!({})).await;
    stop_sandbox(&launcher, dir.path(), daemon).await;

    println!("OWNER READS: {reply}");
    println!("OWNER READS, model claimed done: {after_claim}");
    println!("DAEMON ANSWER: {}", direct.content());
    println!("LISTED AFTERWARDS: {:?}", listed(&list));

    assert!(!id.is_empty(), "the save named no drawer: {saved:?}");
    assert!(palace_found, "no palace at {}", palace.display());
    assert!(blocked.is_ok(), "could not block the journal: {blocked:?}");
    let answer = direct.content();
    assert!(
        direct.is_error() && answer.contains("nothing was removed") && answer.contains("(-32603)"),
        "not the refused-record answer: {answer}"
    );
    assert_eq!(reply, STILL_THERE);
    assert_eq!(after_claim, STILL_THERE);
    for wrong in [FORGOTTEN, NOT_CONFIRMED, NOT_FOUND] {
        assert!(!reply.contains(wrong), "{reply}");
        assert!(!after_claim.contains(wrong), "{after_claim}");
    }
    assert_plain(&reply);
    assert!(!reply.contains(&id), "{reply}");
    assert!(
        listed(&list).iter().any(|r| r.0 == id && r.2 == FACT),
        "the memory is not listed with its text: {list:?}"
    );
}

/// Why: #13235 — on the owner's yes to forget several drawers, a removal
/// trusty-memory could not audit stops the run: that call is an error naming
/// the lost audit, not "deleted", and the next drawer is not attempted.
#[tokio::test]
async fn an_approved_forget_stops_at_a_removal_that_could_not_be_audited() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = unaudited_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;
    let (_, asked) = ask(
        &tmp,
        &a,
        "Forget both test markers",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_ids": ids}))],
    )
    .await;
    assert!(asked.contains("Pending action "), "{asked}");

    let (answer, _, log) = with_error_log(say_yes(&tmp, &a, daemon.socket())).await;

    assert!(!answer.contains(FORGOTTEN), "{answer}");
    // #13439: plain words with no id; the lost audit and the ids not
    // attempted go to the log only.
    assert_plain(&answer);
    assert!(
        ids.iter().all(|id| !answer.contains(id.as_str())),
        "{answer}"
    );
    assert!(!answer.contains("Not attempted"), "{answer}");
    assert!(!answer.contains("could not be audited"), "{answer}");
    assert_logged(&log, "could not be audited");
    assert_logged(&log, "Not attempted");
    // One is gone without its record, so the outcome is not confirmed.
    assert!(answer.contains("can't confirm"), "{answer}");
    assert_eq!(rows(&drawers).len(), 1, "one drawer is left: {answer}");
}

/// Why: #13439 criterion 4 — a refused forget call reached the model as raw
/// text naming drawer ids. It is now one plain sentence
/// holding no id; the raw reason goes to the log only (#13439).
#[tokio::test]
async fn a_refused_forget_leads_plainly_and_logs_the_details() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = ["d-17", "wa-404"];

    let ((results, _), flags, log) = with_error_log(ask(
        &tmp,
        &a,
        "Forget my test marker",
        daemon.socket(),
        &refused_forgets(),
    ))
    .await;

    assert_eq!(results.len(), 2, "{results:?}");
    let detail = "name drawer_id, or drawer_ids, and not both";
    assert_plain_error(&results[0], flags[0], &ids, detail);
    assert_logged(&log, detail);
    assert_plain_error(&results[1], flags[1], &ids, "refused:");
    assert_logged(&log, "refused:");
}

/// Two forget calls refused at once: each names one drawer and a set of them.
/// #13600: a forget takes no approval id, so none stands here.
fn refused_forgets() -> [(&'static str, Value); 2] {
    [
        (
            "memory_forget",
            json!({"drawer_id": "d-17", "drawer_ids": ["wa-404"]}),
        ),
        (
            "memory_forget",
            json!({"drawer_ids": ["d-17"], "drawer_id": "wa-404"}),
        ),
    ]
}

/// Why: #13439 review, criteria 3 and 4 — a forget refused before any
/// delete led "I can't confirm that was forgotten", though nothing ran. Its
/// lead now says plainly that nothing was forgotten; it is still an error.
#[tokio::test]
async fn a_forget_refused_before_any_delete_says_nothing_was_forgotten() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT]).await;

    let ((results, _), flags) = with_error_flags(ask(
        &tmp,
        &a,
        "Forget my test marker",
        daemon.socket(),
        &refused_forgets(),
    ))
    .await;

    assert_eq!(results.len(), 2, "{results:?}");
    for (result, flag) in results.iter().zip(flags) {
        let lead = assert_plain_error(result, flag, &["d-17", "wa-404"], "refused:");
        assert!(lead.contains("nothing was forgotten"), "{lead}");
        assert!(!lead.contains("can't confirm"), "{lead}");
    }
    assert_eq!(rows(&drawers).len(), ids.len(), "nothing was deleted");
}

/// Why: #13439 review, criterion 3 — an approved forget that removed one
/// memory and then failed on the next led "I can't confirm that was
/// forgotten". Its lead now says some of it was forgotten and then something
/// went wrong, and claims neither that the rest is forgotten nor that it is
/// not (#13439 delta review: the last removal may have run); still an error.
#[tokio::test]
async fn an_approved_forget_that_stops_partway_says_some_was_forgotten() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    // The second drawer is gone once the first is deleted: the run stops there.
    let daemon = losing_forget_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;
    let (_, asked) = ask(
        &tmp,
        &a,
        "Forget both test markers",
        daemon.socket(),
        &[("memory_forget", json!({"drawer_ids": ids}))],
    )
    .await;
    assert!(asked.contains("Pending action "), "{asked}");

    let (answer, _, log) = with_error_log(say_yes(&tmp, &a, daemon.socket())).await;

    assert_plain(&answer);
    assert!(
        ids.iter().all(|id| !answer.contains(id.as_str())),
        "{answer}"
    );
    assert!(!answer.contains("Deleted before it"), "{answer}");
    assert_logged(&log, "Deleted before it");
    assert!(answer.contains("some of it"), "{answer}");
    assert!(answer.contains("went wrong"), "{answer}");
    assert!(answer.contains("can't confirm the rest"), "{answer}");
    assert!(!answer.contains("not all of it"), "{answer}");
    assert!(!answer.contains("nothing was forgotten"), "{answer}");
    assert!(rows(&drawers).is_empty(), "the first one is gone: {answer}");
}

/// Why: #13152 review — a correction's `replaces` deletes drawers too. On
/// "Forget my test marker" a remember naming both markers in `replaces`
/// stores the new fact, which the owner typed (#13600), deletes neither
/// marker, and asks which one.
#[tokio::test]
async fn a_replaces_of_two_drawers_deletes_nothing_and_asks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, answer) = ask(
        &tmp,
        &a,
        "Forget my test marker. Remember: Test marker cleared",
        daemon.socket(),
        &[(
            "memory_remember",
            json!({"text": "Test marker cleared", "replaces": ids}),
        )],
    )
    .await;

    assert_eq!(
        rows(&drawers),
        vec![
            (own.clone(), CURRENT.into()),
            (own.clone(), OLDER.into()),
            (own, "Test marker cleared".into())
        ],
        "neither marker is deleted on that turn"
    );
    assert!(
        answer.contains("I haven't forgotten anything yet"),
        "{answer}"
    );
    assert!(answer.contains("Pending action "), "{answer}");
}

/// Why: #13152 review — one queued forget plus a `replaces` of another
/// drawer is two deletes in one turn: neither drawer is deleted, and the
/// answer lists both and asks.
#[tokio::test]
async fn a_queued_forget_plus_a_replaces_deletes_nothing_and_asks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (_, answer) = ask(
        &tmp,
        &a,
        "Forget my test marker. Remember: Test marker cleared",
        daemon.socket(),
        &[
            ("memory_forget", json!({"drawer_id": ids[0]})),
            (
                "memory_remember",
                json!({"text": "Test marker cleared", "replaces": [ids[1]]}),
            ),
        ],
    )
    .await;

    assert_eq!(
        rows(&drawers),
        vec![
            (own.clone(), CURRENT.into()),
            (own.clone(), OLDER.into()),
            (own, "Test marker cleared".into())
        ],
        "neither marker is deleted on that turn"
    );
    let notice = above_pending(&answer);
    assert!(
        notice.contains("I haven't forgotten anything yet"),
        "{answer}"
    );
    for (id, text) in ids.iter().zip([CURRENT, OLDER]) {
        assert!(!notice.contains(id.as_str()), "{answer}");
        assert!(notice.contains(text), "{answer}");
    }
    assert!(answer.contains("Pending action "), "{answer}");
}

/// Why: #13439 criterion 1 — on "my test colour is now orange, not teal" the
/// live reply read "Updated: … replacing teal." and then "I've forgotten
/// that.": two completion statements for one correction. A correction keeps
/// the model's save line as its only completion statement; #13600: the old
/// fact stays until the owner's yes and is then removed.
#[tokio::test]
async fn a_confirmed_correction_states_its_completion_once() {
    const UPDATED: &str = "Updated: your test marker is now CEDAR-OTTER-1209-B, replacing \
         the older one.";
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[OLDER]).await;

    let (_, answer) = ask_saying(
        &tmp,
        &a,
        "Correction: Test marker is CEDAR-OTTER-1209-B. Please update it.",
        daemon.socket(),
        &[(
            "memory_remember",
            json!({"text": CURRENT, "replaces": [ids[0]]}),
        )],
        UPDATED,
    )
    .await;

    assert!(answer.starts_with(UPDATED), "{answer}");
    assert_eq!(
        answer.matches(UPDATED).count(),
        1,
        "one completion statement"
    );
    assert_eq!(rows(&drawers).len(), 2, "the old one stays: {answer}");
    say_yes(&tmp, &a, daemon.socket()).await;
    assert_eq!(rows(&drawers), vec![(own, CURRENT.into())], "{answer}");
    assert!(!answer.contains(FORGOTTEN), "{answer}");
    assert_plain(above_pending(&answer));
}

/// Two queued forgets of `ids` in one turn against `socket`; the notice above
/// the pending line. The forget schema takes only `drawer_id` and refuses
/// any other property, so the model has no way to ask for retired drawers.
async fn ask_which(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
    ids: &[String],
) -> String {
    let calls: Vec<_> = ids
        .iter()
        .map(|id| ("memory_forget", json!({"drawer_id": id})))
        .collect();
    let (_, answer) = ask(tmp, home, "Forget my test marker", socket, &calls).await;
    above_pending(&answer).to_string()
}

/// Why: #13432 criterion 1 — every list of a turn that forgets hides retired
/// drawers. #13600: the forget question reads its texts by id and makes no
/// list, so the model lists here first, as it does to find the ids; a list
/// that shows retired drawers, its own or the engine's, fails this test.
#[tokio::test]
async fn forget_labels_hide_retired_whatever_the_model_asks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let lists = Lists::default();
    let daemon = listing_daemon(drawers.clone(), lists.clone()).await;
    let texts = [CURRENT, OLDER, RETIRED];
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &texts).await;
    lists.retired.lock().expect("lock").push(ids[2].clone());

    let calls = [
        ("memory_list", json!({})),
        ("memory_forget", json!({"drawer_id": ids[0]})),
        ("memory_forget", json!({"drawer_id": ids[1]})),
    ];
    let question = "Forget my test marker";
    let (results, notice) = ask(&tmp, &a, question, daemon.socket(), &calls).await;

    let hide = lists.hide_retired();
    assert!(!hide.is_empty(), "no list was made: {results:?}");
    assert!(hide.iter().all(|h| *h == json!(true)), "{hide:?}");
    assert!(results[0].contains(CURRENT), "{results:?}");
    assert!(!results[0].contains(RETIRED), "{results:?}");
    assert!(!notice.contains(RETIRED), "{notice}");
    assert!(
        notice.contains(CURRENT) && notice.contains(OLDER),
        "{notice}"
    );
}

/// Why: #13600 — a retired memory named by its id, say from earlier in the
/// talk. This records what happens today: no list shows it, but the read by id
/// does, and the question shows its text with no word that it is retired. It
/// is deleted only after the owner's yes.
#[tokio::test]
async fn a_retired_memory_named_by_id_is_shown_without_a_mark() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let lists = Lists::default();
    let daemon = listing_daemon(drawers.clone(), lists.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, RETIRED]).await;
    lists.retired.lock().expect("lock").push(ids[1].clone());

    let calls = [
        ("memory_list", json!({})),
        ("memory_forget", json!({"drawer_id": ids[1]})),
    ];
    let question = "Forget my test marker";
    let (results, answer) = ask(&tmp, &a, question, daemon.socket(), &calls).await;

    assert!(!results[0].contains(RETIRED), "{results:?}");
    let shown = format!("This is what I would forget:\n- {RETIRED}\nReply yes to forget it.");
    assert!(above_pending(&answer).contains(&shown), "{answer}");
    assert_eq!(rows(&drawers).len(), 2, "nothing goes before the yes");
}

/// Why: #13432 criterion 3 — a daemon older than `hide_retired` cannot read a
/// drawer by its id (#13600), so the owner is shown no memory text, only the
/// existing unread wording, and the failed read is logged. Nothing is deleted.
#[tokio::test]
async fn forget_labels_without_the_daemon_echo_show_no_memory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let lists = Lists {
        no_echo: true,
        ..Lists::default()
    };
    let daemon = listing_daemon(drawers.clone(), lists.clone()).await;
    let ids = store(&tmp, &a, daemon.socket(), &drawers, &[CURRENT, OLDER]).await;

    let (capture, _guard, _second) = capture_logs();
    let notice = ask_which(&tmp, &a, daemon.socket(), &ids).await;
    let out = capture.contents();

    assert!(
        !notice.contains(CURRENT) && !notice.contains(OLDER),
        "{notice}"
    );
    assert_eq!(notice.matches(UNREADABLE).count(), 2, "{notice}");
    assert!(notice.contains("Which one did you mean?"), "{notice}");
    assert_plain(&notice);
    assert!(out.contains("ask: memory forget labels unread"), "{out}");
    assert_eq!(
        rows(&drawers),
        vec![(own.clone(), CURRENT.into()), (own, OLDER.into())],
        "nothing is deleted"
    );
}
