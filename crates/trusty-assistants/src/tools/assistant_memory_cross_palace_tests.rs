//! Bound recalls with the cross-palace setting off and on (#13549).
//!
//! Why: `docs/specs/agent-config-five-sections.md` §4.1 keeps reads in the
//! assistant's own palace by default and lets the setting permit explicit
//! cross-palace reads only. Both halves must hold on every bound recall.
//! What: a `uds_mock` daemon that folds a third palace's ruling and a row
//! naming no palace into every single-palace recall, as the real one can with
//! `TRUSTY_MEMORY_RULINGS_PALACES` set; each test reads through
//! `run_in_policy`, so routing, the call and the filter all run.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use crate::assistants::memory_policy::MemoryPolicy;
use crate::tools::ToolResult;
use crate::tools::assistant_memory::{Replaces, run_in_policy};
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};

/// The assistant's own palace.
const OWN: &str = "a-notes";
/// Another assistant's palace.
const OTHER: &str = "home-b";
/// The palace [`ALIAS`] resolves to.
const CANONICAL: &str = "notes-canonical";
/// An own palace configured as an alias (#13550).
const ALIAS: &str = "notes-alias";
/// The palace whose ruling the daemon folds into every single-palace recall.
const RULINGS: &str = "supervisor";

/// The policy of an assistant owning `namespace`, with the setting `cross`;
/// the sharing check approved [`CANONICAL`] for [`ALIAS`], else `namespace`.
fn policy(namespace: &str, cross: bool) -> MemoryPolicy {
    MemoryPolicy {
        assistant_id: "home-a".into(),
        namespace: namespace.into(),
        revision: "r".into(),
        cross_palace_query: cross,
        reached: Some(
            if namespace == ALIAS {
                CANONICAL
            } else {
                namespace
            }
            .into(),
        ),
    }
}

/// One recall row of palace `palace`; its content names the palace too.
fn hit(palace: &str) -> Value {
    json!({ "palace_id": palace, "content": format!("fact of {palace}") })
}

/// A daemon answering the three recall methods and no other.
async fn daemon() -> MockMemoryDaemon {
    uds_mock::spawn(|method: &str, params: Value| {
        let method = method.to_string();
        Box::pin(async move {
            match method.as_str() {
                "memory_recall" | "memory_recall_deep" => {
                    let palace = params["palace"].as_str().unwrap_or_default().to_string();
                    let resolved = if palace == ALIAS {
                        CANONICAL
                    } else {
                        palace.as_str()
                    };
                    let unattributed = json!({ "content": "fact of nobody" });
                    Ok(json!({
                        "palace": palace,
                        "resolved_palace": resolved,
                        "results": [hit(RULINGS), hit(resolved), unattributed],
                    }))
                }
                "memory_recall_all" => Ok(json!({ "results": [hit(OWN), hit(OTHER)] })),
                _ => Err(RpcError::method_not_found(&method, &[])),
            }
        })
    })
    .await
}

/// `tool` with `args` under `policy`, against [`daemon`].
async fn read(policy: &MemoryPolicy, tool: &str, args: Value) -> ToolResult {
    let daemon = daemon().await;
    run_in_policy(daemon.socket(), policy, tool, args, Replaces::Refused).await
}

/// The `palace_id` of each hit `result` holds, in order; `"none"` for a row
/// without one.
fn palaces(result: &ToolResult) -> Vec<String> {
    assert!(!result.is_error(), "{}", result.content());
    let page: Value = serde_json::from_str(result.content()).expect("a JSON result");
    page["result"]["results"]
        .as_array()
        .expect("a results array")
        .iter()
        .map(|h| h["palace_id"].as_str().unwrap_or("none").to_string())
        .collect()
}

/// Assert that with the setting off `tool` returns own hits only, and refuses
/// to name another palace or ask for all of them.
async fn assert_held_to_own(tool: &str) {
    let off = policy(OWN, false);
    let own = read(&off, tool, json!({ "query": "plans" })).await;
    assert_eq!(palaces(&own), [OWN], "{tool}");
    for args in [
        json!({ "query": "plans", "palace": OTHER }),
        json!({ "query": "plans", "across_palaces": true }),
    ] {
        let refused = read(&off, tool, args.clone()).await;
        assert!(refused.is_error(), "{tool} {args}: {}", refused.content());
        assert!(
            !refused.content().contains("fact of"),
            "{tool} {args}: {}",
            refused.content()
        );
    }
}

