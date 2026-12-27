//! `all_tools` and `execute_tool`: the chat assistant's tool surface.
//!
//! Why this file exists (#6286): these tests lived in `web::tests::chat_tests`
//! beside three endpoint tests that drove an axum router. Nothing here ever
//! did — they call `crate::chat::all_tools` and `execute_tool` directly — so
//! the router's removal moved them rather than costing them. The three
//! endpoint tests they sat with are covered on the socket instead, by
//! `rpc_chat_providers_answers_both_upstreams` and
//! `rpc_messages_send_list_and_mark_read_round_trip` in
//! `crate::transport::uds::tests`; chat-session CRUD is a dispatcher method
//! (`chat_session_*`) rather than a folded one, so it goes through the
//! fallback and needs no separate wire test.

use crate::engine::palace::PalaceId;
use crate::engine::store::VectorStore;
use serde_json::json;

/// Build a fresh `AppState` rooted in an ephemeral tempdir.
fn test_state() -> crate::AppState {
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    std::mem::forget(tmp);
    // #88: bypass the project-slug enforcement gate.
    // SAFETY: every test in this process wants the same idempotent "1".
    unsafe {
        std::env::set_var("TRUSTY_SKIP_PALACE_ENFORCEMENT", "1");
    }
    let state = crate::AppState::new(root);
    state.set_ready();
    state
}

/// Why: The chat assistant's tool surface is part of the public API — any
/// drift in tool names or required-argument lists is a breaking change for
/// the UI and any external automation. Pin the shape here so a refactor
/// has to acknowledge it.
/// What: Snapshots the names + every tool's `required` array.
/// Test: This test itself.
#[test]
fn all_tools_returns_expected_set() {
    let tools = super::tools::all_tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "list_palaces",
            "get_palace",
            "recall_memories",
            "list_drawers",
            "kg_query",
            "get_config",
            "get_status",
            "get_dream_status",
            "get_palace_dream_status",
            "create_memory",
            "kg_assert",
            "memory_recall_all",
        ]
    );
    // Every tool's `parameters` must be a JSON Schema object with a
    // `required` array (possibly empty).
    for t in &tools {
        assert_eq!(
            t.parameters["type"], "object",
            "tool {} schema type",
            t.name
        );
        assert!(
            t.parameters["required"].is_array(),
            "tool {} required not array",
            t.name
        );
    }
}

/// Why: `execute_tool` is the bridge between the model's tool_call
/// arguments and the live Rust core. We exercise the happy path
/// (`list_palaces` on an empty registry returns `[]`) and the unknown-
/// tool path (returns `{"error": "..."}`) to lock down both branches.
/// What: Calls execute_tool against a fresh `AppState`.
/// Test: This test itself.
#[tokio::test]
async fn execute_tool_dispatches_known_tools() {
    let state = test_state();
    let result = super::tools::execute_tool("list_palaces", "{}", &state).await;
    assert!(
        result.is_array(),
        "list_palaces should be array, got {result}"
    );
    assert_eq!(result.as_array().unwrap().len(), 0);

    let unknown = super::tools::execute_tool("not_a_tool", "{}", &state).await;
    assert!(
        unknown["error"]
            .as_str()
            .unwrap_or("")
            .contains("unknown tool"),
        "expected unknown-tool error, got {unknown}"
    );

    let missing = super::tools::execute_tool("get_palace", "{}", &state).await;
    assert!(
        missing["error"]
            .as_str()
            .unwrap_or("")
            .contains("palace_id"),
        "expected missing-arg error, got {missing}"
    );
}

/// Create a palace on `state` and return its name, for the chat KG tests.
fn seed_palace(state: &crate::AppState, name: &str) {
    let palace = crate::engine::palace::Palace {
        id: PalaceId::new(name),
        name: name.to_string(),
        description: None,
        created_at: chrono::Utc::now(),
        data_dir: state.data_root.join(name),
    };
    state
        .registry
        .create_palace(&state.data_root, palace)
        .expect("create palace");
}

