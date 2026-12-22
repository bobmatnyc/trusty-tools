//! Pins the `memory_list` and `memory_recall` fields #13543 depends on.
//!
//! Why: the remember guard decides a `replaces` from the rows an in-turn
//! `memory_list` or `memory_recall` returned: `drawer_id`, `content` and
//! `fact_key`. A daemon or wrapper change that renames or drops one would
//! turn the guard into a silent refuse-all or, worse, an allow-all.
//! What: the captured rows ([`LIST_RESULT`], [`RECALL_RESULT`]) go through the
//! real wrapper (`execute_in_palace`) and through an ask turn; each test pins
//! the envelope, the row field names and which fields a recall row lacks.
//! Test: this module IS the test surface.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::memory_fixture::{COLOUR_ID, DAUGHTER_ID, DAUGHTER_SLOT, ask_calling, fixture_daemon};
use super::memory_write_tests::home;
use crate::ask::memory_read::own_palace_of;
use crate::ask::tool_fence::fenced_body;
use crate::tools::assistant_memory::execute_in_palace;

/// The field names of a `memory_list` row (sandbox trusty-memory 1.1.4).
const LIST_ROW_FIELDS: [&str; 12] = [
    "access_count",
    "accumulated_boost",
    "content",
    "created_at",
    "drawer_id",
    "drawer_type",
    "expires_at",
    "fact_key",
    "importance",
    "last_accessed_at",
    "tags",
    "verify",
];

/// The field names of a `memory_recall` row.
/// #13617: a recall row carries `palace_id` (#13776 data contract).
const RECALL_ROW_FIELDS: [&str; 11] = [
    "access_count",
    "accumulated_boost",
    "content",
    "drawer_id",
    "drawer_type",
    "importance",
    "last_accessed_at",
    "layer",
    "palace_id",
    "score",
    "tags",
];

/// The sorted key set of a JSON object.
fn keys(row: &Value) -> BTreeSet<String> {
    row.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

/// The field-name set `names` as owned strings.
fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_string()).collect()
}

/// A `memory_list` through the wrapper keeps the envelope and every row field:
/// `namespace`, `assistant`, then `result.drawers[]` with `drawer_id`,
/// `content`, `fact_key` (a string or `null`, never absent) and `tags`.
#[tokio::test]
async fn a_memory_list_through_the_wrapper_keeps_its_envelope_and_row_fields() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let fixture = fixture_daemon().await;

    let listed =
        match execute_in_palace(fixture.socket(), "izzie", &own, "memory_list", json!({})).await {
            trusty_agents_common::ToolResult::Success(text) => text,
            other => panic!("memory_list failed: {other:?}"),
        };

    let wrapped: Value = serde_json::from_str(&listed).expect("a JSON result");
    assert_eq!(wrapped["assistant"], json!("izzie"), "{wrapped}");
    assert!(wrapped["namespace"].is_string(), "{wrapped}");
    let result = &wrapped["result"];
    assert_eq!(result["palace"], json!(own), "{wrapped}");
    assert_eq!(result["truncated"], json!(false), "{wrapped}");
    let drawers = result["drawers"].as_array().expect("result.drawers");
    assert_eq!(drawers.len(), 3, "{wrapped}");
    for row in drawers {
        assert_eq!(keys(row), set(&LIST_ROW_FIELDS), "{row}");
        assert!(row["drawer_id"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(row["content"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(row["tags"].is_array(), "{row}");
        assert!(
            row["fact_key"].is_string() || row["fact_key"].is_null(),
            "{row}"
        );
    }
    // The slotted drawer names its slot; an unslotted one holds `null`.
    assert_eq!(drawers[0]["drawer_id"], json!(DAUGHTER_ID));
    assert_eq!(drawers[0]["fact_key"], json!(DAUGHTER_SLOT));
    assert_eq!(drawers[1]["drawer_id"], json!(COLOUR_ID));
    assert_eq!(drawers[1]["fact_key"], Value::Null);
    assert_eq!(drawers[1]["content"], json!("Favourite colour: teal"));
}

/// A `memory_recall` row through the wrapper keeps `drawer_id`, `content` and
/// `tags`, and carries NO `fact_key`: a guard that needs a slot must read the
/// list, never a recall row.
#[tokio::test]
async fn a_memory_recall_row_has_an_id_and_content_but_no_fact_key() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let own = own_palace_of(&a).expect("own palace");
    let fixture = fixture_daemon().await;
    let query = json!({"query": "what is the favourite colour"});

    let recalled =
        match execute_in_palace(fixture.socket(), "izzie", &own, "memory_recall", query).await {
            trusty_agents_common::ToolResult::Success(text) => text,
            other => panic!("memory_recall failed: {other:?}"),
        };

    let wrapped: Value = serde_json::from_str(&recalled).expect("a JSON result");
    let rows = wrapped["result"]["results"].as_array().expect("results");
    assert_eq!(rows.len(), 3, "{wrapped}");
    for row in rows {
        assert_eq!(keys(row), set(&RECALL_ROW_FIELDS), "{row}");
        assert!(row.get("fact_key").is_none(), "{row}");
        assert!(row["drawer_id"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(row["content"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(row["palace_id"], json!(own), "{row}");
    }
}

/// An ask turn's `memory_list` result, as the model sees it inside the
/// untrusted-text fence, still parses to the same rows.
#[tokio::test]
async fn an_ask_turns_memory_list_result_parses_to_the_captured_rows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let a = home(&tmp, "izzie");
    let fixture = fixture_daemon().await;

    let (results, _) = ask_calling(
        &tmp,
        &a,
        fixture.socket(),
        None,
        "What do you remember about me?",
        &[("memory_list", json!({}))],
        "Not much.",
    )
    .await;

    assert_eq!(results.len(), 1, "{results:?}");
    let wrapped: Value = serde_json::from_str(fenced_body(&results[0])).expect("a JSON result");
    let ids: Vec<&str> = wrapped["result"]["drawers"]
        .as_array()
        .expect("result.drawers")
        .iter()
        .filter_map(|row| row["drawer_id"].as_str())
        .collect();
    assert_eq!(&ids[..2], &[DAUGHTER_ID, COLOUR_ID], "{wrapped}");
    // A read stores and forgets nothing.
    assert!(fixture.texts().is_empty(), "{:?}", fixture.texts());
    assert!(fixture.forgotten().is_empty(), "{:?}", fixture.forgotten());
}
