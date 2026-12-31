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

use super::memory_read_tests::{
    assert_logged, assert_plain_error, with_error_flags, with_error_log,
};
use super::{Scripted, empty_servers, text, tool_call, tool_names, unbound};
use crate::ask::about_me::AboutTurn;
use crate::ask::memory_read::{
    MEMORY_UNAVAILABLE, OwnPalace, READ_FAILED, checked_palace_in, own_palace_in, own_palace_of,
};
use crate::ask::memory_write::{MEMORY_WRITE_TOOLS, TEST_SOCKET, write_palace_in};
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::owner_turns::{in_turn, plain_thread_id};
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::build_registry_bound;
use crate::ask::{AskEngine, AskOrigin, Origin, ThreadRef};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::tools::assistant_memory::args::HIDE_RETIRED_SINCE;
use crate::tools::assistant_memory::m47_tests::{Drawers, Lists, listing_daemon, slot_daemon};

/// The slot both corrections write.
const SLOT: &str = "person:daughter/name";

/// A provisioned home for instance `id` under `tmp`.
pub(super) fn home(tmp: &tempfile::TempDir, id: &str) -> AssistantHome {
    // The policy store refuses a symlinked path, such as macOS `/var`.
    let home = AssistantHome::under(
        tmp.path()
            .canonicalize()
            .expect("canonical")
            .join("trusty-agents"),
        AssistantInstanceId::new(id).expect("valid id"),
    );
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), "You keep the owner's facts.\n")
        .expect("write instructions");
    home
}

/// An owner's message that states the text of every save in `calls`, so each
/// is his own words (#13600); "remember this" when there is none.
pub(super) fn remember_words(calls: &[(&str, Value)]) -> String {
    let texts: Vec<&str> = calls
        .iter()
        .filter_map(|(_, args)| args["text"].as_str())
        .collect();
    if texts.is_empty() {
        return "remember this".into();
    }
    format!("Remember: {}", texts.join("; "))
}

/// One ask of `home` from `origin` (in an event thread when `event`) whose
/// message is [`remember_words`] and whose model makes each of `calls`,
/// against the daemon at `socket`. Returns the tool names offered and the tool
/// results, in call order.
pub(super) async fn ask(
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
        .scope(socket.to_path_buf(), engine.ask(&remember_words(calls)))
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

/// The owner's typed "yes" to `home` at its terminal; the reply. #13600: no
/// model runs for it, which this asserts.
pub(super) async fn say_yes(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    socket: &Path,
) -> String {
    let llm = Arc::new(Scripted::new(Vec::new()));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli));
    let answer = TEST_SOCKET
        .scope(socket.to_path_buf(), engine.ask("yes"))
        .await
        .expect("the yes is answered");
    assert!(llm.requests().is_empty(), "a model ran: {answer}");
    answer
}

/// `(palace, text)` of every drawer the daemon holds.
pub(super) fn rows(drawers: &Drawers) -> Vec<(String, String)> {
    drawers
        .lock()
        .expect("lock")
        .iter()
        .map(|r| (r.0.clone(), r.3.clone()))
        .collect()
}

/// Whether `offered` holds every memory write tool.
pub(super) fn holds_writes(offered: &[String]) -> bool {
    MEMORY_WRITE_TOOLS
        .iter()
        .all(|tool| offered.iter().any(|n| n == tool))
}

/// Whether `offered` holds any memory write tool.
pub(super) fn holds_any_write(offered: &[String]) -> bool {
    MEMORY_WRITE_TOOLS
        .iter()
        .any(|tool| offered.iter().any(|n| n == tool))
}

/// Why: ruling 4(a) — an owner-channel turn saves a fact, corrects it, and
/// after the owner's yes (#13600) the list through the ask registry returns
/// only the new value. Every drawer lands in the palace `own_palace_of` resolves,
/// though the model names none, and the schema offers no palace argument.
#[tokio::test]
async fn an_owner_channel_turn_remembers_corrects_and_lists_the_new_value() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;

    let cli = Some(AskOrigin::Cli);
    let first = [("memory_remember", json!({"text": "Daughter is Ann"}))];
    let (offered, mut results) = ask(&tmp, &a, cli, false, daemon.socket(), &first).await;
    let old = drawers.lock().expect("lock")[0].1.clone();
    let second = json!({"text": "Daughter is Anna", "replaces": [old]});
    let second = [("memory_remember", second)];
    results.extend(ask(&tmp, &a, cli, false, daemon.socket(), &second).await.1);
    say_yes(&tmp, &a, daemon.socket()).await;
    let list = [("memory_list", json!({}))];
    results.extend(ask(&tmp, &a, cli, false, daemon.socket(), &list).await.1);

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
        call.content()
            .contains("only when the owner asks me directly"),
        "{}",
        call.content()
    );
    // #13439: the refusal is plain words; its reason is logged only.
    assert_plain_error(call.content(), call.is_error(), &[], "owner's channel");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: #13439 criterion 4 — a memory write that is refused, that cannot
