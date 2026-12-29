//! What the recall answers say about the text search (#14232): the report, the
//! rulings of another store, `min_score`, `literals` and palaces not searched.
//!
//! Why: a caller must be able to tell "no memory holds it" from "not all
//! memories were checked".
//! What: section 7 "Failures" and the exemptions of section 3.2 of the hybrid
//! recall design, through the tools. Failures that need a broken store are in
//! `tools::recall_ops_tests`.
//! Test: this IS the test module.

mod recall_exact_support;
mod recall_support;

use recall_exact_support::{far, handle, pin, seed};
use recall_support::{rank_of, recall_envelope, remember, state_with, supersede};
use serde_json::{Value, json};
use trusty_memory::AppState;
use trusty_memory::tools::dispatch_tool;

const PALACE: &str = "project-a";
const RULINGS: &str = "rulings-a";

async fn ask(state: &AppState, query: &str) -> Value {
    recall_envelope(state, json!({ "palace": PALACE, "query": query })).await
}

fn rows(out: &Value) -> &[Value] {
    out["results"].as_array().expect("results")
}

/// The counts are taken after the last step that removes a row.
#[tokio::test]
async fn shown_is_counted_over_the_rows_of_the_answer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, "#5290").await;
    for n in ["first", "second", "third"] {
        far(&state, PALACE, "#5290", &format!("{n} part of #5290"), &[]).await;
    }
    let old = far(&state, PALACE, "#5290", "old text of #5290", &[]).await;
    let new = remember(&state, PALACE, "the new text", &[], None).await;
    supersede(&state, PALACE, old, new).await;

    let args = json!({ "palace": PALACE, "query": "#5290", "top_k": 2, "min_score": 0.35 });
    let out = recall_envelope(&state, args).await;
    let exact = rows(&out).iter().filter(|r| r.get("exact_match").is_some());
    assert_eq!(exact.count(), 2, "{out:#}");
    let count = &out["text_search"]["exact"][0];
    assert_eq!(count["found"], 3);
    assert_eq!(count["shown"], 2);
    assert_eq!(count["superseded"], 1);
    assert_eq!(out["text_search"]["state"], "ok");
    assert_eq!(out["text_search"]["note"], "2 shown of 3 that hold #5290.");
    assert_eq!(rank_of(rows(&out), old), None, "a replaced fact stays out");

    // A historical search returns it, after the live ones, and tagged.
    let args = json!({ "palace": PALACE, "query": "#5290", "include_superseded": true });
    let out = recall_envelope(&state, args).await;
    let at = rank_of(rows(&out), old).expect("the replaced drawer");
    assert_eq!(at, 3, "{out:#}");
    assert_eq!(rows(&out)[at]["superseded_by"], json!(new.to_string()));
    assert_eq!(out["text_search"]["exact"][0]["shown"], 3);
}

/// Section 3.2: also when the number stands inside a longer question.
#[tokio::test]
async fn a_replaced_holder_is_returned_on_request_in_a_longer_question() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    let query = "what did the garden team decide in #5290";
    seed(&state, PALACE, query).await;
    let text = "the old plan of the garden team was written down in #5290";
    let old = far(&state, PALACE, query, text, &[]).await;
    let text = "the garden team wrote a new plan for the whole season";
    let new = remember(&state, PALACE, text, &[], None).await;
    supersede(&state, PALACE, old, new).await;
    for asked in [true, false] {
        let args = json!({ "palace": PALACE, "query": query, "include_superseded": asked });
        let out = recall_envelope(&state, args).await;
        let at = rank_of(rows(&out), old);
        assert_eq!(at.is_some(), asked, "{out:#}");
        if let Some(at) = at {
            assert_eq!(rows(&out)[at]["superseded_by"], json!(new.to_string()));
        }
        assert_eq!(
            out["text_search"]["note"],
            "The only memory that holds #5290 was replaced."
        );
    }
}

#[tokio::test]
async fn a_number_no_memory_holds_is_said_and_only_then() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    seed(&state, PALACE, "#5290").await;
    let out = ask(&state, "#5290").await;
    assert_eq!(out["text_search"]["exact"][0]["found"], 0);
    assert_eq!(
        out["text_search"]["note"],
        "The search found no memory in this store that holds #5290."
    );
    // Nine numbers: one is not looked up, which is never silent.
    let nine: Vec<String> = (1..=9).map(|n| format!("#{n}001")).collect();
    let out = ask(&state, &nine.join(" ")).await;
    assert_eq!(out["text_search"]["state"], "partial");
    assert_eq!(out["text_search"]["reasons"], json!(["literal_skipped"]));
    assert_eq!(out["text_search"]["skipped"], json!(["#9001"]));
}

/// The caller sends the literals of a text it had to shorten.
#[tokio::test]
async fn supplied_literals_are_looked_up_beside_a_shorter_query() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &[]).await;
    let query = "what happened to the review";
    seed(&state, PALACE, query).await;
    let id = far(&state, PALACE, query, "closes #5290", &[]).await;
    for tool in ["memory_recall", "memory_recall_deep"] {
        let args = json!({ "palace": PALACE, "query": query, "literals": ["#5290"] });
        let out = dispatch_tool(&state, tool, args).await.expect(tool);
        assert!(rank_of(rows(&out), id).is_some(), "{tool}: {out:#}");
        assert_eq!(out["text_search"]["exact"][0]["shown"], 1, "{tool}");
        let args = json!({ "palace": PALACE, "query": query, "literals": "#5290" });
        let refused = dispatch_tool(&state, tool, args).await;
        assert!(refused.is_err(), "{tool}: a wrong type is never dropped");
    }
}

