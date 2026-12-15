//! The `digest` ask kind: no send, draft-creating or handoff tool (#13525).
//!
//! Why: Architect ruling Q2 (option 2). A turn that writes reply drafts must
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
use std::sync::Arc;

use serde_json::json;
use trusty_code::mcp::McpToolSet;

use super::{Scripted, bound_to, empty_servers, grant_send_email, instance, text, tool_names};
use crate::ask::about_me::AboutTurn;
use crate::ask::daemon::AskRequest;
use crate::ask::tools::build_registry_bound;
use crate::ask::tools::google_create::GMAIL_DRAFT_TOOL_NAME;
use crate::ask::{
    AskEngine, AskKind, AskOrigin, AskSettings, PROPOSE_HANDOFF_TOOL_NAME, SEND_EMAIL_TOOL_NAME,
};
use crate::assistants::AssistantHome;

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
/// Red proof: deleting the cut fails `None`, `Mcp` and `Plan`, which keep
/// the full registry; `Chat`, `Event` and `Unknown` fail only if
/// `send_email` is registered after the read-only cut for a digest turn.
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
