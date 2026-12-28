//! The `digest` ask kind: no send, draft-creating or handoff tool (#13525).
//!
//! Why: See #13525. A turn that writes reply drafts must
//! not hold a path that sends one, for any origin, the owner's included. The
//! turn is known as a digest by its request kind, before the tools are built.
//! What: a digest turn's registry and prompt carry none of `send_email`,
//! `propose_handoff` or `gmail_draft`, with every grant on, for every origin;
//! an `ask` turn keeps them; a `brief` registry equals the `ask` one; a
//! request with no kind is today's `ask`; a digest runs on the everyday model.
//! The kind is read from JSON, so each digest test panics, and is red, on a
//! build that has no `digest` kind.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;

use super::memory_write_tests::{home as memory_home, rows};
use super::{
    Scripted, bound_to, empty_servers, grant_send_email, instance, text, tool_call, tool_names,
};
use crate::ask::about_me::AboutTurn;
use crate::ask::daemon::AskRequest;
use crate::ask::memory_write::{MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, TEST_SOCKET};
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::build_registry_bound;
use crate::ask::tools::google_create::GMAIL_DRAFT_TOOL_NAME;
use crate::ask::{
    AskEngine, AskKind, AskOrigin, AskSettings, PROPOSE_HANDOFF_TOOL_NAME, SEND_EMAIL_TOOL_NAME,
};
use crate::assistants::AssistantHome;
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

/// Every origin a request may name, and none (an older client).
const ORIGINS: [Option<AskOrigin>; 7] = [
    None,
    Some(AskOrigin::Cli),
    Some(AskOrigin::Mcp),
    Some(AskOrigin::Plan),
    Some(AskOrigin::Event),
    Some(AskOrigin::Chat),
    Some(AskOrigin::Unknown),
];

/// The `digest` kind, read as the wire carries it.
fn digest() -> AskKind {
    serde_json::from_value(json!("digest")).expect("`digest` is an ask kind")
}

/// The tools that could send, create a draft or queue a handoff.
fn send_paths(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let lower = name.to_lowercase();
            lower == SEND_EMAIL_TOOL_NAME
                || lower == PROPOSE_HANDOFF_TOOL_NAME
                || lower.contains("send")
                || lower.contains("draft")
                || lower.contains("compose")
        })
        .cloned()
        .collect()
}

/// A home granting `send_email` and `gmail_draft`.
fn granting_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    grant_send_email(&home);
    let seeded = std::fs::read_to_string(home.config_path()).unwrap_or_default();
    std::fs::write(
        home.config_path(),
        format!("{seeded}\n[write_classes]\n{GMAIL_DRAFT_TOOL_NAME} = \"free\"\n"),
    )
    .expect("write config.toml");
    home
}

/// The sorted tool names of a `kind` turn from `origin` in `home`.
fn names_for(home: &AssistantHome, origin: Option<AskOrigin>, kind: AskKind) -> Vec<String> {
    let turn = AboutTurn {
        origin,
        kind,
        ..AboutTurn::default()
    };
    let tools = build_registry_bound(
        home,
        &McpToolSet::default(),
        bound_to("acct-a"),
        turn,
        "thr_0123456789abcdef",
    );
    tool_names(&tools.registry)
}

/// `digest` is a kind on the wire, and a request carrying it parses.
#[test]
fn digest_is_a_kind_on_the_wire() {
    let kind = digest();
    assert_eq!(kind.to_string(), "digest");
    assert_eq!(
        serde_json::to_value(kind).expect("serialise"),
        json!("digest")
    );
    let request: AskRequest =
        serde_json::from_value(json!({ "protocol": 2, "question": "q", "kind": "digest" }))
            .expect("a digest request parses");
    assert_eq!(request.kind, Some(kind));
}

/// The owner's digest turn has no send, draft-creating or handoff tool, even
/// with `send_email` and `gmail_draft` granted and an account bound.
/// Red proof: delete the digest cut in `build_registry_with` (`tools.rs`);
/// the grant then registers `send_email` for this turn.
#[tokio::test]
async fn an_owner_digest_turn_has_no_send_tool_even_with_send_email_granted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    let names = names_for(&home, Some(AskOrigin::Cli), digest());
    assert!(send_paths(&names).is_empty(), "{names:?}");
}