/// Regression for [#4905](https://github.com/bobmatnyc/trusty-tools/issues/4905):
/// a standing rule the assistant is told to remember in chat must reach the
/// prompt context, not just storage.
///
/// Before the fix `execute_kg_assert` returned `{"status":"asserted"}` without
/// rebuilding the cache, so the user got a success report and a rule that
/// reached no later turn — ADR-0028's Tier S guarantee inverted. This assertion
/// on `formatted` found an empty string against the pre-fix commit.
#[tokio::test]
async fn chat_kg_assert_refreshes_prompt_cache() {
    let state = test_state();
    seed_palace(&state, "chatassert");
    let args = json!({
        "palace_id": "chatassert",
        "subject": "operator",
        "predicate": "has_convention",
        "object": "always branch off a freshly fetched origin/main",
    })
    .to_string();

    let result = super::tools::execute_tool("kg_assert", &args, &state).await;
    assert_eq!(result["status"], "asserted", "got {result}");

    let guard = state.prompt_context_cache.read().await;
    assert!(
        guard
            .formatted
            .contains("always branch off a freshly fetched origin/main"),
        "chat kg_assert did not reach the prompt cache; got: {:?}",
        guard.formatted
    );
}

/// Error arm for the chat path: a Tier S refusal is reported to the model as
/// `{"error": …}` and nothing is written.
///
/// The refusal text must survive consolidation intact — it is what tells the
/// model to retire a fact, so an opaque wrapper would break the recovery the
/// gate depends on.
#[tokio::test]
async fn chat_kg_assert_reports_tier_s_refusal_without_writing() {
    let state = test_state();
    seed_palace(&state, "chatreject");
    let over_long = "x".repeat(crate::prompt_facts::TIER_S_MAX_OBJECT_CHARS + 1);
    let args = json!({
        "palace_id": "chatreject",
        "subject": "operator",
        "predicate": "has_convention",
        "object": over_long,
    })
    .to_string();

    let result = super::tools::execute_tool("kg_assert", &args, &state).await;
    let err = result["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("Tier S fact rejected"),
        "expected the Tier S refusal text, got {result}"
    );

    let handle = state
        .registry
        .get(&PalaceId::new("chatreject"))
        .expect("palace handle");
    let stored = handle.kg.query_active("operator").await.expect("query");
    assert!(
        stored.is_empty(),
        "refused write reached storage: {stored:?}"
    );
    assert!(
        state.prompt_context_cache.read().await.triples.is_empty(),
        "refused write reached the prompt cache"
    );
}

/// Write one drawer through `memory_remember`, `age` in the past; its id.
async fn remember_aged(
    state: &crate::AppState,
    palace: &str,
    text: &str,
    tags: &[&str],
    age: chrono::Duration,
) -> String {
    let args = json!({ "palace": palace, "text": text, "tags": tags, "force": true });
    let out = crate::tools::dispatch_tool(state, "memory_remember", args)
        .await
        .expect("memory_remember");
    let id = out["drawer_id"].as_str().expect("drawer_id").to_string();
    let handle = state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace))
        .expect("open palace");
    let mut drawers = handle.drawers.write();
    let drawer = drawers
        .iter_mut()
        .find(|d| d.id.to_string() == id)
        .expect("drawer present");
    drawer.created_at = chrono::Utc::now() - age;
    id
}