/// reach the memory daemon, or whose own palace cannot be resolved reached
/// the model as raw text naming the palace or the daemon error. Each is now
/// one plain sentence; the raw reason goes to the log only (#13439).
#[tokio::test]
async fn a_failed_or_refused_memory_write_leads_plainly_and_logs_the_details() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);
    // #13600: an expiry is dropped, not refused, so another bad call stands here.
    let calls = [("memory_remember", json!({"text": "x", "replaces": []}))];
    let ((_, refused), flags, log) =
        with_error_log(ask(&tmp, &a, cli, false, daemon.socket(), &calls)).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    let detail = "replaces must list";
    assert_plain_error(&refused[0], flags[0], &[own.as_str()], detail);
    assert_logged(&log, detail);

    let nowhere = Path::new("/nonexistent/trusty-memory.sock");
    let calls = [
        ("memory_remember", json!({"text": "x is y"})),
        ("memory_list", json!({})),
    ];
    let ((_, failed), flags, log) =
        with_error_log(ask(&tmp, &a, cli, false, nowhere, &calls)).await;
    assert_eq!(failed.len(), 2, "{failed:?}");
    let detail = "Durable memory operation failed";
    for (result, flag) in failed.iter().zip(flags) {
        assert_plain_error(result, flag, &[own.as_str()], detail);
    }
    assert_logged(&log, detail);

    let b = home(&tmp, "home-b");
    std::fs::write(b.config_path(), "[memory]\npalace = \"../home-b\"\n").expect("config");
    let calls = [("memory_remember", json!({"text": "x"}))];
    let ((_, unresolved), flags, log) =
        with_error_log(ask(&tmp, &b, cli, false, daemon.socket(), &calls)).await;
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_plain_error(&unresolved[0], flags[0], &["home-b"], "cannot be resolved");
    assert_logged(&log, "cannot be resolved");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: #13439 review, criteria 3 and 4 — a save refused before any write
/// led "I can't confirm that was saved", though nothing ran. Its lead now
/// says plainly that nothing was saved; it is still an error result.
#[tokio::test]
async fn a_save_refused_before_any_write_says_nothing_was_saved() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let calls = [
        ("memory_remember", json!({"text": "x", "replaces": [" "]})),
        ("memory_remember", json!({"text": "x", "replaces": []})),
    ];

    let ((_, refused), flags) = with_error_flags(ask(
        &tmp,
        &a,
        Some(AskOrigin::Cli),
        false,
        daemon.socket(),
        &calls,
    ))
    .await;

    assert_eq!(refused.len(), 2, "{refused:?}");
    for (n, detail) in ["replaces must list"; 2].iter().enumerate() {
        let lead = assert_plain_error(&refused[n], flags[n], &[], detail);
        assert!(lead.contains("nothing was saved"), "{lead}");
        assert!(!lead.contains("can't confirm"), "{lead}");
    }
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: #13439 delta review — a save refused before the daemon call whose
/// message lacks the `refused: … nothing was saved` wording, such as one that
/// names another namespace, led "can't confirm that was saved". It now says
/// nothing was saved, and is still an error; its reason is logged only.
#[tokio::test]
async fn a_save_refused_in_other_words_says_nothing_was_saved() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    // Dispatched as the engine does, past the schema check, which knows no
    // `namespace`.
    let registry = build_registry_bound(
        &a,
        &McpToolSet::default(),
        unbound(),
        super::owner_turn(),
        "ta-ask:test",
    )
    .registry;
    let thread = plain_thread_id(a.id(), None);
    let turn = engine_turn(&thread, Some("remember this")).with_origin(Some(AskOrigin::Cli));
    let args = json!({"text": "x", "namespace": "another"});
    let call = in_turn(turn, registry.dispatch("memory_remember", args));

    let (refused, _, log) =
        with_error_log(TEST_SOCKET.scope(daemon.socket().to_path_buf(), call)).await;

    let detail = "Memory scope denied";
    let lead = assert_plain_error(refused.content(), refused.is_error(), &[], detail);
    assert_logged(&log, detail);
    assert!(lead.contains("nothing was saved"), "{lead}");
    assert!(!lead.contains("can't confirm"), "{lead}");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
}

