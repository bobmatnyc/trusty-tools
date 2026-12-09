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

// #12518 S2a fix round: complete-or-fail reads, palace_info classification,
// and the in-flight lost update.

fn binding(project: &std::path::Path) -> crate::binding::ProjectBinding {
    crate::binding::ProjectBinding::resolve(Some(project.to_path_buf())).expect("bind")
}

fn create_params_for(id: &str, project: &std::path::Path) -> Value {
    json!({"task": "ship it", "managed_session_id": id, "project": project.to_string_lossy()})
}

fn set(state: &FakeState, f: impl FnOnce(&mut FakeMemory)) {
    f(&mut state.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Mint `ID` and leave two displaced record drawers before the live one.
async fn mint_with_history(state: &FakeState, socket: &std::path::Path, project: &std::path::Path) {
    let registry = durable_registry(socket);
    let resp = session_create(&registry, create_params(project)).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);
    for mode in [
        crate::mode::HarnessMode::Parity,
        crate::mode::HarnessMode::DailyDriver,
    ] {
        registry.set_mode(ID, mode).expect("mode");
        registry.flush_durable(ID).await;
    }
    assert_eq!(
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot_writes(),
        3
    );
}

/// #12518 S2a: `memory_list` is byte-capped; the adopt read asks for the full
/// listing, so a capped reply cannot hide the live `/record` and turn the
/// adopt into a mint. Fails on a6a293ca0d: the record is folded away and a
/// new session is minted.
/// Test: this test.
#[tokio::test]
async fn restore_reads_past_the_memory_list_byte_cap() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    mint_with_history(&state, memory.socket(), project.path()).await;
    let created = state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .slot(&record_key())
        .expect("record")
        .content
        .clone();
    // The listing is newest first: a large `/job` row written after the
    // record is what an unforced fold keeps, dropping the record behind it.
    set(&state, |m| {
        m.drawers.push(super::durable_fake::FakeDrawer {
            content: "x".repeat(1024),
            tags: vec![format!("tcsess:{ID}"), "tcstate:job".to_string()],
            fact_key: Some(format!("tc-session:{ID}/job")),
            expires_at: None,
        });
        m.list_cap_bytes = Some(300);
    });

    let after = durable_registry(memory.socket());
    let resp = session_create(&after, create_params(project.path())).await;
    let restored = resp.result.expect("adopt result");
    let record: Value = serde_json::from_str(&created).expect("record json");
    assert_eq!(restored["created_at"], record["session"]["created_at"]);
}

/// #12518 S2a: a `truncated` listing that holds no live record is
/// incomplete, so the adopt fails closed instead of reading "no record".
/// Fails on a6a293ca0d.
/// Test: this test.
#[tokio::test]
async fn adopt_fails_closed_on_a_truncated_listing() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    mint_with_history(&state, memory.socket(), project.path()).await;
    // Only displaced rows are listed; the live record could be past the fold.
    set(&state, |m| {
        m.drawers.iter_mut().for_each(|d| d.fact_key = None);
        m.force_truncated = true;
    });

    let after = durable_registry(memory.socket());
    let resp = session_create(&after, create_params(project.path())).await;
    assert_eq!(resp.error.expect("must fail closed").code, -32011);
    assert!(after.list().is_empty(), "no session may be minted");
}

/// #12518 S2a: the boot keep set reads every durable id past the byte cap,
/// and a `truncated` listing is "unknown", not a partial set. Fails on
/// a6a293ca0d: the capped set misses ids, and the truncated one is `Ok`.
/// Test: this test.
#[tokio::test]
async fn durable_session_ids_are_complete_or_unknown() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let registry = durable_registry(memory.socket());
    let ids = [
        "2a3b4c5d-6e7f-4081-9a2b-3c4d5e6f7a80",
        "3b4c5d6e-7f80-4192-ab3c-4d5e6f7a8091",
        "4c5d6e7f-8091-42a3-bc4d-5e6f7a8091a2",
    ];
    for id in ids {
        let resp = session_create(&registry, create_params_for(id, project.path())).await;
        assert!(resp.error.is_none(), "create: {:?}", resp.error);
    }
    set(&state, |m| m.list_cap_bytes = Some(300));
    let store = DurableStore::new(memory.socket().to_path_buf());
    let found = store
        .durable_session_ids(&binding(project.path()))
        .await
        .expect("complete listing");
    for id in ids {
        assert!(found.contains(id), "{id} missing from {found:?}");
    }

    set(&state, |m| m.force_truncated = true);
    assert!(
        store
            .durable_session_ids(&binding(project.path()))
            .await
            .is_err(),
        "a truncated listing must not read as a complete set"
    );
}

/// #12518 S2a: only the daemon's `-32004` not-found answer means the palace
/// is missing; any other `palace_info` error is unavailable, so the adopt
/// fails closed and the boot keep set is unknown. Fails on a6a293ca0d: the
/// error reads as "missing", the adopt mints and boot returns an empty set.
/// Test: this test.
#[tokio::test]
async fn palace_info_failure_is_unavailable_not_missing() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    mint_with_history(&state, memory.socket(), project.path()).await;
    set(&state, |m| {
        m.palace_info_error = Some((-32603, "open queue timed out".to_string()));
    });

    let after = durable_registry(memory.socket());
    let resp = session_create(&after, create_params(project.path())).await;
    assert_eq!(resp.error.expect("must fail closed").code, -32011);
    assert!(after.list().is_empty(), "no session may be minted");
    assert_eq!(
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot_writes(),
        3,
        "the durable record must be untouched"
    );

    let store = DurableStore::new(memory.socket().to_path_buf());
    assert!(
        store
            .durable_session_ids(&binding(project.path()))
            .await
            .is_err(),
        "boot must not read an unanswered palace as empty"
    );
}