/// Why (#8246 review): the surface test drove the service methods, not the
/// chat entry points that now call them.
/// What: a 30-day-old snapshot and a fresh ruling on one subject. The chat
/// `recall_memories` tool, the chat `memory_recall_all` tool and the chat
/// context injection each rank the ruling above the snapshot, or drop it.
#[tokio::test]
async fn chat_recall_surfaces_rank_a_ruling_above_a_stale_snapshot() {
    let state = test_state();
    seed_palace(&state, "chatrank");
    let snapshot_text = "rust builder cap snapshot: the band allowed six builders as of 2026-09-01";
    let ruling_text = "Owner ruling 2026-10-01: at most four rust builders run at once";
    let snapshot = remember_aged(
        &state,
        "chatrank",
        snapshot_text,
        &["status", "resume-target"],
        chrono::Duration::days(30),
    )
    .await;
    let ruling = remember_aged(
        &state,
        "chatrank",
        ruling_text,
        &["bob-ruling"],
        chrono::Duration::zero(),
    )
    .await;
    let query = "rust builder cap";
    let rank = |rows: &serde_json::Value, id: &str| {
        rows.as_array()
            .expect("array")
            .iter()
            .position(|r| r["drawer_id"] == id)
    };

    let args = json!({ "palace_id": "chatrank", "query": query }).to_string();
    let out = super::tools::execute_tool("recall_memories", &args, &state).await;
    // #14232: the tool answers an object; the rows moved under `results`.
    let rows = out["results"].clone();
    let args = json!({ "q": query }).to_string();
    let all = super::tools::execute_tool("memory_recall_all", &args, &state).await;
    // #9299: the chat recall_all answers an object; its hits sit in `results`.
    let all = all["results"].clone();
    for (surface, rows) in [("recall_memories", &rows), ("memory_recall_all", &all)] {
        let (r, s) = (rank(rows, &ruling), rank(rows, &snapshot));
        assert!(r.is_some(), "{surface}: ruling recalled: {rows}");
        assert!(s.is_none() || r < s, "{surface}: ruling first: {rows}");
    }

    let context = super::handler::recall_context(&state, "chatrank", query).await;
    let r = context.find(ruling_text).expect("ruling in the context");
    assert!(
        context.find(snapshot_text).is_none_or(|s| r < s),
        "context injection: ruling first:\n{context}"
    );
}

/// The open wait the #11255 chat tests inject; far below [`CHAT_QUEUE_BOUND`].
const CHAT_OPEN_WAIT: std::time::Duration = std::time::Duration::from_millis(200);
/// The registry's open-queue bound in the #11255 chat tests; an inline open
/// waits this long on the held lock.
const CHAT_QUEUE_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// A state whose palace `name` exists on disk, is not resident, and opens
/// under a short open wait and queue bound (#11255).
fn stalled_chat_state(name: &str) -> crate::AppState {
    let mut state = test_state().with_recall_limits(crate::service::op_limits::RecallLimits {
        open_wait: CHAT_OPEN_WAIT,
        all_deadline: std::time::Duration::from_secs(20),
    });
    state.registry = std::sync::Arc::new(
        crate::engine::PalaceRegistry::from_env()
            .with_data_root(&state.data_root)
            .with_open_queue_timeout(CHAT_QUEUE_BOUND),
    );
    seed_palace(&state, name);
    state.registry.remove(&PalaceId::new(name));
    state
}

/// Why (#11255 review, F1): the chat `recall_memories` tool opened its palace
/// inline on the worker, so a queued open parked it for the whole queue bound
/// and then answered a generic error.
/// What: holds the palace's open lock and calls the tool on the test's
/// single-threaded runtime, where an inline open would block the only worker
/// until the queue bound. The tool must answer within the queue bound with
/// `kind: "palace_opening"`, `retryable: true`, and no rows.
/// Test: this function.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // #11255: holding the open lock is the point
async fn chat_recall_memories_answers_palace_opening_for_a_stalled_open() {
    let state = stalled_chat_state("chatopen");
    let gate = state
        .registry
        .open_lock_for_test(&PalaceId::new("chatopen"));
    let held = gate.lock();
    let started = std::time::Instant::now();
    let args = json!({ "palace_id": "chatopen", "query": "anything" }).to_string();
    let out = super::tools::execute_tool("recall_memories", &args, &state).await;
    let waited = started.elapsed();
    drop(held);
    assert_eq!(out["kind"], "palace_opening", "{out}");
    assert_eq!(out["retryable"], true, "{out}");
    assert_eq!(out["palace"], "chatopen", "{out}");
    assert!(out["error"].is_string(), "{out}");
    assert!(waited < CHAT_QUEUE_BOUND, "waited {waited:?}");
}

