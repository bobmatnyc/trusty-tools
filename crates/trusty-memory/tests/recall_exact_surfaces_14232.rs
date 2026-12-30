//! The memory that holds the number or name asked for reaches the final
//! answer of every recall surface of this crate (#14232, case S8).
//!
//! Why: the tools demote, floor and cut after the engine's own cut, so an
//! exact match the engine guaranteed could still be lost.
//! What: cases N1, N7 and I1 on the MCP and service surfaces. Each fails when
//! the surface cuts by score alone. The chat surfaces are covered in
//! `chat::tools_tests`, the prompt hook in `commands::prompt_context`.
//! Test: this IS the test module.

mod recall_exact_support;
mod recall_support;

use recall_exact_support::{far, handle, seed};
use recall_support::{Surface, backdate, rank_of, recall_envelope, recall_on, state_with};
use serde_json::json;

const PALACE: &str = "project-a";
const SURFACES: [Surface; 5] = [
    Surface::McpRecall,
    Surface::McpRecallDeep,
    Surface::McpRecallAll,
    Surface::ServiceRecall,
    Surface::ServiceRecallAll,
];

/// N1: the only holder, with the number late in a long drawer, is first.
#[tokio::test]
async fn n1_the_holder_of_a_number_is_first_on_every_surface() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, "#5290").await;
    let long = format!("{} Closes #5290.", "The build was green again. ".repeat(40));
    let id = far(&state, PALACE, "#5290", &long, &[]).await;
    for surface in SURFACES {
        let hits = recall_on(&state, surface, PALACE, "#5290").await;
        assert_eq!(rank_of(&hits, id), Some(0), "{surface:?}: {hits:#?}");
    }
}

/// N7: an aged status note is the only holder; demotion must not lose it.
#[tokio::test]
async fn n7_an_aged_status_note_is_returned_on_every_surface() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, "#5290").await;
    let text = "status: #5290 waits for a second review";
    let id = far(&state, PALACE, "#5290", text, &["status", "snapshot"]).await;
    backdate(&state, PALACE, id, chrono::Duration::days(60));
    for surface in SURFACES {
        let hits = recall_on(&state, surface, PALACE, "#5290").await;
        assert!(rank_of(&hits, id).is_some(), "{surface:?}: {hits:#?}");
    }
    let args = json!({ "palace": PALACE, "query": "#5290", "min_score": 0.35 });
    let out = recall_envelope(&state, args).await;
    let hits = out["results"].as_array().expect("results");
    assert!(rank_of(hits, id).is_some(), "with a floor: {out:#}");
}

/// I1: the holder of a name is first.
#[tokio::test]
async fn i1_the_holder_of_a_name_is_first_on_every_surface() {
    let name = "fuse_bm25_into_recall";
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, name).await;
    let text = "the sort after fuse_bm25_into_recall uses the drawer id";
    let id = far(&state, PALACE, name, text, &[]).await;
    for surface in SURFACES {
        let hits = recall_on(&state, surface, PALACE, name).await;
        assert_eq!(rank_of(&hits, id), Some(0), "{surface:?}: {hits:#?}");
    }
}

/// With the switch off the same palace answers as before: by score only.
#[tokio::test]
async fn with_the_switch_off_no_surface_changes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, "#5290").await;
    let id = far(&state, PALACE, "#5290", "closes #5290", &[]).await;
    handle(&state, PALACE).set_exact_lookup(false);
    for surface in SURFACES {
        let hits = recall_on(&state, surface, PALACE, "#5290").await;
        assert_eq!(rank_of(&hits, id), None, "{surface:?}: {hits:#?}");
        assert!(
            hits.iter().all(|h| h.get("exact_match").is_none()),
            "{surface:?}: {hits:#?}"
        );
        let scores: Vec<f64> = hits.iter().filter_map(|h| h["score"].as_f64()).collect();
        assert!(
            scores.is_sorted_by(|a, b| a >= b),
            "{surface:?}: {scores:?}"
        );
    }
    let args = json!({ "palace": PALACE, "query": "#5290" });
    let out = recall_envelope(&state, args).await;
    assert!(out.get("text_search").is_none(), "{out:#}");
}
