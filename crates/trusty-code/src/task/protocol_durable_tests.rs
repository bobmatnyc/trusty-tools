//! #12518 S2a restart tests: a managed session survives a dropped registry.
//!
//! Why: S1 kept the id across a restart but nothing else; S2a must rebuild
//! the session record and its text history from trusty-memory, and must
//! refuse the adopt when trusty-memory cannot answer (design
//! `docs/design/tc-durable-session-design.md`, sections 3 and 6).
//! What: each test drives `task.run` against a registry wired to the stateful
//! fake (`session::durable_fake`), drops it (the simulated restart), and
//! adopts the same managed id on a fresh registry.
//! Test: this file IS the test.

use super::*;
use crate::session::durable::DurableStore;
use crate::session::durable_fake::{FakeMemory, FakeState, spawn_fake_memory};

const MANAGED_ID: &str = "0a7c9e5d-3b1f-4d2a-8c6e-5f4a3b2c1d0e";

fn agents_dir() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("agents tempdir");
    std::fs::write(
        tmp.path().join("pm.md"),
        "---\nname: pm\nmodel: openai/gpt-4o-mini\n---\n\nYou are the PM.\n",
    )
    .expect("write pm.md");
    tmp
}

fn durable_registry(socket: &std::path::Path) -> Arc<SessionRegistry> {
    Arc::new(
        SessionRegistry::new()
            .with_durable_store(Arc::new(DurableStore::new(socket.to_path_buf()))),
    )
}

/// `task.run` with the offline echo LLM, serialized on the env lock.
async fn run(registry: Arc<SessionRegistry>, params: Value) -> Result<Value, RpcError> {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let agents = agents_dir();
    let result = task_run(
        registry,
        params,
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    result
}

async fn await_terminal(registry: &SessionRegistry, id: &str) {
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(20);
    while !registry.status(id).expect("session").status.is_terminal() {
        assert!(tokio::time::Instant::now() < deadline, "run never ended");
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
    }
}

/// Wait until the turn recorder's detached drain has appended `id`'s turn.
async fn await_chat_turn(state: &FakeState, id: &str) -> (String, String) {
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(10);
    loop {
        if let Some(turn) = state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chats
            .get(id)
            .and_then(|t| t.first().cloned())
        {
            return turn;
        }
        assert!(tokio::time::Instant::now() < deadline, "no chat turn");
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
    }
}

/// Run one task to completion under `MANAGED_ID` and return its first turn.
async fn first_run(
    registry: &Arc<SessionRegistry>,
    state: &FakeState,
    project: &std::path::Path,
) -> (String, String) {
    let value = run(
        Arc::clone(registry),
        json!({
            "task_description": "first run",
            "managed_session_id": MANAGED_ID,
            "project": project.to_string_lossy(),
        }),
    )
    .await
    .expect("first task.run");
    assert_eq!(value["session_id"], MANAGED_ID, "{value}");
    await_terminal(registry, MANAGED_ID).await;
    await_chat_turn(state, MANAGED_ID).await
}

/// #12518 S2a: start a session under a managed id, finish a run, drop the
/// registry, adopt the id on a new registry: the record (task, project,
/// status, created_at) and the prior reply are rebuilt, and the session
/// continues. Fails before S2a: the new registry mints an empty session.
/// Test: this test.
#[tokio::test]
async fn task_run_restores_a_managed_session_after_a_registry_restart() {
    let state: FakeState = Arc::new(std::sync::Mutex::new(FakeMemory::default()));
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");

    let before = durable_registry(memory.socket());
    let (prompt, reply) = first_run(&before, &state, project.path()).await;
    let original = before.status(MANAGED_ID).expect("first session");
    assert_eq!(prompt, "first run");
    assert!(!reply.is_empty(), "the echo run must have replied");
    drop(before);

    // The simulated restart: a new registry, the same memory daemon.
    let after = durable_registry(memory.socket());
    let value = run(
        Arc::clone(&after),
        json!({
            "task_description": "second run",
            "managed_session_id": MANAGED_ID,
            "project": project.path().to_string_lossy(),
        }),
    )
    .await
    .expect("task.run after the restart must adopt the restored session");
    assert_eq!(value["session_id"], MANAGED_ID, "{value}");
    await_terminal(&after, MANAGED_ID).await;

    let restored = after.status(MANAGED_ID).expect("restored session");
    assert_eq!(restored.task, original.task, "task is the record's");
    assert_eq!(restored.created_at, original.created_at, "same session");
    assert_eq!(restored.binding.root(), original.binding.root());
    assert_eq!(restored.status, crate::session::SessionStatus::Finished);
    assert_eq!(
        after.list().len(),
        1,
        "adopt must not mint a second session"
    );

    // The second run's conversation started from the rebuilt history.
    let transcript = after
        .begin_pm_transcript(MANAGED_ID, "unused", "third")
        .expect("pm transcript");
    let texts: Vec<String> = transcript
        .messages()
        .into_iter()
        .filter_map(|m| m.content)
        .collect();
    assert!(
        texts.iter().any(|t| t == "first run"),
        "prior prompt missing: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == &reply),
        "prior reply missing: {texts:?}"
    );
}

/// #12518 S2a fail-open check: memory down while adopting a known id is a
/// retryable `session_restore_unavailable`, and no session is minted under
/// the id. Fails before S2a: the call mints an empty session and succeeds.
/// Test: this test.
#[tokio::test]
async fn task_run_fails_closed_when_memory_is_down_on_adopt() {
    let state: FakeState = Arc::new(std::sync::Mutex::new(FakeMemory::default()));
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket());
    first_run(&before, &state, project.path()).await;
    drop(before);

    // Restart with the memory socket pointing at nothing.
    let dead = tempfile::tempdir().expect("dead socket dir");
    let after = durable_registry(&dead.path().join("memory.sock"));
    let err = run(
        Arc::clone(&after),
        json!({
            "task_description": "second run",
            "managed_session_id": MANAGED_ID,
            "project": project.path().to_string_lossy(),
        }),
    )
    .await
    .expect_err("memory down on adopt must fail closed");
    assert_eq!(err.code, -32011, "{err}");
    let data = err.data.clone().unwrap_or_default();
    assert_eq!(data["error_type"], "session_restore_unavailable", "{err}");
    assert_eq!(data["retryable"], true, "{err}");
    assert!(after.list().is_empty(), "no session may be minted");
    let slot = format!("tc-session:{MANAGED_ID}/record");
    assert!(
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot(&slot)
            .is_some(),
        "the durable record must be untouched"
    );
}