/// Why (#11255 review, F1): the per-message context injection swallowed a
/// failed recall into an empty context, which reads as "nothing relevant".
/// What: the same stalled open through `recall_context`; the context must
/// say the palace is still opening, within the queue bound.
/// Test: this function.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // #11255: holding the open lock is the point
async fn chat_context_says_a_stalled_palace_is_still_opening() {
    let state = stalled_chat_state("chatctx");
    let gate = state.registry.open_lock_for_test(&PalaceId::new("chatctx"));
    let held = gate.lock();
    let started = std::time::Instant::now();
    let context = super::handler::recall_context(&state, "chatctx", "anything").await;
    let waited = started.elapsed();
    drop(held);
    assert!(
        context.contains("palace 'chatctx' is still opening"),
        "context: {context}"
    );
    assert!(waited < CHAT_QUEUE_BOUND, "waited {waited:?}");
}

/// A palace with one drawer that holds `#5290` and exact lookup on (#14232).
async fn exact_chat_state(name: &str) -> (crate::AppState, String) {
    let state = test_state();
    seed_palace(&state, name);
    let zero = chrono::Duration::zero();
    remember_aged(&state, name, "a note about the garden", &[], zero).await;
    let id = remember_aged(&state, name, "closes #5290", &[], zero).await;
    state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(name))
        .expect("open palace")
        .set_exact_lookup(true);
    (state, id)
}

/// Why (#14232): the bare list could not say that a number was not found.
#[tokio::test]
async fn the_chat_tool_returns_the_report_beside_the_rows() {
    let (state, id) = exact_chat_state("chatexact").await;
    let ask = async |query: &str| {
        let args = json!({ "palace_id": "chatexact", "query": query }).to_string();
        super::tools::execute_tool("recall_memories", &args, &state).await
    };
    let out = ask("#5290").await;
    assert_eq!(out["results"][0]["drawer_id"], json!(id), "{out:#}");
    let held = &out["results"][0]["exact_match"][0];
    assert_eq!(
        *held,
        json!({ "literal": "#5290", "matched_in": "content" })
    );
    assert_eq!(out["text_search"]["state"], "ok");
    assert_eq!(out["text_search"]["note"], "1 shown of 1 that holds #5290.");
    let out = ask("#5291").await;
    assert_eq!(
        out["text_search"]["note"],
        "The search found no memory in this store that holds #5291."
    );
}

#[tokio::test]
async fn the_chat_context_ends_with_the_note() {
    let (state, _) = exact_chat_state("chatnote").await;
    let context = super::handler::recall_context(&state, "chatnote", "#5290").await;
    assert!(context.contains(") closes #5290\n"), "{context}");
    assert!(
        context.ends_with("- (memory search: 1 shown of 1 that holds #5290.)\n"),
        "{context}"
    );
    let context = super::handler::recall_context(&state, "chatnote", "the garden").await;
    assert!(!context.contains("memory search"), "{context}");
}

/// Section 7 "Failures": each one reaches the chat with its state and note,
/// also when the question has no number.
#[test]
fn every_failure_reaches_the_chat_tool_and_the_context() {
    use crate::engine::retrieval::{TextSearchReason as R, TextSearchReport};
    use crate::service::core_recall::RankedRecall;
    for (reason, state) in [
        (R::DrawersUnreadable, "partial"),
        (R::SimilarityLookupFailed, "partial"),
        (R::SupersessionLookupFailed, "partial"),
        (R::PalaceNotSearched, "partial"),
        (R::IndexIncomplete, "partial"),
        (R::ScanTimedOut, "failed"),
        (R::ScanFailed, "failed"),
    ] {
        let mut report = TextSearchReport::default();
        report.add_reason(reason);
        let note = report.note.clone();
        assert!(!note.is_empty(), "{reason:?} has a note");
        let ranked = RankedRecall {
            text_search: Some(report),
            ..RankedRecall::default()
        };
        let out = super::tools::recall_answer(&ranked);
        assert_eq!(out["text_search"]["state"], state, "{reason:?}");
        assert_eq!(out["text_search"]["note"], json!(note), "{reason:?}");
        let context = super::handler::context_lines(&ranked);
        assert_eq!(context, format!("- (memory search: {note})\n"));
    }
    let off = super::tools::recall_answer(&RankedRecall::default());
    assert_eq!(off, json!({ "results": [] }), "nothing is claimed when off");
}

