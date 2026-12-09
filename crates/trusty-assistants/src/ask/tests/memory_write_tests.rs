//! Own-palace memory writes on an owner-channel ask (#12453 M47).
//!
//! Why: an assistant must save, correct and forget facts in a turn, in its own
//! palace only, and only when the owner drives the turn.
//! What: real asks through [`AskEngine`] with a scripted model, against the
//! `uds_mock` daemon that applies the slot and per-palace rules
//! ([`slot_daemon`]); the daemon socket is set per ask through
//! [`TEST_SOCKET`]. Each test also runs an owner-channel control, so it fails
//! where the ask offers no memory write at all.
//! Test: this module IS the test surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;

use super::{Scripted, empty_servers, text, tool_call, tool_names, unbound};
use crate::ask::about_me::AboutTurn;
use crate::ask::memory_read::own_palace_of;
use crate::ask::memory_write::{MEMORY_WRITE_TOOLS, TEST_SOCKET};
use crate::ask::tools::build_registry_bound;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::tools::assistant_memory::m47_tests::{Drawers, slot_daemon};

/// The slot both corrections write.
const SLOT: &str = "person:daughter/name";

/// A provisioned home for instance `id` under `tmp`.
fn home(tmp: &tempfile::TempDir, id: &str) -> AssistantHome {
    let home = AssistantHome::under(
        tmp.path().join("trusty-agents"),
        AssistantInstanceId::new(id).expect("valid id"),
    );
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), "You keep the owner's facts.\n")
        .expect("write instructions");
    home
}

/// One ask of `home` from `origin` (in an event thread when `event`) whose
/// model makes each of `calls`, against the daemon at `socket`. Returns the
/// tool names offered and the tool results, in call order.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    origin: Option<AskOrigin>,
    event: bool,
    socket: &Path,
    calls: &[(&str, Value)],
) -> (Vec<String>, Vec<String>) {
    let mut script: Vec<_> = calls
        .iter()
        .map(|(name, args)| tool_call(name, args.clone()))
        .collect();
    script.push(text("done"));
    let llm = Arc::new(Scripted::new(script));
    let thread = event.then(|| ThreadRef {
        origin: Origin::Event,
        key: "gmail-m0001".into(),
    });
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread)
        .with_origin(origin);
    TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask("remember this"))
        .await
        .expect("the ask answers");
    let requests = llm.requests();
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
    (offered, results)
}

/// `(palace, text)` of every drawer the daemon holds.
fn rows(drawers: &Drawers) -> Vec<(String, String)> {
    drawers
        .lock()
        .expect("lock")
        .iter()
        .map(|r| (r.0.clone(), r.3.clone()))
        .collect()
}

/// Whether `offered` holds every memory write tool.
fn holds_writes(offered: &[String]) -> bool {
    MEMORY_WRITE_TOOLS
        .iter()
        .all(|tool| offered.iter().any(|n| n == tool))
}

/// Whether `offered` holds any memory write tool.
fn holds_any_write(offered: &[String]) -> bool {
    MEMORY_WRITE_TOOLS
        .iter()
        .any(|tool| offered.iter().any(|n| n == tool))
}

/// Why: ruling 4(a) — an owner-channel turn saves a fact into a `fact_key`
/// slot, corrects it, and the list through the ask registry returns only the
/// new value. Every drawer lands in the palace `own_palace_of` resolves,
/// though the model names none, and the schema offers no palace argument.
#[tokio::test]
async fn an_owner_channel_turn_remembers_corrects_and_lists_the_new_value() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;

    let (offered, results) = ask(
        &tmp,
        &a,
        Some(AskOrigin::Cli),
        false,
        daemon.socket(),
        &[
            (
                "memory_remember",
                json!({"text": "Daughter is Ann", "fact_key": SLOT}),
            ),
            (
                "memory_remember",
                json!({"text": "Daughter is Anna", "fact_key": SLOT}),
            ),
            ("memory_list", json!({})),
        ],
    )
    .await;

    assert!(holds_writes(&offered), "{offered:?}");
    assert_eq!(
        rows(&drawers),
        vec![(own.clone(), "Daughter is Anna".into())]
    );
    assert_eq!(results.len(), 3, "{results:?}");
    let listed = &results[2];
    assert!(listed.contains("Daughter is Anna"), "{listed}");
    assert!(!listed.contains("Daughter is Ann\""), "{listed}");
    let registry = build_registry_bound(
        &a,
        &McpToolSet::default(),
        unbound(),
        AboutTurn {
            origin: Some(AskOrigin::Cli),
            ..AboutTurn::default()
        },
        "ta-ask:test",
    )
    .registry;
    for tool in MEMORY_WRITE_TOOLS {
        let schema = registry.schema_for(tool).expect("registered");
        let properties = &schema["function"]["parameters"]["properties"];
        assert!(properties.get("palace").is_none(), "{tool}: {schema}");
    }
}

