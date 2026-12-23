//! #12518 (S2a): `tcode serve` boot makes no memory call when no workstream
//! links a session; (S2b) with links and a hung memory, it still answers.
//!
//! Why: S2a's boot pass asked trusty-memory for durable session ids before the
//! router answered anything, so a slow or blocking memory daemon held every
//! `task.run` (`recall_content_e2e` timed out on it). With no linked session
//! ids there is nothing to prune, so the lookup is skipped.
//! What: spawns `tcode serve --stdio` on a fresh workstream store with a
//! recording mock memory socket, waits for one `session.list` answer (boot is
//! over by then), and asserts the mock saw no call.
//! Test: this file IS the test.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::support::{self, StdioSession, project_with_agents};

/// #12518: a fresh store has no linked session ids, so boot never dials
/// trusty-memory. Fails on 52d51444b3: boot calls `palace_info` and
/// `memory_list`.
/// Test: this test.
#[tokio::test]
async fn serve_boot_with_no_linked_sessions_makes_no_memory_call() {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = Arc::clone(&calls);
    let mock = support::spawn_mock_memory_daemon(
        move |method: &str, params: Value| -> support::uds_mock::MockFuture {
            let tool = params["name"].as_str().unwrap_or_default();
            recorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("{method} {tool}"));
            let answer = support::uds_mock::tools_call_envelope(&json!({"ok": true}));
            Box::pin(async move { Ok(answer) })
        },
    )
    .await;
    let socket = mock.socket().display().to_string();
    let project = project_with_agents();
    let mut daemon = StdioSession::spawn_with_mock_llm_variant_and_env(
        project.path(),
        trusty_code::task::mock_llm::MOCK_LLM_ECHO,
        &[(trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV, &socket)],
    );

    let listed = daemon.call(1, "session.list", json!({})).await;
    assert!(listed["error"].is_null(), "session.list failed: {listed}");

    let seen = calls.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(seen.is_empty(), "boot dialled trusty-memory: {seen:?}");
    daemon.shutdown_via_eof_and_assert_clean_exit().await;
}

/// #12518 S2b: with a linked session id on disk and a trusty-memory that never
/// answers, a restarted `tcode serve` answers `health` well inside the 5 s
/// memory RPC timeout: the durable lookup runs after the server is up.
/// Fails before S2b: boot waits on the hung lookup before serving.
/// Test: this test.
#[tokio::test]
async fn serve_boot_with_linked_sessions_and_a_hung_memory_answers_health() {
    let shared = tempfile::tempdir().expect("shared state");
    let home = shared.path().join("home");
    let data = shared.path().join("data");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&data).expect("data");
    let (home, data) = (home.display().to_string(), data.display().to_string());
    let project = project_with_agents();
    let state_env = [
        ("HOME", home.as_str()),
        (
            trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV,
            data.as_str(),
        ),
    ];

    // First daemon: link one session to a workstream, then exit.
    let mut first = StdioSession::spawn_with_mock_llm_variant_and_env(
        project.path(),
        trusty_code::task::mock_llm::MOCK_LLM_ECHO,
        &state_env,
    );
    let ws = first
        .call(1, "workstream.create", json!({"name": "ws"}))
        .await;
    let ws_id = ws["result"]["id"].clone();
    assert!(ws_id.is_string(), "workstream.create: {ws}");
    let created = first
        .call(
            2,
            "session.create",
            json!({"task": "t", "workstream_id": ws_id}),
        )
        .await;
    assert!(created["error"].is_null(), "session.create: {created}");
    first.shutdown_via_eof_and_assert_clean_exit().await;

    // Restart against a memory daemon that never answers.
    let hung = support::spawn_mock_memory_daemon(
        move |_method: &str, _params: Value| -> support::uds_mock::MockFuture {
            Box::pin(std::future::pending())
        },
    )
    .await;
    let socket = hung.socket().display().to_string();
    let mut env = state_env.to_vec();
    env.push((trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV, &socket));
    let started = std::time::Instant::now();
    let mut second = StdioSession::spawn_with_mock_llm_variant_and_env(
        project.path(),
        trusty_code::task::mock_llm::MOCK_LLM_ECHO,
        &env,
    );
    let health = second.call(1, "health", json!({})).await;
    let elapsed = started.elapsed();
    assert!(health["error"].is_null(), "health: {health}");
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "boot waited on trusty-memory: health took {elapsed:?}"
    );
    second.shutdown_via_eof_and_assert_clean_exit().await;
}
