//! #9389: the `prompts` room is write-only for agents.
//!
//! Why: the room stores raw prompts for audit. Recall, prompt-context
//! injection (which calls `memory_recall`) and KG extraction must never hand
//! one back; writes, `memory_list` and `memory_forget` must keep working.
//! What: drives the real handlers through `dispatch_tool` against a temp
//! `AppState`. The text stored in `prompts` carries [`MARK`], and the recall
//! query repeats it, so a pre-fix recall ranks the prompt first.
//! Test: this IS the test module.

use super::*;

/// A token only the stored prompt carries.
const MARK: &str = "zebracrossing";

fn prompt_text() -> String {
    format!("{MARK} deploy the billing service to staging before the review tomorrow")
}

/// Create `palace` and store one prompt plus one ordinary drawer; returns the
/// prompt's drawer id.
async fn seed(state: &AppState, palace: &str) -> String {
    dispatch_tool(state, "palace_create", json!({ "name": palace }))
        .await
        .expect("palace_create");
    let res = dispatch_tool(
        state,
        "memory_remember",
        json!({ "palace": palace, "text": prompt_text(), "room": "prompts", "force": true }),
    )
    .await
    .expect("memory_remember prompts");
    assert_eq!(res["status"], "stored", "{res}");
    dispatch_tool(
        state,
        "memory_remember",
        json!({
            "palace": palace,
            "text": "the billing service deploys to staging through the release pipeline",
            "room": "Backend",
            "force": true,
        }),
    )
    .await
    .expect("memory_remember Backend");
    res["drawer_id"].as_str().expect("drawer_id").to_string()
}

/// Panic when any result row carries the prompt's text.
fn assert_no_prompt(res: &Value, what: &str) {
    let rows = res["results"].as_array().expect("results array");
    assert!(
        !rows
            .iter()
            .any(|r| r["content"].as_str().unwrap_or("").contains(MARK)),
        "{what} served a prompts drawer: {res}"
    );
}

/// `memory_recall` (and the prompt-context hook, which calls it) never serves
/// a prompts drawer, unscoped or with an explicit `room: "prompts"`.
#[tokio::test]
async fn memory_recall_never_serves_a_prompts_drawer() {
    let (state, _tmp) = test_state();
    seed(&state, "pr-recall").await;
    for args in [
        json!({ "palace": "pr-recall", "query": prompt_text() }),
        json!({ "palace": "pr-recall", "query": prompt_text(), "room": "prompts" }),
        json!({ "palace": "pr-recall", "query": prompt_text(), "room": "Prompts" }),
    ] {
        let res = dispatch_tool(&state, "memory_recall", args.clone())
            .await
            .expect("memory_recall");
        assert_no_prompt(&res, &format!("memory_recall {args}"));
    }
}

/// `memory_recall_deep` never serves a prompts drawer.
#[tokio::test]
async fn memory_recall_deep_never_serves_a_prompts_drawer() {
    let (state, _tmp) = test_state();
    seed(&state, "pr-deep").await;
    for args in [
        json!({ "palace": "pr-deep", "query": prompt_text() }),
        json!({ "palace": "pr-deep", "query": prompt_text(), "room": "prompts" }),
    ] {
        let res = dispatch_tool(&state, "memory_recall_deep", args.clone())
            .await
            .expect("memory_recall_deep");
        assert_no_prompt(&res, &format!("memory_recall_deep {args}"));
    }
}

/// `memory_recall_all` never serves a prompts drawer, shallow or deep.
#[tokio::test]
async fn memory_recall_all_never_serves_a_prompts_drawer() {
    let (state, _tmp) = test_state();
    seed(&state, "pr-all").await;
    for deep in [false, true] {
        let res = dispatch_tool(
            &state,
            "memory_recall_all",
            json!({ "q": prompt_text(), "deep": deep }),
        )
        .await
        .expect("memory_recall_all");
        assert_no_prompt(&res, &format!("memory_recall_all deep={deep}"));
    }
}

/// Every triple naming `drawer_id`, by subject or object.
async fn triples_naming(state: &AppState, palace: &str, drawer_id: &str) -> Vec<String> {
    let handle = open_palace_handle(state, palace).expect("open palace");
    handle
        .kg
        .list_active(10_000, 0)
        .await
        .expect("list_active")
        .into_iter()
        .filter(|t| t.subject.contains(drawer_id) || t.object.contains(drawer_id))
        .map(|t| format!("{} {} {}", t.subject, t.predicate, t.object))
        .collect()
}

/// The auto-extract on write derives no triple from a prompts drawer.
#[tokio::test]
async fn remember_into_prompts_extracts_no_triples() {
    let (state, _tmp) = test_state();
    let id = seed(&state, "pr-kgwrite").await;
    let found = triples_naming(&state, "pr-kgwrite", &id).await;
    assert!(found.is_empty(), "triples from a prompts drawer: {found:?}");
}

/// `kg-rebuild` derives no triple from a prompts drawer.
#[tokio::test]
async fn kg_rebuild_derives_nothing_from_a_prompts_drawer() {
    let (state, _tmp) = test_state();
    let id = seed(&state, "pr-kgrebuild").await;
    let summaries = crate::commands::kg_rebuild::rebuild_palaces(&state, Some("pr-kgrebuild"))
        .await
        .expect("rebuild_palaces");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].drawers_scanned, 1, "only the Backend drawer");
    let found = triples_naming(&state, "pr-kgrebuild", &id).await;
    assert!(found.is_empty(), "triples from a prompts drawer: {found:?}");
}

/// PR 2 depends on this: a write to `prompts` with an `expires_at` is stored.
#[tokio::test]
async fn writing_to_the_prompts_room_succeeds() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({ "name": "pr-write" }))
        .await
        .expect("palace_create");
    let expires = (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339();
    let res = dispatch_tool(
        &state,
        "memory_remember",
        json!({
            "palace": "pr-write",
            "text": prompt_text(),
            "room": "prompts",
            "expires_at": expires,
            "force": true,
        }),
    )
    .await
    .expect("memory_remember");
    assert_eq!(res["status"], "stored", "{res}");
    assert!(res["drawer_id"].as_str().is_some(), "{res}");
}

/// Kept readable on purpose: `memory_list` is the audit verb and
/// `memory_forget` the removal verb, so both still reach a prompts drawer.
#[tokio::test]
async fn memory_list_and_forget_still_reach_a_prompts_drawer() {
    let (state, _tmp) = test_state();
    let id = seed(&state, "pr-list").await;
    let listed = dispatch_tool(
        &state,
        "memory_list",
        json!({ "palace": "pr-list", "room": "prompts", "limit": 10 }),
    )
    .await
    .expect("memory_list");
    let drawers = listed["drawers"].as_array().expect("drawers array");
    assert_eq!(drawers.len(), 1, "{listed}");
    assert_eq!(drawers[0]["drawer_id"], id.as_str());

    dispatch_tool(
        &state,
        "memory_forget",
        json!({ "palace": "pr-list", "drawer_id": id }),
    )
    .await
    .expect("memory_forget");
    let listed = dispatch_tool(
        &state,
        "memory_list",
        json!({ "palace": "pr-list", "room": "prompts", "limit": 10 }),
    )
    .await
    .expect("memory_list");
    assert_eq!(
        listed["drawers"].as_array().map(Vec::len),
        Some(0),
        "{listed}"
    );
}