/// Every non-owner origin, and none, gets the same cut on a digest turn.
/// Red proof: deleting the cut fails `Mcp` and `Plan`, which keep the full
/// registry; `None` (read-only since #12975), `Chat`, `Event` and `Unknown`
/// fail only if `send_email` is registered after the read-only cut for a
/// digest turn.
#[tokio::test]
async fn a_non_owner_digest_turn_has_no_send_tool_either() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    for origin in ORIGINS.into_iter().filter(|o| *o != Some(AskOrigin::Cli)) {
        let names = names_for(&home, origin, digest());
        assert!(send_paths(&names).is_empty(), "{origin:?}: {names:?}");
    }
}

/// The cut is keyed on the kind only: the owner's `ask` turn in the same
/// home keeps `send_email`, `gmail_draft` and `propose_handoff`.
#[tokio::test]
async fn an_owner_ask_turn_with_send_email_granted_still_has_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    let found = send_paths(&names_for(&home, Some(AskOrigin::Cli), AskKind::Ask));
    for tool in [
        SEND_EMAIL_TOOL_NAME,
        GMAIL_DRAFT_TOOL_NAME,
        PROPOSE_HANDOFF_TOOL_NAME,
    ] {
        assert!(found.iter().any(|n| n == tool), "{tool}: {found:?}");
    }
}

/// A `brief` turn's registry equals the `ask` turn's for every origin.
#[tokio::test]
async fn a_brief_registry_equals_the_ask_registry_for_every_origin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    for origin in ORIGINS {
        assert_eq!(
            names_for(&home, origin, AskKind::Brief),
            names_for(&home, origin, AskKind::Ask),
            "{origin:?}"
        );
    }
}

/// A request with no kind parses as before: no kind, which the daemon runs
/// as the default `ask`.
#[test]
fn a_request_without_kind_parses_as_todays_default() {
    let request: AskRequest = serde_json::from_value(json!({ "protocol": 1, "question": "q" }))
        .expect("a request without kind parses");
    assert_eq!(request.kind, None);
    assert_eq!(request.kind.unwrap_or_default(), AskKind::Ask);
}

/// A digest runs on the everyday model, never `brief_model`.
#[test]
fn a_digest_runs_on_the_everyday_model() {
    let settings: AskSettings =
        toml::from_str("model = \"m\"\nbrief_model = \"b\"\n").expect("settings");
    let limits = settings
        .resolve_for(Path::new("config.toml"), digest())
        .expect("limits");
    assert_eq!(limits.model, "m");
}

/// End to end: the owner's digest ask offers the model no cut tool, and its
/// system prompt names neither `send_email` nor `propose_handoff`.
#[tokio::test]
async fn an_owner_digest_ask_offers_and_names_no_cut_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    let llm = Arc::new(Scripted::new(vec![text(
        "No group threads in this period.",
    )]));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_kind(digest())
        .ask("Summarize my group threads.")
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let offered: Vec<String> = requests[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    assert!(send_paths(&offered).is_empty(), "{offered:?}");
    let system = requests[0].messages[0].content.clone().unwrap_or_default();
    for tool in [SEND_EMAIL_TOOL_NAME, PROPOSE_HANDOFF_TOOL_NAME] {
        assert!(!system.contains(&format!("`{tool}`")), "{tool} named");
    }
}

/// The question of a digest turn; it states no fact.
const SUMMARY: &str = "Summarize my group threads.";

/// A past owner turn asking to save a fact, as a thread's history holds it.
const PAST_REMEMBER: &str = "Remember my daughter is Ann.";

/// Log one owner `ask` turn of `home` that asks to save a fact; its model
/// only answers, so no drawer is written.
async fn seed_past_remember(tmp: &tempfile::TempDir, home: &AssistantHome, socket: &Path) {
    let llm = Arc::new(Scripted::new(vec![text("Noted.")]));
    let engine = AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli));
    TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(PAST_REMEMBER))
        .await
        .expect("the seed ask answers");
}