/// Control: a deep recall with the setting off stays in the own palace.
#[tokio::test]
async fn recall_deep_with_the_setting_off_returns_own_hits_only() {
    assert_held_to_own("memory_recall_deep").await;
}

/// Why: #13549 — with the setting off `memory_recall_all` runs as
/// `memory_recall`, whose folded rulings were not filtered.
#[tokio::test]
async fn recall_all_with_the_setting_off_returns_own_hits_only() {
    assert_held_to_own("memory_recall_all").await;
}

/// Why: #13549 — a plain recall is the same call, with the same leak.
#[tokio::test]
async fn plain_recall_with_the_setting_off_returns_own_hits_only() {
    assert_held_to_own("memory_recall").await;
}

/// Why: spec §4.1 — the setting permits an explicit read of another palace;
/// the first #13549 fix returned an empty page for it.
#[tokio::test]
async fn recall_deep_with_the_setting_on_reads_the_palace_it_names() {
    let args = json!({ "query": "plans", "palace": OTHER });
    let result = read(&policy(OWN, true), "memory_recall_deep", args).await;
    assert_eq!(palaces(&result), [OTHER], "{}", result.content());
}

/// Control: #13550 — another palace named by its alias is an explicit
/// cross-palace read, so it returns the hits of the palace it resolves to.
#[tokio::test]
async fn the_setting_on_reads_another_palace_named_by_its_alias() {
    for tool in ["memory_recall", "memory_recall_deep"] {
        let args = json!({ "query": "plans", "palace": ALIAS });
        let result = read(&policy(OWN, true), tool, args).await;
        assert_eq!(palaces(&result), [CANONICAL], "{tool}");
    }
}

/// Why: #13549 — a plain recall naming another palace returns that palace's
/// hits, and no third palace's folded ruling.
#[tokio::test]
async fn plain_recall_with_the_setting_on_reads_the_palace_it_names() {
    let args = json!({ "query": "plans", "palace": OTHER });
    let result = read(&policy(OWN, true), "memory_recall", args).await;
    assert_eq!(palaces(&result), [OTHER], "{}", result.content());
}

/// Why: #13549 — the setting alone is no cross-palace request: a read naming
/// no palace, or the own one, still returns own hits only.
#[tokio::test]
async fn the_setting_on_with_no_other_palace_named_returns_own_hits_only() {
    let on = policy(OWN, true);
    for tool in ["memory_recall", "memory_recall_deep"] {
        for args in [
            json!({ "query": "plans" }),
            json!({ "query": "plans", "palace": OWN }),
        ] {
            let result = read(&on, tool, args.clone()).await;
            assert_eq!(palaces(&result), [OWN], "{tool} {args}");
        }
    }
}

/// Control: with the setting on, `memory_recall_all`, and any recall asking
/// `across_palaces`, returns hits from several palaces.
#[tokio::test]
async fn recall_all_with_the_setting_on_returns_several_palaces() {
    let on = policy(OWN, true);
    for (tool, args) in [
        ("memory_recall_all", json!({ "query": "plans" })),
        (
            "memory_recall",
            json!({ "query": "plans", "across_palaces": true }),
        ),
        (
            "memory_recall_deep",
            json!({ "query": "plans", "across_palaces": true }),
        ),
    ] {
        let result = read(&on, tool, args).await;
        assert_eq!(palaces(&result), [OWN, OTHER], "{tool}");
    }
}

/// Why: #13550 on the newly filtered calls — an own palace configured as an
/// alias keeps its own hits, which carry the canonical id, and only those.
#[tokio::test]
async fn an_aliased_own_palace_keeps_its_own_hits_on_every_held_recall() {
    let off = policy(ALIAS, false);
    for tool in ["memory_recall", "memory_recall_all", "memory_recall_deep"] {
        let result = read(&off, tool, json!({ "query": "plans" })).await;
        assert_eq!(palaces(&result), [CANONICAL], "{tool}");
    }
}