/// Why: #13439 review, criterion 3 — a save whose outcome is not known (the
/// daemon cannot be reached mid-call) must not say it was saved, nor that
/// nothing was: its lead keeps saying it cannot confirm.
#[tokio::test]
async fn a_save_with_an_unknown_outcome_still_cannot_confirm() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let nowhere = Path::new("/nonexistent/trusty-memory.sock");
    let calls = [("memory_remember", json!({"text": "x is y"}))];

    let ((_, failed), flags) =
        with_error_flags(ask(&tmp, &a, Some(AskOrigin::Cli), false, nowhere, &calls)).await;

    assert_eq!(failed.len(), 1, "{failed:?}");
    let lead = assert_plain_error(&failed[0], flags[0], &[], "Durable memory operation failed");
    assert!(lead.contains("can't confirm"), "{lead}");
    assert!(!lead.contains("nothing was saved"), "{lead}");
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
    // #13152: the forget is pending; its refusal at the turn's end is
    // `memory_forget_tests::a_queued_forget_that_fails_says_so_in_the_answer`.
    assert!(results[1].contains("pending"), "{results:?}");
    assert!(!results[2].contains("A's fact"), "{results:?}");
    assert_eq!(rows(&drawers), vec![(palace_a, "A's fact".into())]);
}

/// Why: #13138 — an assistant forgets its own fact: after `memory_forget` by
/// the drawer id it was stored as, neither the ask's `memory_list` nor a
/// recall in its own palace returns it. The recall before the forget is the
/// control that it was there. #13600: the owner says yes in between.
#[tokio::test]
async fn an_assistant_forgets_its_own_fact_and_recall_no_longer_returns_it() {
    use crate::tools::assistant_memory::execute_in_palace;
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);
    let recall = || async {
        let query = json!({"query": "parking spot"});
        match execute_in_palace(daemon.socket(), "home-a", &own, "memory_recall", query).await {
            trusty_agents_common::ToolResult::Success(text) => text,
            other => panic!("recall failed: {other:?}"),
        }
    };

    let (_, saved) = ask(
        &tmp,
        &a,
        cli,
        false,
        daemon.socket(),
        &[("memory_remember", json!({"text": "Parking spot is B12"}))],
    )
    .await;
    assert!(saved[0].contains("stored"), "{saved:?}");
    let drawer = drawers.lock().expect("lock")[0].1.clone();
    assert!(recall().await.contains("Parking spot is B12"));

    let (_, results) = ask(
        &tmp,
        &a,
        cli,
        false,
        daemon.socket(),
        &[("memory_forget", json!({"drawer_id": drawer}))],
    )
    .await;
    assert!(results[0].contains("pending"), "{results:?}");
    say_yes(&tmp, &a, daemon.socket()).await;
    let (_, listed) = ask(
        &tmp,
        &a,
        cli,
        false,
        daemon.socket(),
        &[("memory_list", json!({}))],
    )
    .await;
    assert!(!listed[0].contains("Parking spot is B12"), "{listed:?}");
    assert!(rows(&drawers).is_empty(), "{:?}", rows(&drawers));
    let after = recall().await;
    assert!(!after.contains("Parking spot is B12"), "{after}");
}

/// Why: #13138 item 5 — a correction of a fact stored without a slot added a
/// second drawer beside the old one. A write that names the old drawer in
/// `replaces` leaves one fact, the new value, once the owner says yes
/// (#13600), and its result says so.
#[tokio::test]
async fn a_correction_naming_the_old_drawer_leaves_one_fact() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);
    let old = [(
        "memory_remember",
        json!({"text": "Test marker is CEDAR-OTTER-1209-A"}),
    )];
    ask(&tmp, &a, cli, false, daemon.socket(), &old).await;
    let old_id = drawers.lock().expect("lock")[0].1.clone();

    let correction = json!({"text": "Test marker is CEDAR-OTTER-1209-B", "replaces": [old_id]});
    let (_, results) = ask(
        &tmp,
        &a,
        cli,
        false,
        daemon.socket(),
        &[("memory_remember", correction)],
    )
    .await;
    assert_eq!(rows(&drawers).len(), 2, "the old fact stays until the yes");
    say_yes(&tmp, &a, daemon.socket()).await;

    assert_eq!(
        rows(&drawers),
        vec![(own, "Test marker is CEDAR-OTTER-1209-B".into())]
    );
    // #13600: on the ask path only the owner's yes removes the drawer named.
    // #13439: said plainly; the id stays in its own field.
    // #13322: the model reads the result inside the untrusted-text fence.
    let result: Value = serde_json::from_str(fenced_body(&results[0])).expect("a JSON result");
    let outcome = result["outcome"].as_str().expect("an outcome");
    assert!(
        outcome.contains("The earlier version is kept until the owner says yes"),
        "{outcome}"
    );
    assert!(!outcome.contains(old_id.as_str()), "{outcome}");
    assert_eq!(result["replaces_pending"], json!([old_id]), "{result}");
}

