//! Every `memory_recall` and `memory_recall_deep` hit names its source palace
//! (#13536, step 1 of #13523).
//!
//! Why: a recall hit carried no palace field, so a caller could not tell its
//! own palace's drawer from a ruling folded in from a user-scope rulings
//! palace. A scoped caller that must refuse foreign drawers had nothing to
//! check.
//! What: each test builds an `AppState` on a `TempDir` through
//! `recall_support::state_with`, whose explicit rulings list stands in for
//! `TRUSTY_MEMORY_RULINGS_PALACES` without touching the process environment.
//! It recalls through `dispatch_tool`, so the byte-cap fold runs too, and
//! asserts `palace_id` on every row of the response. Covered: the fold path,
//! the no-fold path (including a historical search's superseded rows), the
//! degraded-rulings path, and both truncation outcomes of `max_bytes`.
//! Test: this IS the test module.

mod recall_support;

use recall_support::{rank_of, remember, state_with, supersede};
use serde_json::{Value, json};
use trusty_memory::AppState;
use trusty_memory::tools::dispatch_tool;
use uuid::Uuid;

const QUERY: &str = "issue titles name the symptom";

/// The two single-palace recall tools this issue covers.
const TOOLS: [&str; 2] = ["memory_recall", "memory_recall_deep"];

/// Two project notes on unrelated subjects, so every recall has own hits.
async fn seed_project(state: &AppState) {
    for text in [
        "Quokkas are photogenic marsupials on Rottnest Island",
        "Basalt columns form when thick lava cools slowly",
    ] {
        remember(state, "project-a", text, &[], None).await;
    }
}

/// The full response of `tool` on `project-a` for `QUERY`, with `extra`
/// arguments merged in.
async fn recall_with(state: &AppState, tool: &str, extra: Value) -> Value {
    let mut args = json!({ "palace": "project-a", "query": QUERY, "top_k": 5 });
    if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
        args.extend(extra.clone());
    }
    dispatch_tool(state, tool, args)
        .await
        .unwrap_or_else(|e| panic!("{tool}: {e:#}"))
}

/// The response's rows; fails when there are none, so no assertion over them
/// passes vacuously.
fn rows<'a>(tool: &str, out: &'a Value) -> &'a [Value] {
    let rows = out["results"]
        .as_array()
        .unwrap_or_else(|| panic!("{tool}: no results array: {out:#}"));
    assert!(
        !rows.is_empty(),
        "{tool}: the recall returned no hits: {out:#}"
    );
    rows
}

/// Every row whose drawer is not `except` names `palace`.
fn assert_every_row_names(tool: &str, out: &Value, palace: &str, except: Option<Uuid>) {
    let except = except.map(|id| id.to_string());
    for row in rows(tool, out) {
        if except.is_some() && row["drawer_id"].as_str() == except.as_deref() {
            continue;
        }
        assert_eq!(
            row["palace_id"].as_str(),
            Some(palace),
            "{tool}: every own hit names the target palace: {row:#}\nin {out:#}"
        );
    }
}

/// Why (#13536 AC2): with the rulings leg configured, a folded ruling must
/// name the rulings palace it came from and an own hit the palace the caller
/// named. Fails on the pre-fix code, where no row carries `palace_id`.
/// What: a project palace with two notes and a rulings palace with one ruling
/// on the query's subject; on both tools the ruling is recalled and labelled
/// `rulings-a`, and every other row is labelled `project-a`.
#[tokio::test]
async fn a_folded_ruling_names_its_source_palace_and_own_hits_the_target() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &["project-a", "rulings-a"], &["rulings-a"]).await;
    seed_project(&state).await;
    let ruling = remember(
        &state,
        "rulings-a",
        "issue titles name the symptom, never the proposed fix",
        &["bob-ruling", "standing-rule"],
        None,
    )
    .await;

    for tool in TOOLS {
        let out = recall_with(&state, tool, json!({})).await;
        let results = rows(tool, &out);
        let r = rank_of(results, ruling)
            .unwrap_or_else(|| panic!("{tool}: the ruling is folded in: {out:#}"));
        assert_eq!(
            results[r]["palace_id"].as_str(),
            Some("rulings-a"),
            "{tool}: a folded ruling names its source palace: {out:#}"
        );
        assert_every_row_names(tool, &out, "project-a", Some(ruling));
    }
}