/// Section 3.2: a ruling of another store that holds the number is returned
/// below `min_score`, and the note names it apart from the counts.
#[tokio::test]
async fn a_ruling_in_another_store_that_holds_the_number_is_returned() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // A slow host must not cut the rulings search short.
    let state = state_with(&tmp, &[PALACE, RULINGS], &[RULINGS])
        .await
        .with_rulings_timeout(std::time::Duration::from_secs(60));
    seed(&state, PALACE, "#5290").await;
    seed(&state, RULINGS, "#5290").await;
    let text = "owner ruling: #5290 is settled";
    let id = far(&state, RULINGS, "#5290", text, &["ruling"]).await;
    let args = json!({ "palace": PALACE, "query": "#5290", "min_score": 0.7 });
    let out = recall_envelope(&state, args.clone()).await;
    let at = rank_of(rows(&out), id).unwrap_or_else(|| panic!("the ruling: {out:#}"));
    assert_eq!(rows(&out)[at]["palace_id"], RULINGS);
    assert_eq!(rows(&out)[at]["exact_match"][0]["literal"], "#5290");
    assert_eq!(out["text_search"]["exact"][0]["found"], 0);
    assert_eq!(
        out["text_search"]["note"],
        "The search found no memory in this store that holds #5290. A ruling in another store holds #5290."
    );
    // Off in the searched palace: the leg ranks as it did before.
    handle(&state, PALACE).set_exact_lookup(false);
    let out = recall_envelope(&state, args).await;
    assert_eq!(rank_of(rows(&out), id), None, "{out:#}");
    assert!(out.get("text_search").is_none());
}

/// A ninth number is not looked up in the rulings palace either. That palace
/// was searched, so the answer does not say that some memories were not.
#[tokio::test]
async fn nine_numbers_leave_a_healthy_rulings_palace_searched() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE, RULINGS], &[RULINGS])
        .await
        .with_rulings_timeout(std::time::Duration::from_secs(60));
    let eight: Vec<String> = (1..=8).map(|n| format!("#{n}001")).collect();
    let query = format!("{} #9001", eight.join(" "));
    seed(&state, PALACE, &query).await;
    seed(&state, RULINGS, &query).await;
    let text = format!("the garden team closed all of {}", eight.join(" and "));
    far(&state, PALACE, &query, &text, &[]).await;
    let out = ask(&state, &query).await;
    assert_eq!(out["text_search"]["state"], "partial");
    assert_eq!(
        out["text_search"]["reasons"],
        json!(["literal_skipped"]),
        "{out:#}"
    );
    let note = out["text_search"]["note"].as_str().expect("note");
    assert!(
        note.ends_with("holds #8001. Not looked up: #9001."),
        "{note}"
    );
}

#[tokio::test]
async fn a_missing_rulings_palace_makes_the_report_partial() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE], &["rulings-gone"]).await;
    seed(&state, PALACE, "#5290").await;
    let out = ask(&state, "#5290").await;
    assert_eq!(out["text_search"]["state"], "partial");
    assert_eq!(
        out["text_search"]["reasons"],
        json!(["palace_not_searched"])
    );
    assert_eq!(
        out["text_search"]["note"],
        "No match found, but some memories could not be checked."
    );
}

/// The cross-palace report sums the palaces, and one that was not searched is
/// never part of "no memory holds it".
#[tokio::test]
async fn a_palace_not_searched_makes_recall_all_partial() {
    const OTHER: &str = "project-b";
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = state_with(&tmp, &[PALACE, OTHER], &[]).await;
    seed(&state, PALACE, "#5290").await;
    let id = remember(&state, OTHER, "closes #5290", &[], None).await;
    pin(&state, OTHER, id, "#5290", 500, 0.05).await;
    handle(&state, OTHER).set_exact_lookup(true);
    let all = async || {
        let args = json!({ "q": "#5290" });
        let out = dispatch_tool(&state, "memory_recall_all", args).await;
        out.expect("memory_recall_all")
    };
    let out = all().await;
    assert_eq!(rank_of(rows(&out), id), Some(0), "{out:#}");
    assert_eq!(rows(&out)[0]["palace_id"], OTHER);
    assert_eq!(out["text_search"]["state"], "ok", "{out:#}");
    assert_eq!(out["text_search"]["note"], "1 shown of 1 that holds #5290.");

    // Not loaded: the default scope leaves it out and says so.
    state
        .registry
        .remove(&trusty_memory::engine::palace::PalaceId::new(OTHER));
    let out = all().await;
    assert_eq!(rank_of(rows(&out), id), None);
    assert_eq!(out["text_search"]["state"], "partial", "{out:#}");
    assert_eq!(
        out["text_search"]["note"],
        "No match found, but some memories could not be checked."
    );
}