/// Why: #13138 item 5 — the model replied "updated, expiring tonight" over
/// a write that replaced nothing and set no expiry. Each write result says
/// whether it added or replaced and whether an expiry was set; an
/// `expires_at` without a `fact_key` is refused and saves nothing.
#[tokio::test]
async fn a_write_result_states_what_was_replaced_and_whether_it_expires() {
    use crate::tools::assistant_memory::execute_in_palace;
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let own = own_palace_of(&a).expect("own palace");
    // #13600: an ask drops both labels, so the shared write path is called here.
    let mut results: Vec<String> = Vec::new();
    for args in [
        json!({"text": "Marker expires tonight", "expires_at": "2026-12-10T05:00:00Z"}),
        json!({"text": "Marker is OAK"}),
        json!({"text": "Marker is PINE", "fact_key": "test:marker/value",
               "expires_at": "2026-12-10T05:00:00Z"}),
    ] {
        let write = execute_in_palace(daemon.socket(), "home-a", &own, "memory_remember", args);
        results.push(write.await.content().to_string());
    }
    assert_eq!(results.len(), 3, "{results:?}");
    // Refused, never stored without its expiry.
    assert!(results[0].contains("nothing was saved"), "{results:?}");
    assert!(results[0].contains("no expiry was set"), "{results:?}");
    // A plain write adds and does not expire.
    assert!(results[1].contains("Saved as a new fact"), "{results:?}");
    assert!(
        results[1].contains("No earlier version was replaced"),
        "{results:?}"
    );
    assert!(results[1].contains("It does not expire"), "{results:?}");
    // A slot write replaces the slot's fact and expires when asked.
    assert!(
        results[2].contains("It replaces any earlier version of this fact"),
        "{results:?}"
    );
    assert!(
        results[2].contains("It expires at 2026-12-10T05:00:00Z"),
        "{results:?}"
    );
    let texts: Vec<_> = rows(&drawers).into_iter().map(|r| r.1).collect();
    assert_eq!(texts, ["Marker is OAK", "Marker is PINE"]);
}

/// Why: #13439 criterion 1 — the model repeated "Stored as drawer <id> in
/// slot ..." to the owner. A save's outcome says what was saved in plain
/// words, once, with no drawer, id, slot or palace term, and asks for a plain
/// reply; the drawer id stays in the result's own field for a request for
/// details.
#[tokio::test]
async fn a_saved_fact_result_reads_plainly_and_keeps_the_id_apart() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let (_, results) = ask(
        &tmp,
        &a,
        Some(AskOrigin::Cli),
        false,
        daemon.socket(),
        &[
            ("memory_remember", json!({"text": "Parking spot is B12"})),
            (
                "memory_remember",
                json!({"text": "Daughter is Ada", "fact_key": SLOT}),
            ),
        ],
    )
    .await;
    assert_eq!(results.len(), 2, "{results:?}");
    let stored: Vec<String> = drawers
        .lock()
        .expect("lock")
        .iter()
        .map(|r| r.1.clone())
        .collect();
    for (text, id) in results.iter().zip(&stored) {
        // #13322: the model reads the result inside the untrusted-text fence.
        let result: Value = serde_json::from_str(fenced_body(text)).expect("a JSON result");
        let outcome = result["outcome"].as_str().expect("an outcome");
        let (said, how) = outcome
            .split_once(" Tell the owner")
            .expect("reply guidance");
        assert!(said.starts_with("Saved"), "{outcome}");
        assert_eq!(said.matches("Saved").count(), 1, "{outcome}");
        assert!(!said.contains(id.as_str()), "{outcome}");
        super::memory_forget_tests::assert_plain(said);
        assert!(how.contains("plain words"), "{outcome}");
        assert_eq!(result["result"]["id"], json!(id), "{result}");
    }
}

