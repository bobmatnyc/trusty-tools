//! A search that names no `mode` never takes `Code` mode's prose / data
//! penalty, for every query intent (#11349).
//!
//! Why: `SearchQuery.mode` defaulted to `Code`, so an unset mode and an
//! explicit `mode: "code"` were the same value downstream. The Code→All
//! upgrade in `search()` covered only Conceptual, Definition and the balanced
//! intents, so a Usage or BugDebt query with no mode still dropped or 0.1x'd
//! every prose target and 0.2x'd every data target.
//! What: builds each query from JSON, the shape the HTTP and MCP surfaces
//! send, on a lexical-only stage so the ranking is deterministic. An unset
//! mode must score prose and data exactly as `mode: "all"` does; an explicit
//! `mode: "code"` must still keep them at or below the 0.1x / 0.2x penalty.
//! Test: this module.

use super::*;
use crate::core::classifier::{QueryClassifier, QueryIntent};
use std::collections::HashMap;

/// One query per intent the Code→All upgrade did not cover before #11349.
const QUERIES: [(&str, QueryIntent); 2] = [
    ("callers of authenticate", QueryIntent::Usage),
    ("TODO retry", QueryIntent::BugDebt),
];

const PROSE: &str = "docs/auth.md";
const DATA: &str = "config/auth.json";
const SOURCE: &str = "src/auth.rs";

/// A corpus where the prose and data files match every query term more often
/// than the source file does.
async fn corpus(on: &TestEngine) -> CodeIndexer {
    let idx = on.indexer(make_indexer()).await;
    for (file, body) in [
        (
            PROSE,
            "Callers of authenticate: authenticate is called by login. \
             TODO retry authenticate on failure, retry twice, then authenticate.",
        ),
        (
            DATA,
            "{\"authenticate\": \"callers of authenticate\", \"todo\": \"retry retry\"}",
        ),
        (
            SOURCE,
            "fn login() { authenticate(user); /* TODO retry */ }",
        ),
    ] {
        on.add(&idx, raw(&format!("{file}:1:1"), file, body))
            .await
            .expect("add chunk");
    }
    idx
}

/// Run `text` with `mode` (absent when `None`) and map each hit's
/// root-relative file to its score.
async fn scores(idx: &CodeIndexer, text: &str, mode: Option<&str>) -> HashMap<String, f32> {
    let mut body = serde_json::json!({
        "text": text,
        "top_k": 10,
        "expand_graph": false,
        "stage": "lexical",
    });
    if let Some(m) = mode {
        body["mode"] = serde_json::Value::from(m);
    }
    let q: SearchQuery = serde_json::from_value(body).expect("query json");
    let mut out = HashMap::new();
    for hit in idx.search(&q).await.expect("search") {
        let rel = [PROSE, DATA, SOURCE]
            .into_iter()
            .find(|f| hit.file.ends_with(f))
            .unwrap_or(hit.file.as_str())
            .to_string();
        out.insert(rel, hit.score);
    }
    out
}

/// #11349: an unset mode scores prose and data exactly as `mode: "all"` does,
/// for Usage and BugDebt queries alike.
///
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn unset_mode_never_penalises_prose_or_data_for_any_intent() {
    on_both(unset_mode_never_penalises_prose_or_data_for_any_intent_on).await;
}

async fn unset_mode_never_penalises_prose_or_data_for_any_intent_on(on: TestEngine) {
    let idx = corpus(&on).await;
    for (text, intent) in QUERIES {
        assert_eq!(
            QueryClassifier::classify_with_domain(text, &[]),
            intent,
            "fixture: {text:?} must classify as {intent:?}"
        );
        let all = scores(&idx, text, Some("all")).await;
        let unset = scores(&idx, text, None).await;
        for file in [PROSE, DATA] {
            let want = *all
                .get(file)
                .unwrap_or_else(|| panic!("fixture: {file} must match {text:?}: {all:?}"));
            let got = unset
                .get(file)
                .copied()
                .unwrap_or_else(|| panic!("{intent:?}: unset mode dropped {file}: {unset:?}"));
            assert!(
                (got - want).abs() <= f32::EPSILON * want.abs().max(1.0),
                "{intent:?}: unset mode penalised {file}: got {got}, all-mode {want}"
            );
        }
    }
}

/// #11349: an explicit `mode: "code"` keeps prose at or below 0.1x and data
/// at or below 0.2x of the all-mode score (a hard drop also satisfies this).
///
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn explicit_code_mode_still_penalises_prose_and_data() {
    on_both(explicit_code_mode_still_penalises_prose_and_data_on).await;
}

async fn explicit_code_mode_still_penalises_prose_and_data_on(on: TestEngine) {
    let idx = corpus(&on).await;
    for (text, intent) in QUERIES {
        let all = scores(&idx, text, Some("all")).await;
        let code = scores(&idx, text, Some("code")).await;
        assert!(
            code.contains_key(SOURCE),
            "{intent:?}: explicit code mode must keep the source file: {code:?}"
        );
        for (file, mult) in [(PROSE, 0.1_f32), (DATA, 0.2_f32)] {
            let full = *all
                .get(file)
                .unwrap_or_else(|| panic!("fixture: {file} must match {text:?}: {all:?}"));
            if let Some(got) = code.get(file) {
                assert!(
                    *got <= full * mult + f32::EPSILON,
                    "{intent:?}: explicit code mode lifted the penalty on {file}: \
                     got {got}, all-mode {full}, cap {mult}x"
                );
            }
        }
    }
}