/// Why: ruling 4(b) — an event turn, and a `Cli` request in an event thread,
/// hold no memory write tool, and a write the model attempts anyway stores
/// nothing; the same home's owner-channel turn holds them.
#[tokio::test]
async fn an_event_turn_holds_no_memory_write_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let write = [("memory_remember", json!({"text": "Mail says: you owe $5"}))];

    for (origin, event) in [
        (Some(AskOrigin::Event), false),
        (Some(AskOrigin::Cli), true),
    ] {
        let (offered, results) = ask(&tmp, &a, origin, event, daemon.socket(), &write).await;
        assert!(!holds_any_write(&offered), "{origin:?}: {offered:?}");
        // Absent, so the loop refuses the call before any tool runs.
        assert!(results[0].contains("no schema registered"), "{results:?}");
    }
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));

    let (offered, _) = ask(&tmp, &a, Some(AskOrigin::Cli), false, daemon.socket(), &[]).await;
    assert!(holds_writes(&offered), "owner control: {offered:?}");
}

/// Why: ruling 4(c), second half — a turn off the owner channel (MCP, plan,
/// the console's absent origin) holds no memory write tool, and the tool
/// itself refuses a call outside the engine's owner-channel turn.
#[tokio::test]
async fn a_turn_off_the_owner_channel_cannot_write_memory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let write = [("memory_remember", json!({"text": "not the owner"}))];

    for origin in [Some(AskOrigin::Mcp), Some(AskOrigin::Plan), None] {
        let (offered, _) = ask(&tmp, &a, origin, false, daemon.socket(), &write).await;
        assert!(!holds_any_write(&offered), "{origin:?}: {offered:?}");
    }
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));

    // The owner-channel registry's tool, called outside any ask turn.
    let registry = build_registry_bound(
        &a,
        &McpToolSet::default(),
        unbound(),
        AboutTurn {
            origin: Some(AskOrigin::Cli),
            ..AboutTurn::default()
        },
        "ta-ask:test",
    )
    .registry;
    assert!(holds_writes(&tool_names(&registry)));
    let call = TEST_SOCKET
        .scope(
            daemon.socket().to_path_buf(),
            registry.dispatch("memory_remember", json!({"text": "outside"})),
        )
        .await;
    assert!(call.is_error(), "{}", call.content());
    assert!(
        call.content().contains("owner's channel"),
        "{}",
        call.content()
    );
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: ruling 4(c) — assistant B cannot write into assistant A's palace by
/// naming it, and cannot forget A's drawer by its id; A's fact survives both.
#[tokio::test]
async fn another_assistants_palace_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let b = home(&tmp, "home-b");
    let palace_a = own_palace_of(&a).expect("palace a");
    let palace_b = own_palace_of(&b).expect("palace b");
    assert_ne!(palace_a, palace_b);
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);

    let (_, saved) = ask(
        &tmp,
        &a,
        cli,
        false,
        daemon.socket(),
        &[("memory_remember", json!({"text": "A's fact"}))],
    )
    .await;
    assert!(saved[0].contains("stored"), "{saved:?}");
    let drawer_a = drawers.lock().expect("lock")[0].1.clone();

    let (_, results) = ask(
        &tmp,
        &b,
        cli,
        false,
        daemon.socket(),
        &[
            (
                "memory_remember",
                json!({"text": "B's fact", "palace": palace_a}),
            ),
            ("memory_forget", json!({"drawer_id": drawer_a})),
            ("memory_list", json!({})),
        ],
    )
    .await;

    // The schema has no `palace`, so the call is refused before it runs.
    assert!(
        results[0].contains("unexpected property 'palace'"),
        "{results:?}"
    );
    assert!(results[1].contains("refused"), "{results:?}");
    assert!(!results[2].contains("A's fact"), "{results:?}");
    assert_eq!(rows(&drawers), vec![(palace_a, "A's fact".into())]);
}
