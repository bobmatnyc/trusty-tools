//! #12518 S2a: slot writes, coalescing, retention, and the `session.create`
//! fail-closed adopt.
//!
//! Why: the restart tests in `task::protocol::durable_tests` prove the round
//! trip; these pin the write contract the design names — one slot per
//! aspect, replaced not appended, coalesced, a 30-day rolling expiry, and a
//! failed write that is counted and kept rather than dropped.
//! What: drives `SessionRegistry` + `DurableStore` against the stateful fake
//! (`session::durable_fake`) or a socket nothing serves.
//! Test: this file IS the test.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::durable::DurableStore;
use super::durable_fake::{FakeMemory, FakeState, spawn_fake_memory};
use super::registry::SessionRegistry;
use crate::jsonrpc::{ConnectionContext, Router};

const ID: &str = "1d2c3b4a-5e6f-4a7b-8c9d-0e1f2a3b4c5d";

fn record_key() -> String {
    format!("tc-session:{ID}/record")
}

fn durable_registry(socket: &std::path::Path) -> Arc<SessionRegistry> {
    Arc::new(
        SessionRegistry::new()
            .with_durable_store(Arc::new(DurableStore::new(socket.to_path_buf()))),
    )
}

async fn session_create(registry: &Arc<SessionRegistry>, params: Value) -> trusty_mcp::Response {
    let mut router = Router::new();
    super::protocol::register(
        &mut router,
        Arc::clone(registry),
        crate::workstreams::test_shared_store().await,
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = trusty_mcp::Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "session.create".to_string(),
        params: Some(params),
    };
    router.dispatch(req, &ConnectionContext::new(tx)).await
}

fn create_params(project: &std::path::Path) -> Value {
    json!({
        "task": "ship it",
        "managed_session_id": ID,
        "project": project.to_string_lossy(),
    })
}

fn fake() -> FakeState {
    Arc::new(std::sync::Mutex::new(FakeMemory::default()))
}

/// #12518 S2a: minting a managed session writes its `/record` slot once;
/// repeated identical state writes nothing more, and two changes inside one
/// flush window land as one replacing write.
/// Test: this test.
#[tokio::test]
async fn slot_writes_are_coalesced_and_idempotent() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let registry = durable_registry(memory.socket());

    let resp = session_create(&registry, create_params(project.path())).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);
    let writes = || {
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot_writes()
    };
    assert_eq!(writes(), 1, "the mint writes the record once");

    registry.flush_durable(ID).await;
    assert_eq!(writes(), 1, "unchanged state writes nothing");

    registry
        .set_mode(ID, crate::mode::HarnessMode::Parity)
        .expect("mode");
    registry
        .set_mode(ID, crate::mode::HarnessMode::DailyDriver)
        .expect("mode");
    registry.flush_durable(ID).await;
    assert_eq!(writes(), 2, "two changes coalesce into one write");

    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = guard
        .drawers
        .iter()
        .filter(|d| d.fact_key.as_deref() == Some(record_key().as_str()))
        .collect();
    assert_eq!(live.len(), 1, "one live drawer per slot");
    assert!(
        live[0].content.contains("daily-driver"),
        "{}",
        live[0].content
    );
}

/// #12518 S2a, owner decision Dyd: every slot write carries a 30-day
/// rolling `expires_at` and the session/aspect tags restore reads by.
/// Test: this test.
#[tokio::test]
async fn slot_write_sets_a_30_day_rolling_expiry() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let registry = durable_registry(memory.socket());
    let resp = session_create(&registry, create_params(project.path())).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);

    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let slot = guard.slot(&record_key()).expect("record slot");
    let expires =
        chrono::DateTime::parse_from_rfc3339(slot.expires_at.as_deref().expect("expires_at set"))
            .expect("rfc3339");
    let days = (expires.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_hours() / 24;
    assert_eq!(days, 29, "about 30 days out (whole days elapsed)");
    assert!(
        slot.tags.contains(&format!("tcsess:{ID}")),
        "{:?}",
        slot.tags
    );
    assert!(
        slot.tags.contains(&"tcstate:record".to_string()),
        "{:?}",
        slot.tags
    );
}

/// #12518 S2a: a slot write that fails is counted and stays pending, so a
/// later flush retries it; it is never treated as persisted.
/// Test: this test.
#[tokio::test]
async fn a_failed_slot_write_is_counted_and_kept_pending() {
    let dead = tempfile::tempdir().expect("dead socket dir");
    let store = Arc::new(DurableStore::new(dead.path().join("memory.sock")));
    store.track_for_test(ID);
    store.stage(ID, super::durable::SlotAspect::Record, &json!({"v": 1}));

    assert!(store.flush(ID).await.is_err(), "the write must fail");
    assert_eq!(store.failed_writes(), 1, "the failure is counted");
    assert_eq!(store.pending_slots(ID), 1, "the slot stays pending");
}

/// #12518 S2a fail-open check, `session.create` arm: memory down while
/// adopting a known managed id is `session_restore_unavailable` and mints
/// nothing. Fails before S2a: the create mints an empty session.
/// Test: this test.
#[tokio::test]
async fn session_create_fails_closed_when_memory_is_down_on_adopt() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket());
    let resp = session_create(&before, create_params(project.path())).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);
    drop(before);

    let dead = tempfile::tempdir().expect("dead socket dir");
    let after = durable_registry(&dead.path().join("memory.sock"));
    let resp = session_create(&after, create_params(project.path())).await;
    let err = resp.error.expect("memory down on adopt must fail closed");
    assert_eq!(err.code, -32011, "{err:?}");
    assert!(after.list().is_empty(), "no session may be minted");
}

/// #12518 S2a: `session.create` on a fresh registry restores the record
/// instead of minting a new session.
/// Test: this test.
#[tokio::test]
async fn session_create_restores_a_known_managed_session() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket());
    let resp = session_create(&before, create_params(project.path())).await;
    let created = resp.result.expect("create result");
    drop(before);

    let after = durable_registry(memory.socket());
    let resp = session_create(&after, create_params(project.path())).await;
    let restored = resp.result.expect("adopt result");
    assert_eq!(restored["id"], ID);
    assert_eq!(
        restored["created_at"], created["created_at"],
        "same session"
    );
    assert_eq!(after.list().len(), 1);
}
