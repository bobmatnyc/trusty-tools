//! A boot-parked index's status refusal names the boot rule that parked it
//! (#14256).
//!
//! Why: the refusal named `TRUSTY_MAX_RESIDENT_INDEXES` for every cold index,
//! so an index warm boot never loaded read as one the resident cap evicted.
//! What: a real `restore_indexes`, then `search.index.status` through the
//! socket router.
//! Test: `a_boot_parked_index_status_names_the_boot_rule_and_says_retry`.

use std::sync::Arc;

use trusty_common::embedder::MockEmbedder;
use trusty_common::uds::server::RpcRouter;

use super::tests::EnvGuard;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;
use crate::service::SearchAppState;

/// The message of `id`'s status refusal, from the socket error's `data` body.
async fn refusal_message(state: &Arc<SearchAppState>, id: &str) -> String {
    let router = crate::service::rpc::reads::register(RpcRouter::new(), state);
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": crate::service::rpc::reads::METHOD_INDEX_STATUS,
        "params": { "index_id": id },
    });
    let resp = router.dispatch(frame.to_string().as_bytes()).await;
    let error = resp.error.expect("a parked index is refused");
    let body = error.data.expect("the refusal carries its body");
    assert_eq!(body["error"], "index_not_resident", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    body["message"].as_str().unwrap_or_default().to_owned()
}

/// Why (#14256): a never-used index and a fresh one past the boot cap are both
/// boot parks, and neither was parked by the runtime resident cap.
/// What: boots with an eager cap of 0 over one index with no use stamp and one
/// used just now; each refusal names its own rule and says to retry.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_boot_parked_index_status_names_the_boot_rule_and_says_retry() {
    let data = tempfile::tempdir().expect("data dir");
    let work = tempfile::tempdir().expect("work dir");
    let _env = [
        EnvGuard::set("TRUSTY_DATA_DIR", data.path().to_str().expect("UTF-8")),
        EnvGuard::set("TRUSTY_DISABLE_WATCHER", "1"),
        EnvGuard::set("TRUSTY_WARMBOOT_MAX_INDEXES", "0"),
        EnvGuard::set(
            crate::service::lazy_loader::WARMBOOT_MAX_AGE_HOURS_ENV,
            "24",
        ),
    ];
    let row = |id: &str| {
        let root = work.path().join(id);
        std::fs::create_dir_all(&root).expect("root");
        PersistedIndex::new(id.to_string(), root)
    };
    let unused = row("unused-14256");
    let mut recent = row("recent-14256");
    recent.last_queried_unix = Some(crate::core::project_map::now_unix());
    let rows = [unused, recent];
    crate::service::persistence::save_index_registry(&rows).expect("seed indexes.toml");

    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(16));
    let state = SearchAppState::new(IndexRegistry::new()).with_allowlist_paths(
        super::tests_12365::approving(
            data.path(),
            &[rows[0].root_path.as_path(), rows[1].root_path.as_path()],
        ),
    );
    super::restore::restore_indexes(&state, &embedder, true).await;
    let state = Arc::new(state);

    for (id, rule) in [
        ("unused-14256", "TRUSTY_WARMBOOT_MAX_AGE_HOURS"),
        ("recent-14256", "TRUSTY_WARMBOOT_MAX_INDEXES"),
    ] {
        assert!(
            state.cold_store.contains(&IndexId::new(id.to_string())),
            "fixture: '{id}' is boot-parked"
        );
        let message = refusal_message(&state, id).await;
        assert!(message.contains("daemon start"), "{id}: {message}");
        assert!(message.contains(rule), "{id}: {message}");
        assert!(message.contains("retry"), "{id}: {message}");
    }
}