/// Why (#13536 AC1/AC3): with no rulings leg every hit is an own hit, and a
/// historical search's superseded rows are hits too. Fails on the pre-fix
/// code, where no row carries `palace_id`.
/// What: no rulings palace configured; a plain recall and an
/// `include_superseded` recall on both tools. Every row, the superseded one
/// included, names `project-a`.
#[tokio::test]
async fn every_hit_names_the_target_palace_when_nothing_is_folded() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &["project-a"], &[]).await;
    seed_project(&state).await;
    let old = remember(&state, "project-a", "issue titles name the fix", &[], None).await;
    let new = remember(&state, "project-a", QUERY, &[], None).await;
    supersede(&state, "project-a", old, new).await;

    for tool in TOOLS {
        let plain = recall_with(&state, tool, json!({})).await;
        assert_every_row_names(tool, &plain, "project-a", None);

        let historical = recall_with(&state, tool, json!({ "include_superseded": true })).await;
        let results = rows(tool, &historical);
        let r = rank_of(results, old)
            .unwrap_or_else(|| panic!("{tool}: the superseded row is kept: {historical:#}"));
        assert_eq!(results[r]["superseded"], json!(true), "{historical:#}");
        assert_every_row_names(tool, &historical, "project-a", None);
    }
}

/// Why (#13536 AC3): a rulings palace that fails contributes nothing, and the
/// own hits it leaves must still be labelled. Fails on the pre-fix code, where
/// no row carries `palace_id`.
/// What: the leg names a palace that does not exist; on both tools the
/// response reports it in `rulings_degraded` and every row names `project-a`.
#[tokio::test]
async fn every_hit_names_the_target_palace_when_the_rulings_leg_degrades() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &["project-a"], &["rulings-ghost"]).await;
    seed_project(&state).await;

    for tool in TOOLS {
        let out = recall_with(&state, tool, json!({})).await;
        assert!(
            out.get("rulings_degraded").is_some(),
            "{tool}: the absent rulings palace is reported: {out:#}"
        );
        assert_every_row_names(tool, &out, "project-a", None);
    }
}

/// Why (#13536 AC1/AC4): the `max_bytes` fold drops whole rows from a
/// response that already carries `palace_id`, so every row it keeps must
/// still carry it, and the ceiling is measured over rows that include it.
/// Fails on the pre-fix code, where no row carries `palace_id`.
/// What: six long project notes. A ceiling of half the whole response forces
/// a fold, and every kept row names `project-a`; a one-byte ceiling cannot be
/// met, so the smallest fold ships oversized, and its rows name `project-a`
/// too.
#[tokio::test]
async fn a_truncated_recall_keeps_palace_id_on_every_kept_hit() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &["project-a"], &[]).await;
    let filler = "issue titles name the symptom and this note pads the body. ".repeat(8);
    for n in 0..6 {
        let text = format!("Note {n} on issue titles: {filler}");
        remember(&state, "project-a", &text, &[], None).await;
    }

    let whole = recall_with(&state, "memory_recall", json!({ "top_k": 6 })).await;
    let total = rows("memory_recall", &whole).len();
    let ceiling = serde_json::to_vec(&whole).expect("serialize").len() / 2;

    let folded = recall_with(
        &state,
        "memory_recall",
        json!({ "top_k": 6, "max_bytes": ceiling }),
    )
    .await;
    assert_eq!(folded["truncated"], json!(true), "{folded:#}");
    assert!(rows("memory_recall", &folded).len() <= total, "{folded:#}");
    // L0/L1 rows are never dropped, so a small palace can fold only to an
    // oversized response; when it did fold under the ceiling, the measured
    // body is the one that carries `palace_id`.
    let notice = folded["truncation_notice"].as_str().unwrap_or_default();
    if !notice.contains("exceeds the") {
        assert!(
            serde_json::to_vec(&folded).expect("serialize").len() <= ceiling,
            "the ceiling is measured over rows that carry palace_id: {folded:#}"
        );
    }
    assert_every_row_names("memory_recall", &folded, "project-a", None);

    let oversized = recall_with(
        &state,
        "memory_recall",
        json!({ "top_k": 6, "max_bytes": 1 }),
    )
    .await;
    assert_eq!(oversized["truncated"], json!(true), "{oversized:#}");
    assert_every_row_names("memory_recall", &oversized, "project-a", None);
}