/// Why: #12453 M47 — a home copied from `izzie` to `izzie2` carries izzie's
/// pinned `state.json`. The ask path refuses that pin, so izzie2 neither
/// reads, writes nor forgets in izzie's palace; izzie's fact survives.
#[tokio::test]
async fn a_copied_pin_is_refused_on_the_ask_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let izzie = home(&tmp, "izzie");
    let copy = home(&tmp, "izzie2");
    let palace = own_palace_of(&izzie).expect("izzie's palace");
    let pin = format!(
        r#"{{"assistant_id":"izzie","namespace":"{palace}","revision":"r","cross_palace_query":false}}"#
    );
    for h in [&izzie, &copy] {
        let state = h.path().join("stores/memory-policy/state.json");
        std::fs::create_dir_all(state.parent().expect("parent")).expect("mkdir");
        std::fs::write(state, &pin).expect("write pin");
    }
    assert_eq!(own_palace_of(&izzie).as_deref(), Ok(palace.as_str()));
    // The reads and the write tools both take this one resolution.
    let refused = own_palace_of(&copy).expect_err("a copied pin resolves no palace");
    assert!(refused.contains("does not match"), "{refused}");

    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);
    let (_, saved) = ask(
        &tmp,
        &izzie,
        cli,
        false,
        daemon.socket(),
        &[("memory_remember", json!({"text": "Izzie's fact"}))],
    )
    .await;
    assert!(saved[0].contains("stored"), "{saved:?}");
    let drawer = drawers.lock().expect("lock")[0].1.clone();

    let ((_, results), flags, log) = with_error_log(ask(
        &tmp,
        &copy,
        cli,
        false,
        daemon.socket(),
        &[
            ("memory_remember", json!({"text": "Copy's fact"})),
            ("memory_forget", json!({"drawer_id": drawer})),
            ("memory_list", json!({})),
        ],
    ))
    .await;
    assert_eq!(results.len(), 3, "{results:?}");
    assert_eq!(flags.len(), 3, "{log}");
    // #13439: each refusal is plain words; the pin mismatch is logged.
    for (result, flag) in results.iter().zip(flags) {
        let lead = assert_plain_error(result, flag, &[palace.as_str()], "does not match");
        assert_eq!(lead, MEMORY_UNAVAILABLE.to_lowercase(), "{results:?}");
    }
    assert_logged(&log, "does not match");
    assert_eq!(rows(&drawers), vec![(palace, "Izzie's fact".into())]);
}

/// An agents dir with an `assistant` base and one instance per name.
fn agents_dir(tmp: &tempfile::TempDir, names: &[&str]) -> std::path::PathBuf {
    let dir = tmp.path().join("agents");
    std::fs::create_dir_all(&dir).expect("mkdir agents");
    let base = "[agent]\nname='assistant'\nrole='assistant'\nmodel='fixture'\ndescription='fixture'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='fixture'\n";
    std::fs::write(dir.join("assistant.toml"), base).expect("write base");
    for name in names {
        let config = base.replace(
            "name='assistant'",
            &format!("name='{name}'\nextends='assistant'"),
        );
        std::fs::write(dir.join(format!("{name}.toml")), config).expect("write instance");
    }
    dir
}

/// Why: #12453 M47 — an `agent.toml` that exists but does not parse refuses
/// the own palace, where it used to read as "no bindings" and send a bound
/// assistant to `assistant-<hash>`; a missing one keeps the derived palace.
#[test]
fn a_malformed_agent_toml_refuses_the_own_palace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let dirs = vec![agents_dir(&tmp, &[])];
    assert_eq!(
        own_palace_in(&dirs, &a),
        Ok(crate::assistants::derived_palace("home-a")),
        "a missing agent.toml keeps the derived palace"
    );
    std::fs::write(
        dirs[0].join("home-a.toml"),
        "[[stores]]\nname = 'a'\npalace = 'cto'\n[[stores\n",
    )
    .expect("write malformed");
    let refused = own_palace_in(&dirs, &a).expect_err("a malformed agent.toml is refused");
    assert!(refused.contains("does not parse"), "{refused}");
}