/// #12518 S2b: `task.run` with a plain `session_id` (the strict arm ta, the
/// GUI and the TUI use) restores a durable session after a restart and runs
/// on it. Fails before S2b: `session_not_found`.
/// Test: this test.
#[tokio::test]
async fn task_run_with_a_plain_session_id_restores_after_a_restart() {
    let state: FakeState = Arc::new(std::sync::Mutex::new(FakeMemory::default()));
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket());
    first_run(&before, &state, project.path()).await;
    drop(before);

    let after = durable_registry(memory.socket());
    let value = run(
        Arc::clone(&after),
        json!({
            "task_description": "second run",
            "session_id": MANAGED_ID,
            "project": project.path().to_string_lossy(),
        }),
    )
    .await
    .expect("a plain session_id must restore the durable session");
    assert_eq!(value["session_id"], MANAGED_ID, "{value}");
    await_terminal(&after, MANAGED_ID).await;
    assert_eq!(after.list().len(), 1, "restored, not minted twice");

    // An id memory holds no record of stays `session_not_found`.
    let err = run(
        Arc::clone(&after),
        json!({
            "task_description": "third run",
            "session_id": "7b6a5c4d-3e2f-4a1b-9c8d-7e6f5a4b3c2d",
            "project": project.path().to_string_lossy(),
        }),
    )
    .await
    .expect_err("unknown id");
    assert_eq!(err.code, -32007, "{err}");
    assert_eq!(after.list().len(), 1, "nothing minted for an unknown id");
}

/// #12518 S2b: a plain `session_id` with memory unreachable is the retryable
/// `-32011` and registers nothing. Fails before S2b: `-32007`.
/// Test: this test.
#[tokio::test]
async fn task_run_with_a_plain_session_id_fails_closed_when_memory_is_down() {
    let project = tempfile::tempdir().expect("project");
    let dead = tempfile::tempdir().expect("dead socket dir");
    let after = durable_registry(&dead.path().join("memory.sock"));
    let err = run(
        Arc::clone(&after),
        json!({
            "task_description": "second run",
            "session_id": MANAGED_ID,
            "project": project.path().to_string_lossy(),
        }),
    )
    .await
    .expect_err("memory down must fail closed");
    assert_eq!(err.code, -32011, "{err}");
    let data = err.data.clone().unwrap_or_default();
    assert_eq!(data["retryable"], true, "{err}");
    assert!(after.list().is_empty(), "no session may be registered");
}