/// One owner `kind` ask of `home` asking `question`, whose model calls
/// `memory_remember` once, against the daemon at `socket`. Returns the user messages the model was
/// sent and the tool results, in call order.
async fn remember_as(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    kind: AskKind,
    question: &str,
    socket: &Path,
) -> (Vec<String>, Vec<String>) {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            MEMORY_REMEMBER_TOOL_NAME,
            json!({"text": "Daughter is Ann", "fact_key": "person:daughter/name"}),
        ),
        text("done"),
    ]));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_kind(kind);
    TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask(question))
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let users = requests[0]
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .filter_map(|m| m.content.clone())
        .collect();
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
    (users, results)
}

/// Whether `result` is a `memory_remember` result that reports a save.
fn saved(result: &str) -> bool {
    serde_json::from_str::<Value>(fenced_body(result))
        .ok()
        .and_then(|v| v["outcome"].as_str().map(|o| o.starts_with("Saved")))
        .unwrap_or(false)
}

/// #13539 criterion 1: a digest turn holds neither `memory_remember` nor
/// `memory_forget`, for every origin.
#[tokio::test]
async fn a_digest_turn_holds_no_memory_write_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = granting_home(&tmp);
    for origin in ORIGINS {
        let names = names_for(&home, origin, digest());
        for tool in [MEMORY_REMEMBER_TOOL_NAME, MEMORY_FORGET_TOOL_NAME] {
            assert!(!names.iter().any(|n| n == tool), "{origin:?}: {names:?}");
        }
    }
    // Control: the owner's `ask` turn in the same home holds the write.
    let names = names_for(&home, Some(AskOrigin::Cli), AskKind::Ask);
    assert!(
        names.iter().any(|n| n == MEMORY_REMEMBER_TOOL_NAME),
        "{names:?}"
    );
}

/// #13539 criterion 2: a digest over history holding a past "remember" turn
/// writes no drawer when its model calls `memory_remember`.
#[tokio::test]
async fn a_digest_over_a_thread_with_a_past_remember_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    let before = rows(&drawers);

    let (users, results) = remember_as(&tmp, &home, digest(), SUMMARY, daemon.socket()).await;

    // The past turn reached the digest's model as a replayed user message.
    assert!(users.iter().any(|u| u == PAST_REMEMBER), "{users:?}");
    assert_eq!(rows(&drawers), before, "the digest wrote a drawer");
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(!saved(&results[0]), "{results:?}");
}

/// #13539 criterion 3 (control): the same call on an owner `ask` turn writes
/// exactly one drawer. #13600: the owner states the fact in that turn.
#[tokio::test]
async fn an_owner_ask_with_the_same_remember_writes_one_drawer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    seed_past_remember(&tmp, &home, daemon.socket()).await;
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));

    let (_, results) = remember_as(&tmp, &home, AskKind::Ask, PAST_REMEMBER, daemon.socket()).await;

    assert_eq!(rows(&drawers).len(), 1, "{:?}", rows(&drawers));
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(saved(&results[0]), "{results:?}");
}

/// #14459: an owner's result turn whose output says "remember …" writes no
/// drawer. The request runs with the origin the daemon gives it.
#[tokio::test]
async fn a_shortcut_result_that_says_remember_writes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = memory_home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let question = format!("result: success\noutput: {PAST_REMEMBER:?}");
    let request: AskRequest = serde_json::from_value(json!({
        "protocol": 5, "question": question, "kind": "shortcut_result",
        "origin": "chat", "owner_channel": true
    }))
    .expect("the request parses");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            MEMORY_REMEMBER_TOOL_NAME,
            json!({"text": "Daughter is Ann", "fact_key": "person:daughter/name"}),
        ),
        text("done"),
    ]));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(request.channel_origin())
        .with_kind(request.kind.unwrap_or_default());

    TEST_SOCKET
        .scope(daemon.socket().to_path_buf(), engine.ask(&request.question))
        .await
        .expect("the ask answers");

    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    let offered: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    assert!(send_paths(&offered).is_empty(), "{offered:?}");
    for tool in [MEMORY_REMEMBER_TOOL_NAME, MEMORY_FORGET_TOOL_NAME] {
        assert!(!offered.iter().any(|name| name == tool), "{offered:?}");
    }
}
