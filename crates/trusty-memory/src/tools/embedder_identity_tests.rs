//! `palace_reembed`'s forced mode and identity block (#12271).
//!
//! Why: before #12271 `palace_reembed` re-embedded only missing drawers and
//! said nothing about which embedder made a palace's vectors.
//! What: dispatch-level tests over `palace_reembed`.
//! Test: this module.

use serde_json::json;

use super::dispatch_tool;
use super::tests::test_state;

/// `force: true` re-embeds a drawer that already had a vector; the plain mode
/// finds nothing to do on the same palace, and both carry `embedder_identity`.
#[tokio::test]
async fn palace_reembed_force_reembeds_every_drawer() {
    let (state, _tmp) = test_state();
    dispatch_tool(&state, "palace_create", json!({"name": "force-12271"}))
        .await
        .expect("palace_create");
    dispatch_tool(
        &state,
        "memory_remember",
        json!({"palace": "force-12271", "text": "Harbour keeps the copper kettle in the left cupboard beside the tea tins, an embedded fact about the kitchen."}),
    )
    .await
    .expect("memory_remember");

    let plain = dispatch_tool(
        &state,
        "palace_reembed",
        json!({"palace": "force-12271", "dry_run": false}),
    )
    .await
    .expect("plain reembed");
    assert_eq!(plain["missing"], 0, "{plain}");
    assert_eq!(
        plain["repaired"], 0,
        "a vector that exists is not repaired: {plain}"
    );
    assert!(plain["embedder_identity"]["status"].is_string(), "{plain}");

    let dry = dispatch_tool(
        &state,
        "palace_reembed",
        json!({"palace": "force-12271", "force": true}),
    )
    .await
    .expect("forced dry run");
    assert_eq!(dry["dry_run"], true, "{dry}");
    assert!(
        dry.get("reembedded").is_none(),
        "a dry run embeds nothing: {dry}"
    );

    let forced = dispatch_tool(
        &state,
        "palace_reembed",
        json!({"palace": "force-12271", "force": true, "dry_run": false}),
    )
    .await
    .expect("forced reembed");
    assert_eq!(forced["force"], true, "{forced}");
    assert_eq!(
        forced["reembedded"], 1,
        "the existing vector is replaced: {forced}"
    );
    // The test embedder exposes no identity, so no stamp is claimed for it.
    assert!(forced["stamp"].is_null(), "{forced}");
    assert_eq!(
        forced["embedder_identity"]["status"], "unstamped",
        "{forced}"
    );
}
