//! Exact lookup while the embedder is still cold (#14232).
//!
//! Why: the text scan needs no embedder, so a number is found during warm-up;
//! and an answer without the vector search is never called complete.
//! What: its own binary, which never starts an embedder, like
//! `recall_degraded_lane.rs`.
//! Test: this IS the test module.

use serde_json::json;
use trusty_memory::AppState;
use trusty_memory::engine::palace::{Drawer, PalaceId};
use trusty_memory::engine::retrieval::shared_embedder_initialized;
use trusty_memory::tools::dispatch_tool;

#[tokio::test]
async fn a_cold_recall_finds_the_number_and_is_partial() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = AppState::new(tmp.path().to_path_buf());
    let palace = "warm-exact";
    let cwd = tmp.path().to_string_lossy().to_string();
    let args = json!({ "name": palace, "force": true, "cwd": cwd });
    dispatch_tool(&state, "palace_create", args)
        .await
        .expect("palace_create");
    let handle = state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace))
        .expect("open palace");
    handle.set_exact_lookup(true);
    let mut drawer = Drawer::new(uuid::Uuid::new_v4(), "closes #5290");
    drawer.importance = 0.0;
    let id = drawer.id.to_string();
    handle.add_drawer(drawer);

    for (tool, key) in [
        ("memory_recall", "query"),
        ("memory_recall_deep", "query"),
        ("memory_recall_all", "q"),
    ] {
        assert!(!shared_embedder_initialized(), "precondition: cold");
        let mut args = json!({ "palace": palace });
        args[key] = json!("#5290");
        let out = dispatch_tool(&state, tool, args).await.expect(tool);
        assert_eq!(out["results"][0]["drawer_id"], json!(id), "{tool}: {out:#}");
        let search = &out["text_search"];
        assert_eq!(search["state"], "partial", "{tool}: {out:#}");
        assert_eq!(search["reasons"], json!(["vector_warming_up"]), "{tool}");
        assert_eq!(
            search["note"], "1 shown of 1 that holds #5290. Some memories could not be checked.",
            "{tool}"
        );
    }
}