/// Why: #12453 M47 (check C3) — two homes naming the same `[memory] palace`
/// get no usable memory write: the ask path runs the tool path's "also bound
/// to another assistant" check before the write tools hold a palace.
#[test]
fn two_homes_sharing_a_palace_get_no_memory_write() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dirs = vec![agents_dir(&tmp, &["home-a", "home-b"])];
    // The policy store refuses a symlinked path, such as macOS `/var`.
    let root = tmp.path().canonicalize().expect("canonical").join("homes");
    let home = |id: &str| {
        let home = AssistantHome::under(&root, AssistantInstanceId::new(id).expect("valid id"));
        home.ensure().expect("ensure");
        home
    };
    let (a, b) = (home("home-a"), home("home-b"));
    std::fs::write(a.config_path(), "[memory]\npalace = \"shared\"\n").expect("config a");
    assert_eq!(
        write_palace_in(&dirs, &a, checked_palace_in(&dirs, &a)).map(|own| own.name),
        Ok("shared".to_string()),
        "control: an unshared palace is writable"
    );

    std::fs::write(b.config_path(), "[memory]\npalace = \"shared\"\n").expect("config b");
    for (me, other) in [(&a, "home-b"), (&b, "home-a")] {
        let shared = OwnPalace {
            name: "shared".into(),
            reached: "shared".into(),
        };
        let refused =
            write_palace_in(&dirs, me, Ok(shared)).expect_err("a shared palace is refused");
        assert!(
            refused.contains(&format!("also bound to {other}")),
            "{refused}"
        );
    }
}

/// Why: #12453 M47 — recall refuses a shared palace as the write path does,
/// so A never reads B's facts through a palace both name.
#[test]
fn two_homes_sharing_a_palace_get_no_memory_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dirs = vec![agents_dir(&tmp, &["home-a", "home-b"])];
    let root = tmp.path().canonicalize().expect("canonical").join("homes");
    let home = |id: &str| {
        let home = AssistantHome::under(&root, AssistantInstanceId::new(id).expect("valid id"));
        home.ensure().expect("ensure");
        home
    };
    let (a, b) = (home("home-a"), home("home-b"));
    std::fs::write(a.config_path(), "[memory]\npalace = \"shared\"\n").expect("config a");
    assert_eq!(
        own_palace_in(&dirs, &a).as_deref(),
        Ok("shared"),
        "control: an unshared palace resolves"
    );

    std::fs::write(b.config_path(), "[memory]\npalace = \"shared\"\n").expect("config b");
    let refused = own_palace_in(&dirs, &a).expect_err("a shared palace is refused for reads");
    assert!(refused.contains("also bound to home-b"), "{refused}");
}

/// Why: #14335 — a pin that cannot be read refuses, and the logged reason
/// names its assistant and the fault, but quotes nothing of the file.
#[test]
fn a_bad_pin_of_another_assistant_is_named_without_its_content() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (a, b) = (home(&tmp, "home-a"), home(&tmp, "home-b"));
    let state = b.path().join("stores/memory-policy/state.json");
    std::fs::create_dir_all(state.parent().expect("parent")).expect("mkdir");
    std::fs::write(state, r#"{"assistant_id":"home-b","revision":"b-notes""#).expect("pin");
    // #14550: one folder, so home-b gets its agent config in the second pass only.
    for (names, configured) in [(&["home-a"][..], false), (&["home-a", "home-b"][..], true)] {
        let dirs = vec![agents_dir(&tmp, names)];
        assert_eq!(dirs[0].join("home-b.toml").exists(), configured);
        let refused = own_palace_in(&dirs, &a).expect_err("a bad pin refuses");
        assert!(refused.contains("assistant home-b"), "{refused}");
        assert!(refused.contains("bad pin"), "{refused}");
        assert!(!refused.contains("b-notes"), "{refused}");
    }
}

/// Why: #14335 — a fault outside `[[stores]]` in another assistant's agent
/// config hides no claim: its palace is refused, any other works. Without a
/// `[[stores]]` table the inherited claim is not known, so memory stops.
#[test]
fn a_fault_elsewhere_in_another_agent_config_leaves_memory_working() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let dirs = vec![agents_dir(&tmp, &["home-a", "home-b"])];
    let path = dirs[0].join("home-b.toml");
    let broken = std::fs::read_to_string(&path)
        .expect("read")
        .replace("max_tokens=128", "max_tokens='many'");
    std::fs::write(&path, &broken).expect("write");
    let refused = own_palace_in(&dirs, &a).expect_err("the inherited claim is not known");
    assert!(refused.contains("assistant home-b"), "{refused}");
    assert!(!refused.contains("many"), "{refused}");

    let stores = "\n[[stores]]\nname='home-b'\npalace='b-notes'\n";
    std::fs::write(&path, format!("{broken}{stores}")).expect("write");
    own_palace_in(&dirs, &a).expect("the own palace works");
    std::fs::write(a.config_path(), "[memory]\npalace = \"b-notes\"\n").expect("config a");
    own_palace_in(&dirs, &a).expect_err("the claim is still seen");
}