/// Case S8 (#14232) on the chat tool and the chat context: the holder of the
/// term has the lowest similarity of all and is still in the answer.
#[tokio::test]
async fn the_chat_returns_the_holder_that_the_vector_search_misses() {
    let long = format!("{} Closes #5290.", "The build was green again. ".repeat(40));
    let status = "status: #5290 waits for a second review";
    let name = "the sort after fuse_bm25_into_recall uses the drawer id";
    let none: &[&str] = &[];
    let aged: &[&str] = &["status", "snapshot"];
    for (palace, query, text, tags, days) in [
        ("chat-n1", "#5290", long.as_str(), none, 0),
        ("chat-n7", "#5290", status, aged, 60),
        ("chat-i1", "fuse_bm25_into_recall", name, none, 0),
    ] {
        let state = test_state();
        seed_palace(&state, palace);
        let id = PalaceId::new(palace);
        let handle = state.registry.open_palace(&state.data_root, &id);
        let handle = handle.expect("open palace");
        handle.set_exact_lookup(true);
        let embedder = crate::engine::retrieval::shared_embedder().await;
        let embedder = embedder.expect("embedder");
        let vectors = embedder.embed_batch(&[query.to_string()]).await;
        let near = vectors.expect("embed").remove(0);
        for n in 0..40 {
            let note = format!("garden note {}", "x".repeat(n + 1));
            let zero = chrono::Duration::zero();
            let near_id = remember_aged(&state, palace, &note, &[], zero).await;
            let near_id = near_id.parse().expect("uuid");
            let written = handle.vector_store.upsert(near_id, near.clone()).await;
            written.expect("pin near");
        }
        let age = chrono::Duration::days(days);
        let holder = remember_aged(&state, palace, text, tags, age).await;
        let away = near.iter().map(|x| -x).collect();
        let holder_id = holder.parse().expect("uuid");
        let written = handle.vector_store.upsert(holder_id, away).await;
        written.expect("pin far");

        let args = json!({ "palace_id": palace, "query": query, "top_k": 5 }).to_string();
        let out = super::tools::execute_tool("recall_memories", &args, &state).await;
        assert_eq!(out["results"][0]["drawer_id"], json!(holder), "{palace}");
        let context = super::handler::recall_context(&state, palace, query).await;
        assert!(context.contains(text), "{palace}: {context}");
        assert!(context.contains("1 shown of 1 that holds"), "{palace}");
    }
}

/// Why: #14232 — an expired memory or one in the `prompts` room can hold the
/// number, so a finished search without a match is no proof that none does.
#[test]
fn the_memory_recall_tool_names_what_the_text_search_skips() {
    let tools = crate::tools::tool_definitions();
    let tools = tools["tools"].as_array().expect("tools");
    let recall = tools.iter().find(|t| t["name"] == "memory_recall");
    let text = recall.expect("memory_recall")["description"].as_str();
    let text = text.expect("a description");
    assert!(!text.contains("means that no memory holds it"), "{text}");
    assert!(
        text.contains("Expired memories and the `prompts` room are not searched."),
        "{text}"
    );
}

/// Why: #14232 — with exact lookup off the model must not take a missing
/// `text_search` for "no memory holds the number".
#[test]
fn the_recall_tool_says_what_a_missing_text_search_means() {
    let tools = super::tools::all_tools();
    let recall = tools.iter().find(|t| t.name == "recall_memories");
    let text = &recall.expect("recall_memories").description;
    assert!(
        text.contains("With no text_search in the result, no text search was made"),
        "{text}"
    );
}
