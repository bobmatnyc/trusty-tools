//! Own-palace hits on the bound `memory_recall_deep` path (#13549).
//!
//! Why: the #13523 filter sat on the ask's MCP reads only; a deep recall
//! through `tools::assistant_memory` returned every hit the daemon sent.
//! What: a `uds_mock` daemon answers one fixed recall envelope to
//! `execute_in_palace`, the seam that runs the bound memory operations.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use crate::tools::ToolResult;
use crate::tools::assistant_memory::execute_in_palace;
use crate::uds_mock::{self, RpcError};

/// The assistant's own palace, as its config names it.
const OWN: &str = "a-notes";
/// An own-palace fact.
const OWN_FACT: &str = "Parking spot is B12";
/// A drawer of another palace.
const FOREIGN: &str = "SUPERVISOR-RULING never merge a red check";
/// A drawer that names no readable palace.
const UNATTRIBUTED: &str = "NO-PALACE-ROW";

/// A recall envelope for `palace` holding `results`.
fn envelope(palace: &str, results: Vec<Value>) -> Value {
    json!({
        "palace": palace,
        "query": "plans",
        "results": results,
        "dropped_below_floor": 0,
    })
}

/// One recall row of palace `palace_id`.
fn hit(palace_id: &str, content: &str) -> Value {
    json!({ "palace_id": palace_id, "drawer_id": "d-1", "content": content })
}

/// The `content` of each hit in `page`, in order.
fn contents(page: &Value) -> Vec<&str> {
    page["results"]
        .as_array()
        .expect("a results array")
        .iter()
        .map(|h| h["content"].as_str().unwrap_or_default())
        .collect()
}

/// `memory_recall_deep` for the assistant owning [`OWN`], against a daemon
/// that answers `reply` to that method and refuses any other.
async fn recall_deep(reply: Value) -> ToolResult {
    let daemon = uds_mock::spawn(move |method: &str, params: Value| {
        let (method, reply) = (method.to_string(), reply.clone());
        Box::pin(async move {
            if method != "memory_recall_deep" || params["palace"] != OWN {
                return Err(RpcError::method_not_found(&method, &[]));
            }
            Ok(reply)
        })
    })
    .await;
    execute_in_palace(
        daemon.socket(),
        "home-a",
        OWN,
        "memory_recall_deep",
        json!({ "query": "plans" }),
    )
    .await
}

/// The daemon's page inside a bound memory result.
fn page_of(result: &ToolResult) -> Value {
    assert!(!result.is_error(), "{}", result.content());
    let mut outer: Value = serde_json::from_str(result.content()).expect("a JSON result");
    outer["result"].take()
}

/// Why: #13549 — a bound deep recall returned another palace's hits, and hits
/// naming no palace, to the assistant. Only own hits are returned now, and the
/// shortened page is not reported as complete.
#[tokio::test]
async fn a_bound_deep_recall_returns_only_own_palace_hits() {
    let reply = envelope(
        OWN,
        vec![
            hit("supervisor", FOREIGN),
            hit(OWN, OWN_FACT),
            json!({ "drawer_id": "d-2", "content": UNATTRIBUTED }),
            json!({ "palace_id": null, "content": UNATTRIBUTED }),
            json!({ "palace_id": 7, "content": UNATTRIBUTED }),
        ],
    );

    let result = recall_deep(reply).await;

    let page = page_of(&result);
    assert_eq!(contents(&page), [OWN_FACT], "{}", result.content());
    assert_eq!(page["truncated"], json!(true), "{}", result.content());
    assert_eq!(page["returned"], json!(1), "{}", result.content());
}

/// Why: #13549 — a deep result with no hits array cannot be checked, so it is
/// an error and its text is not passed on.
#[tokio::test]
async fn a_bound_deep_recall_without_a_hits_array_is_an_error() {
    let result = recall_deep(json!({ "palace": OWN, "notes": [FOREIGN] })).await;

    assert!(result.is_error(), "{}", result.content());
    assert!(!result.content().contains(FOREIGN), "{}", result.content());
}

/// Control: a deep page holding only own hits is returned as it stands.
#[tokio::test]
async fn a_bound_deep_recall_of_own_hits_is_unchanged() {
    let reply = envelope(OWN, vec![hit(OWN, OWN_FACT)]);

    let result = recall_deep(reply.clone()).await;

    assert_eq!(page_of(&result), reply);
}