/// Why: #14335 — once another home, here one without an agent config, is
/// bound to the palace, an ask saves, lists and forgets nothing in it. The
/// save before that is the control: the own palace works.
#[tokio::test]
async fn a_palace_bound_to_another_home_gets_no_memory_write() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (a, b) = (home(&tmp, "home-a"), home(&tmp, "home-b"));
    let shared = "[memory]\npalace = \"shared\"\n";
    std::fs::write(a.config_path(), shared).expect("config a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let daemon = slot_daemon(drawers.clone()).await;
    let cli = Some(AskOrigin::Cli);
    let save = [("memory_remember", json!({"text": "First fact"}))];
    let (_, saved) = ask(&tmp, &a, cli, false, daemon.socket(), &save).await;
    assert!(saved[0].contains("stored"), "{saved:?}");
    let drawer = drawers.lock().expect("lock")[0].1.clone();

    std::fs::write(b.config_path(), shared).expect("config b");
    let calls = [
        ("memory_remember", json!({"text": "Second fact"})),
        ("memory_forget", json!({"drawer_id": drawer})),
        ("memory_list", json!({})),
    ];
    let ((_, results), flags, log) =
        with_error_log(ask(&tmp, &a, cli, false, daemon.socket(), &calls)).await;

    assert_eq!(results.len(), 3, "{results:?}");
    let reason = "another assistant is bound to it";
    for (result, flag) in results.iter().zip(flags) {
        let ids = ["shared", "home-b", "First fact"];
        let lead = assert_plain_error(result, flag, &ids, reason);
        assert_eq!(lead, MEMORY_UNAVAILABLE.to_lowercase(), "{results:?}");
    }
    assert_logged(&log, reason);
    assert_eq!(rows(&drawers), vec![("shared".into(), "First fact".into())]);
}

