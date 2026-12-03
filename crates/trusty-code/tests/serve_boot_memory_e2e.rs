//! #12518 (S2a): `tcode serve` boot makes no memory call when no workstream
//! links a session.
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
