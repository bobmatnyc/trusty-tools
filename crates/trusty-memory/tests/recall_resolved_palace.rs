//! A single-palace recall names the palace its request resolved to (#13550).
//!
//! Why: every hit carries the CANONICAL palace id, while the envelope's
//! `palace` echoes the name the caller sent. A caller that addressed an alias
//! could not tell its own hits from a folded-in foreign ruling.
//! What: recalls through a real alias on the embedder-warming path, where the
//! lexical lane supplies the hit, and reads `resolved_palace`. In its own
//! binary because that path needs a process with no embedder seeded (see
//! `alias_lane`).
//! Test: this *is* the test file.

mod alias_lane;

use serde_json::json;
use trusty_memory::bm25_backfill::run_startup_sweep;
use trusty_memory::engine::palace::{Drawer, PalaceId};
use trusty_memory::tools::dispatch_tool;

/// Why: #13550 — `resolved_palace` must equal the `palace_id` of the searched
/// palace's own hits, on both tools, whichever name the caller used; `palace`
/// keeps echoing the requested name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_and_deep_recall_name_the_resolved_palace() {
    let fx = alias_lane::Aliased::new("v");
    let handle = fx
        .state
        .registry
        .open_palace(&fx.state.data_root, &PalaceId::new(fx.canonical.clone()))
        .expect("open canonical palace");
    let token = "zqxjresolved";
    handle.drawers.write().push(Drawer::new(
        uuid::Uuid::new_v4(),
        format!("{token} staging plan"),
    ));
    let outcome = run_startup_sweep(&fx.state).await;
    assert!(outcome.all_verified(), "precondition: {outcome:?}");

    for tool in ["memory_recall", "memory_recall_deep"] {
        for requested in [&fx.alias, &fx.canonical] {
            let envelope = dispatch_tool(
                &fx.state,
                tool,
                json!({ "palace": requested, "query": token, "top_k": 5 }),
            )
            .await
            .expect("recall");

            assert_eq!(envelope["palace"], json!(requested), "{tool}: {envelope:#}");
            assert_eq!(
                envelope["results"][0]["palace_id"],
                json!(fx.canonical),
                "{tool}: {envelope:#}"
            );
            assert_eq!(
                envelope["resolved_palace"],
                json!(fx.canonical),
                "{tool} of {requested}: {envelope:#}"
            );
        }
    }

    fx.shutdown().await;
}