/// #12518 S2a: A -> B -> A. With A written and B in flight, re-staging A
/// must not be dropped as "already written": B would land and the slot
/// would hold B while the session is A. Fails on a6a293ca0d.
/// Test: this test.
#[tokio::test]
async fn a_value_restaged_while_another_is_in_flight_is_not_lost() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let store = Arc::new(DurableStore::new(memory.socket().to_path_buf()));
    store.track_for_test(ID);
    let (a, b) = (json!({"status": "a"}), json!({"status": "b"}));
    store.stage(ID, super::durable::SlotAspect::Record, &a);
    store.flush(ID).await.expect("write A");

    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(&state, |m| m.write_gate = Some(Arc::clone(&gate)));
    store.stage(ID, super::durable::SlotAspect::Record, &b);
    let in_flight = tokio::spawn({
        let store = Arc::clone(&store);
        async move { store.flush(ID).await }
    });
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
    while state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .slot_writes()
        < 2
    {
        assert!(tokio::time::Instant::now() < deadline, "B never sent");
        tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
    }
    store.stage(ID, super::durable::SlotAspect::Record, &a);
    gate.add_permits(10);
    in_flight.await.expect("join").expect("write B");
    store.flush(ID).await.expect("write A again");

    let guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let slot = guard.slot(&record_key()).expect("record slot");
    assert_eq!(slot.content, a.to_string(), "the slot must end at A");
}

/// #12518 S2a: displaced record drawers keep the session tag and are never
/// reclaimed, so a long-lived session lists more rows than the limit. The
/// newest-first listing still holds the live record, which is authoritative:
/// the adopt restores it. Fails on 75da2c1e68: the limit-filled listing is
/// `-32011` even though the record is in it.
/// Test: this test.
#[tokio::test]
async fn adopt_restores_a_live_record_from_a_limit_filled_listing() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket());
    let created = session_create(&before, create_params(project.path()))
        .await
        .result
        .expect("create result");
    // A long history of displaced record rows, then the current record write:
    // the live record is the newest row, as every run rewrites it.
    set(&state, |m| {
        for _ in 0..2001 {
            m.drawers.push(super::durable_fake::FakeDrawer {
                content: "{}".to_string(),
                tags: vec![format!("tcsess:{ID}"), "tcstate:record".to_string()],
                fact_key: None,
                expires_at: None,
            });
        }
    });
    before
        .set_mode(ID, crate::mode::HarnessMode::Parity)
        .expect("mode");
    before.flush_durable(ID).await;
    drop(before);

    let after = durable_registry(memory.socket());
    let resp = session_create(&after, create_params(project.path())).await;
    let restored = resp.result.expect("adopt must restore, not fail closed");
    assert_eq!(
        restored["created_at"], created["created_at"],
        "same session"
    );
    assert_eq!(after.list().len(), 1);
}

// #12518 S2a last fix round: retry with backoff, and the shutdown flush.

fn slot_content(state: &FakeState) -> Option<String> {
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .slot(&record_key())
        .map(|d| d.content.clone())
}

/// #12518 S2a: a run-end write that fails, and whose coalesced retry fails
/// too, reaches memory once memory recovers, with no further `stage()`.
/// Fails on fd93170876: the requeued slot waits for a stage that never comes.
/// Test: this test.
#[tokio::test]
async fn a_failed_write_is_retried_with_backoff_after_the_session_goes_idle() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let store = Arc::new(DurableStore::new(memory.socket().to_path_buf()));
    store.track_for_test(ID);
    // The explicit run-end flush and the drain's coalesced pass both fail.
    set(&state, |m| m.fail_slot_writes = 2);
    let done = json!({"status": "completed"});
    store.stage(ID, super::durable::SlotAspect::Record, &done);
    assert!(
        store.flush(ID).await.is_err(),
        "the run-end write must fail"
    );

    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(15);
    while slot_content(&state).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the failed write was never retried: {:?}",
            state.lock().unwrap_or_else(|e| e.into_inner()).calls
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
    }
    assert_eq!(slot_content(&state), Some(done.to_string()));
    assert_eq!(store.pending_slots(ID), 0, "nothing left pending");
}

/// #12518 S2a: graceful shutdown writes a pending slot before the coalesce
/// window would, and a hanging memory cannot hold shutdown past its bound.
/// Fails on fd93170876: shutdown writes nothing, the change is lost.
/// Test: this test.
#[tokio::test]
async fn shutdown_flushes_pending_slots_within_a_bound() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let registry = durable_registry(memory.socket());
    let resp = session_create(&registry, create_params(project.path())).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);

    registry
        .set_mode(ID, crate::mode::HarnessMode::Parity)
        .expect("mode");
    let bound = std::time::Duration::from_millis(300);
    registry.shutdown_durable(bound).await;
    let content = slot_content(&state).expect("record slot");
    assert!(content.contains("parity"), "pending change lost: {content}");

    // Memory now hangs on every write: shutdown still returns near its bound.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    set(&state, |m| m.write_gate = Some(Arc::clone(&gate)));
    registry
        .set_mode(ID, crate::mode::HarnessMode::DailyDriver)
        .expect("mode");
    let started = std::time::Instant::now();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        registry.shutdown_durable(bound),
    )
    .await
    .expect("shutdown must not hang on a stuck memory daemon");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    gate.add_permits(100);
}
