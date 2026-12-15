//! Tests for `MemoryService::get_drawer` (#13438).
//!
//! Why: a forget must be checkable by reading the drawer back, and a read that
//! could not be answered must never look like an absent drawer (Fail-Open).
//! What: one test per contract arm — found, not found after a forget (with the
//! `palace deletions` record), a drawer the in-memory table has dropped, an
//! unparsable id, and an absent palace. The socket route is covered by
//! `rpc_drawer_get_*` in `transport::uds_tests`.
//! Test: this file IS the test module.

use serde_json::json;
use uuid::Uuid;

use super::types::ServiceError;
use crate::AppState;
use crate::commands::palace_deletions::deletions_report;
use crate::engine::PalaceRegistry;
use crate::engine::palace::PalaceId;
use crate::service::MemoryService;
use crate::tools::dispatch_tool;

fn fixture() -> (AppState, tempfile::TempDir) {
    crate::engine::retrieval::seed_shared_embedder_with_mock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = AppState::new(tmp.path().to_path_buf());
    state.set_ready();
    (state, tmp)
}

/// Create `palace` and remember one drawer holding `text`; returns its id.
///
/// `force: true` creates the palace with enforcement on, as
/// `tests/palace_force.rs` does, so no test here reads the process-global
/// `TRUSTY_SKIP_PALACE_ENFORCEMENT` bypass (#13438).
async fn remember_one(state: &AppState, palace: &str, text: &str) -> String {
    dispatch_tool(
        state,
        "palace_create",
        json!({ "name": palace, "force": true }),
    )
    .await
    .expect("palace_create");
    let remembered = dispatch_tool(
        state,
        "memory_remember",
        json!({ "palace": palace, "text": text, "force": true, "tags": ["get-by-id"] }),
    )
    .await
    .expect("memory_remember");
    remembered["drawer_id"]
        .as_str()
        .expect("drawer_id")
        .to_string()
}

/// Why (#13438 criterion 1, 3): a stored drawer reads back with its content
/// and fields.
/// Test: itself. Fails against the stub, which answers an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_drawer_is_found_with_its_fields() {
    let (state, _tmp) = fixture();
    let text = "zqxjgetbyid the staging rollback runbook lives in ops/rollback.md";
    let id = remember_one(&state, "getbyid", text).await;

    let lookup = MemoryService::new(state.clone())
        .get_drawer("getbyid", &id)
        .await
        .expect("get_drawer");

    assert!(lookup.found, "{lookup:?}");
    assert_eq!(lookup.palace_id, "getbyid");
    assert_eq!(lookup.drawer_id, id);
    let drawer = lookup.drawer.expect("a found drawer carries its fields");
    assert_eq!(drawer["drawer_id"], json!(id), "{drawer}");
    assert_eq!(drawer["content"], json!(text), "{drawer}");
    assert!(
        drawer["tags"]
            .as_array()
            .is_some_and(|t| t.contains(&json!("get-by-id"))),
        "{drawer}"
    );
    for field in [
        "importance",
        "created_at",
        "drawer_type",
        "fact_key",
        "expires_at",
    ] {
        assert!(drawer.get(field).is_some(), "missing {field}: {drawer}");
    }
}

/// Why (#13438 criterion 2): after a forget, the read answers not-found, and
/// the forget left its `palace deletions` record (#13235).
/// Test: itself. Fails against the stub, which answers an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forgotten_drawer_is_not_found_and_its_deletion_is_recorded() {
    let (state, _tmp) = fixture();
    let palace = "getafterforget";
    let id = remember_one(
        &state,
        palace,
        "zqxjforgetget deploy window notes for the staging cluster",
    )
    .await;

    let forgotten = dispatch_tool(
        &state,
        "memory_forget",
        json!({ "palace": palace, "drawer_id": id }),
    )
    .await
    .expect("memory_forget");
    assert_eq!(forgotten["status"], "deleted", "{forgotten}");

    let lookup = MemoryService::new(state.clone())
        .get_drawer(palace, &id)
        .await
        .expect("a forgotten drawer is a successful miss, not an error");
    assert!(!lookup.found, "{lookup:?}");
    assert!(lookup.drawer.is_none(), "{lookup:?}");

    let on_disk = PalaceRegistry::list_palaces(&state.data_root)
        .expect("list palaces")
        .into_iter()
        .find(|p| p.id.0 == palace)
        .expect("palace on disk");
    let uuid = Uuid::parse_str(&id).expect("uuid");
    let report = deletions_report(palace, &on_disk, Some(uuid), 50, true).expect("report");
    let records: serde_json::Value = serde_json::from_str(&report).expect("JSON report");
    let records = records.as_array().expect("array");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["drawer_id"], json!(id), "{records:?}");
    assert_eq!(records[0]["reason"], "user_forget", "{records:?}");
}

/// Why (#13438): the read must consult the durable store, not the in-memory
/// table `memory_list` pages, so a drawer missing from that table is still
/// found.
/// Test: itself. Fails if `get_drawer` reads `handle.drawers`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drawer_absent_from_the_in_memory_table_is_still_found() {
    let (state, _tmp) = fixture();
    let id = remember_one(&state, "durable", "zqxjdurable the release checklist owner").await;
    let uuid = Uuid::parse_str(&id).expect("uuid");
    let handle = state
        .registry
        .open_palace(&state.data_root, &PalaceId::new("durable"))
        .expect("open palace");
    handle.drawers.write().retain(|d| d.id != uuid);

    let lookup = MemoryService::new(state.clone())
        .get_drawer("durable", &id)
        .await
        .expect("get_drawer");
    assert!(
        lookup.found,
        "the durable row must answer, not the table: {lookup:?}"
    );
}

/// Why (#13438 criterion 5): an unparsable id is a caller error, never a miss.
/// Test: itself. Fails against the stub, which answers `Internal`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unparsable_drawer_id_is_an_error_not_a_miss() {
    let (state, _tmp) = fixture();
    remember_one(&state, "badid", "zqxjbadid a drawer so the palace exists").await;

    let err = MemoryService::new(state.clone())
        .get_drawer("badid", "not-a-uuid")
        .await
        .expect_err("an unparsable id must be an error");
    assert!(matches!(err, ServiceError::BadRequest(_)), "{err:?}");
}

/// Why (#13438 criterion 5): a palace that cannot be opened — here, one that is
/// not there — is an error, never `found: false`.
/// Test: itself. Fails against the stub, which answers `Internal`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absent_palace_is_an_error_not_a_miss() {
    let (state, _tmp) = fixture();

    let err = MemoryService::new(state.clone())
        .get_drawer("no-such-palace", &Uuid::new_v4().to_string())
        .await
        .expect_err("an absent palace must be an error");
    assert!(matches!(err, ServiceError::NotFound(_)), "{err:?}");
}