/// Why: #12453 R2 — "recall in a new chat after restart" must come from the
/// palace; an answer could also come from `ask-turns.jsonl` replay or
/// [`crate::ask::recall_block`], which survive a restart too.
/// What: the palace holds the fact and the home has no turn log; an
/// owner-channel ask in a new window thread calls `memory_list`. The fact is
/// in no message of the first model request, and the turn's `memory_list`
/// result carries it from the daemon.
/// Test: itself.
#[tokio::test]
async fn an_ask_in_a_new_thread_recalls_from_the_palace_not_the_turn_log() {
    const TOKEN: &str = "zephyr-4417";
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let fact = format!("The owner's locker code is {TOKEN}");
    let drawers: Drawers = Arc::new(Mutex::new(vec![(own, "d900".to_string(), None, fact)]));
    let daemon = slot_daemon(drawers.clone()).await;
    let log = crate::ask::TurnLog::for_home(&a);
    assert!(
        !log.path().exists(),
        "precondition: the home has no turn log"
    );

    let llm = Arc::new(Scripted::new(vec![
        tool_call("memory_list", json!({})),
        text("Your locker code is on file."),
    ]));
    let engine = AskEngine::new(a.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_thread_key(Some("new-chat-r2".into()))
        .with_origin(Some(AskOrigin::Cli));
    TEST_SOCKET
        .scope(
            daemon.socket().to_path_buf(),
            engine.ask("What is my locker code?"),
        )
        .await
        .expect("the ask answers");

    let requests = llm.requests();
    let first: Vec<String> = requests[0]
        .messages
        .iter()
        .filter_map(|m| m.content.clone())
        .collect();
    assert!(
        !first.iter().any(|m| m.contains(TOKEN)),
        "the fact reached the model before any memory read: {first:?}"
    );
    let results: Vec<String> = requests
        .last()
        .map(|r| {
            r.messages
                .iter()
                .filter(|m| m.role == "tool")
                .filter_map(|m| m.content.clone())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(results.len(), 1, "one memory read: {results:?}");
    assert!(
        results[0].contains(TOKEN),
        "the memory read did not return the palace's fact: {results:?}"
    );
}

/// Why: #13432 criterion 1 — the owner list tool always asks the daemon to
/// hide retired drawers, even when the model asks to see them. The model's
/// `hide_retired: false` is refused by the strict list schema before any
/// call reaches the daemon; the list that does reach it asks to hide.
#[tokio::test]
async fn an_owner_list_hides_retired_whatever_the_model_asks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let lists = Lists::default();
    let daemon = listing_daemon(drawers.clone(), lists.clone()).await;
    let calls = [
        ("memory_remember", json!({"text": "Parking spot is B12"})),
        ("memory_list", json!({"hide_retired": false})),
        ("memory_list", json!({})),
    ];

    let (_, results) = ask(
        &tmp,
        &a,
        Some(AskOrigin::Cli),
        false,
        daemon.socket(),
        &calls,
    )
    .await;

    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        results[1].contains("unexpected property 'hide_retired'"),
        "the strict list schema took the model's opt-out: {results:?}"
    );
    assert_eq!(lists.hide_retired(), vec![json!(true)], "{results:?}");
    assert!(results[2].contains("Parking spot is B12"), "{results:?}");
}

/// Why: #13432 criterion 3 — a daemon older than `hide_retired` ignores it
/// and lists retired drawers, so a list reply without the echo is a failed
/// read: no drawer reaches the model, the lead is the plain read failure, and
/// the log names the trusty-memory version needed.
#[tokio::test]
async fn an_owner_list_without_the_daemon_echo_shows_no_memory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let drawers: Drawers = Arc::new(Mutex::new(Vec::new()));
    let lists = Lists {
        no_echo: true,
        ..Lists::default()
    };
    let daemon = listing_daemon(drawers.clone(), lists.clone()).await;
    let calls = [
        ("memory_remember", json!({"text": "Parking spot is B12"})),
        ("memory_list", json!({})),
    ];

    let ((_, results), flags, log) = with_error_log(ask(
        &tmp,
        &a,
        Some(AskOrigin::Cli),
        false,
        daemon.socket(),
        &calls,
    ))
    .await;

    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(lists.hide_retired(), vec![json!(true)], "{results:?}");
    let needed = format!("trusty-memory {HIDE_RETIRED_SINCE}");
    let lead = assert_plain_error(&results[1], flags[1], &[own.as_str()], &needed);
    assert_eq!(lead, READ_FAILED.to_lowercase(), "{results:?}");
    assert!(
        !results[1].contains("B12"),
        "a drawer reached the model: {results:?}"
    );
    assert_logged(&log, &needed);
}

/// A daemon whose every call fails with `code` and `message` (#14052).
async fn refusing_daemon(code: i64, message: String) -> crate::uds_mock::MockMemoryDaemon {
    crate::uds_mock::spawn(move |_: &str, _: Value| {
        let message = message.clone();
        Box::pin(async move { Err(crate::uds_mock::RpcError::new(code, message)) })
    })
    .await
}

/// Why: #14052 criterion 1 — on an owner ask, `memory_list` of an own palace
/// not yet created answered the read-failed lead; it now finds nothing saved,
/// as the ask's MCP reads do (#13470). Fail-Open Check: another palace's
/// absence and any other daemon error still lead with the read failure.
#[tokio::test]
async fn an_owner_list_of_an_own_palace_not_yet_created_finds_nothing_saved() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "home-a");
    let own = own_palace_of(&a).expect("own palace");
    let cases = [
        (-32004, format!("palace not found: {own}"), true),
        (-32004, format!("palace not found: {own}-archive"), false),
        (-32004, "palace not found: home-b".to_string(), false),
        (
            -32603,
            "internal error: the drawer store is locked".into(),
            false,
        ),
    ];
    for (code, message, empty) in cases {
        let daemon = refusing_daemon(code, message.clone()).await;
        let calls = [("memory_list", json!({}))];
        let cli = Some(AskOrigin::Cli);
        let ((_, results), flags) =
            with_error_flags(ask(&tmp, &a, cli, false, daemon.socket(), &calls)).await;
        assert_eq!(results.len(), 1, "{message}: {results:?}");
        if empty {
            assert!(!flags[0], "{message}: {results:?}");
            assert!(
                results[0].contains("Nothing is saved in memory yet"),
                "{message}: {results:?}"
            );
        } else {
            let lead = assert_plain_error(&results[0], flags[0], &[own.as_str()], &message);
            assert_eq!(lead, READ_FAILED.to_lowercase(), "{message}");
        }
    }
}
