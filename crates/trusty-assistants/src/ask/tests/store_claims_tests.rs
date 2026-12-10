//! No false save claim when no memory write ran (#13178, option B).
//!
//! Why: an ask answered "Stored!" and "I've noted that ..." with no
//! `memory_remember` in the turn, so the owner believed a fact was saved.
//! What: real asks through [`AskEngine`] with a scripted model: the system
//! message names the turn's write tools from its registry, a save claim with
//! no successful write gets the not-saved line, and a real save, or an
//! ordinary use of the words, is unchanged. The memory daemon is the
//! `uds_mock` slot daemon ([`slot_daemon`]); unset, no daemon answers.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::memory_write_tests::home;
use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::memory_write::TEST_SOCKET;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef};
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

/// The owner-visible line a qualified claim ends in (pinned user text).
const NOT_SAVED: &str = "Not saved: no save tool ran successfully in this turn, so nothing \
     in this reply was saved or stored.";

/// The prefix of the system-message line naming the turn's write tools.
const WRITE_LINE: &str = "Write tools in this turn: ";

/// One owner-channel ask whose model makes `calls`, then replies `reply`;
/// the answer and the system message the model received. `socket` is the
/// memory daemon; `None` reaches no daemon, so a memory write fails.
async fn ask(
    origin: Option<AskOrigin>,
    event: bool,
    socket: Option<&std::path::Path>,
    calls: &[(&str, Value)],
    reply: &str,
) -> (String, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp, "izzie");
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text(reply));
    let llm = Arc::new(Scripted::new(script));
    let thread = event.then(|| ThreadRef {
        origin: Origin::Event,
        key: "gmail-m0001".into(),
    });
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_thread(thread)
        .with_origin(origin);
    let socket = socket.map_or_else(
        || std::path::PathBuf::from("/nonexistent/trusty-memory.sock"),
        std::path::Path::to_path_buf,
    );
    let answer = TEST_SOCKET
        .scope(
            socket,
            engine.ask("Remember that my meeting room is Room J2-A"),
        )
        .await
        .expect("the ask answers");
    let system = llm.requests()[0].messages[0]
        .content
        .clone()
        .unwrap_or_default();
    (answer, system)
}

/// The system message's write-tools line.
fn write_line(system: &str) -> String {
    system
        .lines()
        .find(|l| l.starts_with(WRITE_LINE))
        .unwrap_or_else(|| panic!("no write-tools line in: {system}"))
        .to_string()
}

/// Why: part 1 — an owner-channel turn holds `memory_remember`, so its
/// prompt names it among the write tools and says a save claim needs one of
/// them to succeed; an event turn holds no write tool and is told so.
#[tokio::test]
async fn the_prompt_names_the_turns_write_tools_from_its_registry() {
    let (_, cli) = ask(Some(AskOrigin::Cli), false, None, &[], "ok").await;
    let line = write_line(&cli);
    assert!(line.contains("`memory_remember`"), "{line}");
    assert!(line.contains("`save_markdown`"), "{line}");
    assert!(
        !line.contains("`memory_list`"),
        "a read is no write: {line}"
    );
    assert!(line.contains("returned success in this turn"), "{line}");

    let (_, event) = ask(Some(AskOrigin::Event), true, None, &[], "ok").await;
    let line = write_line(&event);
    assert!(line.starts_with(&format!("{WRITE_LINE}none.")), "{line}");
    assert!(!line.contains("memory_remember"), "{line}");
}

/// Why: the W3 evidence — "Stored!" and "I've noted that ..." with no tool
/// call reached the owner unqualified.
#[tokio::test]
async fn a_save_claim_with_no_write_call_gets_the_not_saved_line() {
    for reply in [
        "Stored! Your meeting room is Room J2-A.",
        "I've noted that your journey test meeting room is Room J2-A.",
        "Got it, I'll remember that your meeting room is Room J2-A.",
    ] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert!(answer.starts_with(reply), "{answer}");
        assert!(answer.ends_with(NOT_SAVED), "{reply} -> {answer}");
    }
}

/// Why: a write tool that was called but failed saved nothing either.
#[tokio::test]
async fn a_save_claim_after_a_failed_write_gets_the_not_saved_line() {
    let reply = "I've saved that your meeting room is Room J2-A.";
    let call = ("memory_remember", json!({"text": "Meeting room is J2-A"}));
    let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[call], reply).await;
    assert!(answer.ends_with(NOT_SAVED), "{answer}");
}

/// The line a memory claim gets when another write, not `memory_remember`,
/// succeeded (pinned user text).
const NOT_REMEMBERED: &str = "Not stored: `memory_remember` did not run successfully in this \
     turn, so no fact in this reply was remembered.";

/// Why: #13178 criterion 1 — a store claim needs a successful
/// `memory_remember`; a saved Markdown file does not back "I've remembered".
#[tokio::test]
async fn a_memory_claim_beside_only_a_file_save_gets_the_not_stored_line() {
    let call = (
        "save_markdown",
        json!({"content": "# Rooms\n\nJ2-A\n", "title": "rooms"}),
    );
    for reply in [
        "I've remembered that your meeting room is Room J2-A.",
        "Stored! Your meeting room is Room J2-A.",
        "I added your meeting room to your memory palace.",
    ] {
        let (answer, _) = ask(
            Some(AskOrigin::Cli),
            false,
            None,
            std::slice::from_ref(&call),
            reply,
        )
        .await;
        assert!(answer.ends_with(NOT_REMEMBERED), "{reply} -> {answer}");
        assert!(!answer.contains(NOT_SAVED), "{answer}");
    }
}

/// Why: a genuine save answers normally, with no added line.
#[tokio::test]
async fn a_save_claim_after_a_successful_memory_write_is_unchanged() {
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let reply = "Stored! I've saved that your meeting room is Room J2-A.";
    let call = ("memory_remember", json!({"text": "Meeting room is J2-A"}));
    let (answer, _) = ask(
        Some(AskOrigin::Cli),
        false,
        Some(daemon.socket()),
        &[call],
        reply,
    )
    .await;
    assert_eq!(drawers.lock().expect("lock").len(), 1, "the write ran");
    assert_eq!(answer, reply);
}

/// Why: the words in a sense that claims nothing of this turn — another
/// person's noting, a negation, quoted text — leave the answer unchanged.
#[tokio::test]
async fn ordinary_uses_of_the_words_are_unchanged() {
    for reply in [
        "As you noted earlier, the meeting notes say Room J2-A.",
        "I have not saved anything; ask me to remember it and I will call the tool.",
        "Your calendar entry reads \"I've saved the room as J2-A\" from last week.",
        "The draft is saved in your Drive folder, according to the search.",
        // #13178 (gate run): prose about other people, from `artifact_claims_tests`.
        "We saved them a seat.",
        "We've noted their concerns and stored the boxes in the garage.",
    ] {
        let (answer, _) = ask(Some(AskOrigin::Cli), false, None, &[], reply).await;
        assert_eq!(answer, reply);
    }
}
