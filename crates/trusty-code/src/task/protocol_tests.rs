//! Tests for `task.run` (#2056, #3178's per-call project convergence). Split
//! out of `protocol.rs` per the crate's `_tests.rs` sibling-file convention
//! (see `executor_tests.rs` for precedent) to keep the production file under
//! the 500-SLOC cap.

use super::*;
use crate::jsonrpc::Request;
use tokio::sync::mpsc;

fn test_ctx() -> ConnectionContext {
    let (tx, _rx) = mpsc::unbounded_channel();
    ConnectionContext::new(tx)
}

fn agents_dir() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("agents tempdir");
    std::fs::write(
        tmp.path().join("pm.md"),
        "---\nname: pm\nmodel: openai/gpt-4o-mini\n---\n\nYou are the PM.\n",
    )
    .expect("write pm.md");
    std::fs::write(
        tmp.path().join("python-engineer.md"),
        "---\nname: python-engineer\nmodel: deepseek/deepseek-chat\n---\n\nengineer\n",
    )
    .expect("write python-engineer.md");
    tmp
}

/// `register` must wire `task.run` so the router recognises it.
#[tokio::test]
async fn register_wires_task_run() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by `ENV_LOCK` above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let mut router = Router::new();
    register(
        &mut router,
        registry,
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    );

    let req = Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "task.run".to_string(),
        params: Some(json!({"task_description": "say hi"})),
    };
    let resp = router.dispatch(req, &test_ctx()).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    assert!(
        resp.error.is_none(),
        "task.run should succeed, got {:?}",
        resp.error
    );
    assert_eq!(resp.result.unwrap()["status"], "running");
}

/// `task.run` must be callable with NO project bound at all (AC-16.1) —
/// the change that makes the shell's entry screen (7a) implementable. This
/// call was impossible before: `register` took a required `PathBuf`.
#[tokio::test]
async fn register_wires_task_run_projectless() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let mut router = Router::new();
    register(
        &mut router,
        registry,
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    );

    let req = Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "task.run".to_string(),
        params: Some(json!({"task_description": "just chat"})),
    };
    let resp = router.dispatch(req, &test_ctx()).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    assert!(
        resp.error.is_none(),
        "projectless task.run must succeed, got {:?}",
        resp.error
    );
    let result = resp.result.expect("a result");
    assert_eq!(result["status"], "running");
    assert_eq!(
        result["binding"]["state"], "projectless",
        "task.run must report the projectless binding back to the caller: {result}"
    );
}

/// An empty `task_description` must map to `-32003 invalid_argument`.
#[tokio::test]
async fn task_run_rejects_empty_task_description() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let err = task_run(
        registry,
        json!({"task_description": "   "}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32003);
}

/// Omitting `session_id` must mint a fresh session.
#[tokio::test]
async fn task_run_creates_session_when_none_given() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");

    let result = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = result.expect("task.run should succeed");
    let session_id = value["session_id"].as_str().expect("session_id string");
    assert!(
        registry.status(session_id).is_ok(),
        "a new session must have been created"
    );
}

/// (#4351) `task.run`'s response carries a `result` object, and every key it
/// carried before #4351 is still there and unchanged.
///
/// Why: the whole point of the change is that a caller gets something
/// actionable back — and that adding it broke nothing. `task.run` is
/// asynchronous, so the only truthful status at return time is `pending` with
/// no refs; a `success` here would be a lie about a run that has not happened.
/// Test: this test.
#[tokio::test]
async fn task_run_response_carries_a_pending_result() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");

    let result = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = result.expect("task.run should succeed");

    // Backward compatibility: the pre-#4351 keys are untouched.
    assert!(value["session_id"].is_string());
    assert_eq!(value["status"], "running");
    assert!(value["mode"].is_string());
    assert!(value["binding"].is_object());

    assert_eq!(value["result"]["status"], "pending");
    assert!(value["result"]["diff_ref"].is_null());
    assert!(value["result"]["branch"].is_null());
    assert!(value["result"]["pr_ref"].is_null());
    assert!(value["result"]["summary"].is_null());
}

/// `task.run` must resolve `HarnessMode` per §5.9's three-tier
/// precedence and report it BOTH in its own immediate response AND on
/// the session (queryable via `session.status`/`get_transcript`
/// afterward) — #2059.
///
/// Why: this is the integration point proving the wiring
/// `crate::mode::resolve_mode`'s own unit tests cannot: that
/// `task::protocol::task_run` actually reads the `mode` request param,
/// the project's `.claude/settings.json`, and `TRUSTY_CODE_MODE`, in
/// that precedence, and persists the result via
/// `SessionRegistry::set_mode` before spawning the run.
/// What: covers default (nothing set), settings.json alone,
/// task-param-over-settings.json, and env-var-over-everything.
/// Test: this test.
#[tokio::test]
async fn task_run_resolves_and_reports_mode() {
    let _mock_guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    let _mode_guard = crate::mode::MODE_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by both locks above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
        std::env::remove_var(crate::mode::MODE_ENV_VAR);
    }
    let agents = agents_dir();

    // 1. Nothing set anywhere -> default (daily-driver).
    let project = tempfile::tempdir().expect("project tempdir");
    let registry = Arc::new(SessionRegistry::new());
    let value = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    assert_eq!(value["mode"], "daily-driver");
    let session_id = value["session_id"].as_str().unwrap().to_string();
    assert_eq!(
        registry.status(&session_id).unwrap().mode,
        Some(crate::mode::HarnessMode::DailyDriver)
    );

    // 2. `.claude/settings.json` alone sets parity.
    let project2 = tempfile::tempdir().expect("project tempdir");
    std::fs::create_dir_all(project2.path().join(".claude")).expect("mkdir");
    std::fs::write(
        project2.path().join(".claude").join("settings.json"),
        r#"{"code_harness": {"mode": "parity"}}"#,
    )
    .expect("write settings.json");
    let registry2 = Arc::new(SessionRegistry::new());
    let value2 = task_run(
        Arc::clone(&registry2),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project2.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    assert_eq!(value2["mode"], "parity");

    // 3. A `mode` request param overrides settings.json (still parity
    //    from settings.json here, but requesting daily-driver must win).
    let registry3 = Arc::new(SessionRegistry::new());
    let value3 = task_run(
        Arc::clone(&registry3),
        json!({"task_description": "say hi", "mode": "daily-driver"}),
        ProjectBinding::resolve(Some(project2.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    assert_eq!(
        value3["mode"], "daily-driver",
        "task.run's mode param must override settings.json"
    );

    // 4. TRUSTY_CODE_MODE overrides EVERYTHING, including a task param.
    unsafe {
        std::env::set_var(crate::mode::MODE_ENV_VAR, "parity");
    }
    let registry4 = Arc::new(SessionRegistry::new());
    let value4 = task_run(
        Arc::clone(&registry4),
        json!({"task_description": "say hi", "mode": "daily-driver"}),
        ProjectBinding::resolve(Some(project2.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    assert_eq!(
        value4["mode"], "parity",
        "TRUSTY_CODE_MODE must win over a task.run mode param"
    );

    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
        std::env::remove_var(crate::mode::MODE_ENV_VAR);
    }
}

/// A `session_id` that does not exist must propagate `session_not_found`.
#[tokio::test]
async fn task_run_unknown_session_id_errors() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");

    let err = task_run(
        registry,
        json!({"task_description": "say hi", "session_id": "does-not-exist"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32007);
}

/// Omitting `project` must keep today's process-boot-time binding
/// unchanged (#3178 back-compat) — the daemon's `binding` param, not
/// `ProjectBinding::None`.
#[tokio::test]
async fn task_run_without_project_keeps_boot_binding() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let boot_project = tempfile::tempdir().expect("project tempdir");
    let boot_binding = ProjectBinding::resolve(Some(boot_project.path().to_path_buf()))
        .expect("tempdir must bind");

    let value = task_run(
        registry,
        json!({"task_description": "say hi"}),
        boot_binding.clone(),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    assert_eq!(value["binding"], boot_binding.to_json());
}

/// A per-call `project` must override the boot-time binding for this
/// call, resolved through the same `ProjectBinding::resolve` helper
/// `session.create` uses (#3178, DOC-39 §5.5/AC-16.2).
#[tokio::test]
async fn task_run_with_project_overrides_boot_binding() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let call_project = tempfile::tempdir().expect("project tempdir");

    let value = task_run(
        registry,
        json!({
            "task_description": "say hi",
            "project": call_project.path().to_string_lossy(),
        }),
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    assert_eq!(
        value["binding"]["state"], "directory",
        "the per-call project must bind, not stay projectless: {value}"
    );
}

/// A `project` naming a nonexistent path must map to `-32003
/// invalid_argument`, matching `session.create`'s error mapping for the
/// same failure mode.
#[tokio::test]
async fn task_run_rejects_invalid_project() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();

    let err = task_run(
        registry,
        json!({"task_description": "say hi", "project": "/no/such/path/anywhere"}),
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32003);
}

/// A `session_id` for an existing session must reuse it, not mint a new
/// one.
#[tokio::test]
async fn task_run_sessionful_reuses_existing_session() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let existing = registry.create(
        "say hi".to_string(),
        None,
        crate::binding::ProjectBinding::None,
    );
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");

    let result = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "session_id": existing.id}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = result.expect("task.run should succeed");
    assert_eq!(value["session_id"], existing.id);
}

/// `session_id` + a `project` that RESTATES the reused session's own
/// binding root must succeed (#3178, code-critic PR #3189 fix) — the
/// invariant only forbids a DIFFERENT root, never the same one.
#[tokio::test]
async fn task_run_session_id_with_matching_project_succeeds() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let session_binding =
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind");
    let existing = registry.create("say hi".to_string(), None, session_binding);

    let result = task_run(
        Arc::clone(&registry),
        json!({
            "task_description": "say hi",
            "session_id": existing.id,
            "project": project.path().to_string_lossy(),
        }),
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = result.expect("a project restating the session's own binding must succeed");
    assert_eq!(value["session_id"], existing.id);
    assert_eq!(value["binding"]["state"], "directory");
}

/// `session_id` + a `project` naming a DIFFERENT root than the reused
/// session's own persisted binding must be rejected with `-32003
/// invalid_argument` (#3178, code-critic HIGH finding, PR #3189) — never
/// silently executed against a project `session.status`/`session.list`
/// would never agree the session is bound to.
#[tokio::test]
async fn task_run_session_id_with_mismatched_project_is_rejected() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let session_project = tempfile::tempdir().expect("session project tempdir");
    let other_project = tempfile::tempdir().expect("other project tempdir");
    let session_binding = ProjectBinding::resolve(Some(session_project.path().to_path_buf()))
        .expect("tempdir must bind");
    let existing = registry.create("say hi".to_string(), None, session_binding);

    let err = task_run(
        registry,
        json!({
            "task_description": "say hi",
            "session_id": existing.id,
            "project": other_project.path().to_string_lossy(),
        }),
        ProjectBinding::None,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32003);
    assert!(
        err.message.contains("does not match session"),
        "error message must name the mismatch: {}",
        err.message
    );
}

/// A second `task.run` at the JSON-RPC entry point, issued AFTER the
/// first run against the same `session_id` has fully `Finished`, must be
/// ACCEPTED (#2344 resumption) rather than erroring — the acceptance
/// criterion "two sequential task.run calls on one session" exercised at
/// the actual RPC surface, not just `spawn_task_run` directly
/// (`task::executor::tests::spawn_task_run_second_call_after_finish_appends_to_cumulative_transcript`
/// covers the transcript-accumulation half; this test covers that
/// `task_run` itself — including its `registry.status(id)` existing-
/// session lookup — does not reject the resumed call).
#[tokio::test]
async fn task_run_second_call_after_finish_continues_the_session() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");

    let first = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("first task.run should succeed");
    let session_id = first["session_id"].as_str().unwrap().to_string();

    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
    loop {
        let status = registry.status(&session_id).expect("session must exist");
        if status.status.is_terminal() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "first run did not reach a terminal state within 5s"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
    }

    let second = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi again", "session_id": session_id}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = second.expect("a second task.run on a Finished session must be accepted");
    assert_eq!(value["session_id"], session_id);
    assert_eq!(value["status"], "running");
}

// -- Workstream binding (DOC-48 §4.1/§4.2, issue #3298) --

/// Seed a workstream and activate it on `workstreams`, returning its id.
async fn seed_active_workstream(
    workstreams: &crate::workstreams::SharedWorkstreamStore,
) -> crate::workstreams::WorkstreamId {
    let id = workstreams
        .lock()
        .await
        .create("active")
        .await
        .expect("create");
    crate::workstreams::activation::activate(workstreams, id, false)
        .await
        .expect("activate");
    id
}

/// `task.run` minting a NEW session with no explicit `workstream_id`, while
/// a workstream is active, must bind to the ACTIVE workstream (§4.2) and
/// publish `Event::SessionAdded`.
#[tokio::test]
async fn task_run_binds_ambient_active_workstream_and_publishes_session_added() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let active_id = seed_active_workstream(&workstreams).await;

    let mut rx = crate::events::subscribe();
    let value = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams.clone(),
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let value = value.expect("task.run should succeed");
    let session_id = value["session_id"].as_str().unwrap().to_string();

    let status = registry.status(&session_id).expect("status");
    assert_eq!(status.workstream_id, Some(active_id));

    let found = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let envelope = rx.recv().await.expect("event bus channel closed");
            if let crate::events::Event::SessionAdded {
                session_id: sid,
                workstream_id,
                ..
            } = envelope.event
                && sid == session_id
            {
                return workstream_id;
            }
        }
    })
    .await
    .expect("timed out waiting for SessionAdded");
    assert_eq!(found, active_id.to_string());
}

/// `task.run` reusing an EXISTING session that is already bound to a
/// workstream, with a `workstream_id` param naming a DIFFERENT workstream,
/// must be rejected (§4.1 AC-1.3 immutability) — mirroring the sibling
/// `project` mismatch guard.
#[tokio::test]
async fn task_run_mismatched_workstream_on_reuse_is_rejected() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let bound_id = seed_active_workstream(&workstreams).await;

    let first = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams.clone(),
    )
    .await
    .expect("first task.run should succeed");
    let session_id = first["session_id"].as_str().unwrap().to_string();

    let other_id = workstreams
        .lock()
        .await
        .create("other")
        .await
        .expect("create");
    let err = task_run(
        Arc::clone(&registry),
        json!({
            "task_description": "say hi again",
            "session_id": session_id,
            "workstream_id": other_id.to_string(),
        }),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams.clone(),
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    let err = err.expect_err("a mismatched workstream_id on reuse must be rejected");
    assert_eq!(err.code, -32003);
    assert_ne!(bound_id, other_id);
}

/// (PR #3354 code-critic HIGH 2 regression) A rejected bind on `task.run`'s
/// mint path must leave the `SessionRegistry` UNCHANGED — no phantom,
/// caller-invisible session may survive the error — for ALL THREE
/// caller-triggerable failure modes: closed workstream, unknown workstream,
/// malformed id. No mock-LLM env is needed: the rejection fires before
/// `build_llm_client` is ever reached.
#[tokio::test]
async fn task_run_rejected_bind_leaves_no_phantom_session() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let closed = workstreams
        .lock()
        .await
        .create("closed")
        .await
        .expect("create");
    workstreams.lock().await.close(closed).await.expect("close");

    let cases: &[(&str, String, i32)] = &[
        ("closed workstream", closed.to_string(), -32003),
        (
            "unknown workstream",
            crate::workstreams::WorkstreamId::new().to_string(),
            -32002,
        ),
        ("malformed id", "not-a-uuid".to_string(), -32602),
    ];
    for (label, ws_id, expected_code) in cases {
        let before = registry.list().len();
        let err = task_run(
            Arc::clone(&registry),
            json!({"task_description": "say hi", "workstream_id": ws_id}),
            ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
            agents.path().to_path_buf(),
            workstreams.clone(),
        )
        .await
        .expect_err("bind must be rejected");
        assert_eq!(err.code, *expected_code, "{label}: wrong error code");
        assert_eq!(
            registry.list().len(),
            before,
            "{label}: a rejected bind must not leave a phantom session"
        );
    }
    assert_eq!(
        registry.list().len(),
        0,
        "no session may exist after three rejected task.run calls"
    );
}

/// #8031: `task.run`'s `no_delegate` field defaults to `false` when omitted.
///
/// Why: the field is the API-side half of the `--no-delegate` flag. Without
/// `#[serde(default)]` every existing caller's body would fail to parse, and a
/// wrong default would silently disable delegation for every run.
/// What: deserialises a minimal request body through the real
/// `TaskRunRequestParams` and asserts the parsed field.
/// Test: this test.
#[test]
fn task_run_params_default_no_delegate_to_false() {
    let p: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi"})).expect("minimal body parses");
    assert!(!p.no_delegate, "an omitted no_delegate must parse as false");
}

/// #8031: `no_delegate: true` round-trips through `task.run`'s serde.
///
/// Why/What: pins the wire spelling the CLI's thin-client path sends
/// (`cli::run_task::build_run_params`) against the field that parses it.
/// Test: this test.
#[test]
fn task_run_params_parse_no_delegate_true() {
    let p: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi", "no_delegate": true}))
            .expect("body with no_delegate parses");
    assert!(p.no_delegate, "no_delegate: true must parse as true");
}

// ── #8030 / #8128: `task.run`'s pm_model / max_turns fields ────────────────

/// #8030: `pm_model` round-trips through `task.run`'s serde.
///
/// Why/What: pins the wire spelling the CLI's thin-client path sends
/// (`cli::run_task::build_run_params`) against the field that parses it — the
/// exact seam a rename would silently break, since no compiler check spans it.
/// Test: this test.
#[test]
fn task_run_params_parse_pm_model() {
    let p: TaskRunRequestParams = serde_json::from_value(
        json!({"task_description": "say hi", "pm_model": "anthropic/claude-opus-5"}),
    )
    .expect("body with pm_model parses");
    assert_eq!(p.pm_model.as_deref(), Some("anthropic/claude-opus-5"));
}

/// #8030: an omitted `pm_model` parses as `None`.
///
/// Why: every pre-#8030 caller sends a body without the field; a missing
/// `#[serde(default)]` would turn all of them into parse errors.
/// What: deserialises a minimal body and asserts `None`.
/// Test: this test.
#[test]
fn task_run_params_default_pm_model_to_none() {
    let p: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi"})).expect("minimal body parses");
    assert!(
        p.pm_model.is_none(),
        "an omitted pm_model must parse as None"
    );
}

/// #8128: `max_turns` round-trips through `task.run`'s serde, and an omitted
/// field parses as `None`.
///
/// Why/What: same wire-spelling seam as `pm_model` above, plus the
/// absent-means-unchanged guarantee the turn-cap override rests on.
/// Test: this test.
#[test]
fn task_run_params_parse_max_turns() {
    let set: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi", "max_turns": 24}))
            .expect("body with max_turns parses");
    assert_eq!(set.max_turns, Some(24));

    let unset: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi"})).expect("minimal body parses");
    assert!(unset.max_turns.is_none());
}

// ── #8184: a `session.create`d session's agent shape drives its turns ────────

/// Mint a session through the REAL `session.create` handler and return its id.
///
/// Why (#8184): the tests below have to observe what a session minted the way
/// `tcode tui` mints one actually runs, so they must go through
/// `session::protocol`'s own handler rather than `SessionRegistry::create` —
/// the default they are asserting lives in that handler.
/// What: registers `session.*` on a throwaway `Router` and dispatches
/// `session.create` with `extra` merged into the params.
/// Test: `task_run_on_a_default_session_never_delegates`,
/// `task_run_on_a_delegating_session_still_delegates`.
async fn create_session(
    registry: Arc<SessionRegistry>,
    workstreams: crate::workstreams::SharedWorkstreamStore,
    project: &std::path::Path,
    extra: Value,
) -> String {
    let mut router = Router::new();
    crate::session::protocol::register(&mut router, registry, workstreams);
    let mut params = json!({"task": "tcode tui session", "project": project});
    for (k, v) in extra.as_object().expect("extra must be an object") {
        params[k] = v.clone();
    }
    let resp = router
        .dispatch(
            Request {
                jsonrpc: Some("2.0".to_string()),
                id: Some(json!(1)),
                method: "session.create".to_string(),
                params: Some(params),
            },
            &test_ctx(),
        )
        .await;
    assert!(resp.error.is_none(), "session.create: {:?}", resp.error);
    resp.result.expect("result")["id"]
        .as_str()
        .expect("id")
        .to_string()
}

/// Block until `id`'s run reaches a terminal state.
async fn await_terminal(registry: &SessionRegistry, id: &str) {
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(20);
    loop {
        if registry
            .status(id)
            .expect("session must exist")
            .status
            .is_terminal()
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run did not reach a terminal state within 20s"
        );
        tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;
    }
}

/// Every sub-agent this session's run spawned, and every `(agent, tool)` pair
/// it started.
///
/// Why (#8184): "did this turn delegate" is answered by `AgentSpawned`, not by
/// `ToolStarted` — the loop emits a `ToolStarted` for a requested tool even
/// when the registry does not carry it, so a scripted `delegate_to_agent` call
/// against the solo registry still shows up as a started (and immediately
/// failed) call. A sub-agent is spawned only when the tool really ran, and the
/// tool attribution says who did the work.
/// Test: `task_run_on_a_default_session_never_delegates`,
/// `task_run_on_a_delegating_session_still_delegates`.
fn spawns_and_tool_calls(
    registry: &SessionRegistry,
    id: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut spawned = Vec::new();
    let mut calls = Vec::new();
    for e in registry.replay(id).expect("session must exist") {
        match &e.event {
            crate::events::Event::AgentSpawned { agent, .. } => spawned.push(agent.clone()),
            crate::events::Event::ToolStarted { agent, tool, .. } => {
                calls.push((agent.clone(), tool.clone()))
            }
            _ => {}
        }
    }
    (spawned, calls)
}

/// #8184 CLOSURE TEST: a turn on a DEFAULT `session.create`d session issues
/// ZERO `delegate_to_agent` calls.
///
/// Why: this is the issue's stated must-be-true, driven through the two real
/// handlers `tcode tui` drives — `session.create` (no `delegate` param, the
/// TUI's own call) then `task.run` (no `no_delegate` param, exactly what
/// `run_chat_turn` sends). A unit test on either handler alone would not show
/// that the session's shape survives the hop between them.
/// What: mints a default session, runs one turn under the `echo` mock whose
/// FIRST scripted response is a `delegate_to_agent` call, and asserts NO
/// sub-agent was spawned and that the run's own `bash` call was made by the
/// top-level agent itself. FAILS before #8184: the session was delegating, the
/// tool was registered, and `python-engineer` ran the turn.
/// Test: this test.
#[tokio::test]
async fn task_run_on_a_default_session_never_delegates() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let session_id = create_session(
        Arc::clone(&registry),
        workstreams.clone(),
        project.path(),
        json!({}),
    )
    .await;

    let value = task_run(
        Arc::clone(&registry),
        json!({"task_description": "add a doc comment to fn X", "session_id": session_id}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams,
    )
    .await
    .expect("task.run should succeed");
    assert_eq!(value["status"], "running");
    await_terminal(&registry, &session_id).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }

    let (spawned, calls) = spawns_and_tool_calls(&registry, &session_id);
    assert!(
        spawned.is_empty(),
        "a default TUI session must spawn no sub-agent; got {spawned:?}"
    );
    assert!(
        calls
            .iter()
            .any(|(agent, tool)| agent == "pm" && tool == "bash"),
        "the top-level agent must run the tool itself; got {calls:?}"
    );
}

/// #8184 companion: a session created with `delegate: true` still delegates.
///
/// Why: without this, `task_run_on_a_default_session_never_delegates` would
/// also pass if delegation had been removed outright — the default change
/// would be indistinguishable from losing the PM entirely.
/// What: the same flow with `delegate: true` on `session.create`, asserting the
/// scripted `delegate_to_agent` call really spawns `python-engineer`.
/// Test: this test.
#[tokio::test]
async fn task_run_on_a_delegating_session_still_delegates() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let session_id = create_session(
        Arc::clone(&registry),
        workstreams.clone(),
        project.path(),
        json!({"delegate": true}),
    )
    .await;

    task_run(
        Arc::clone(&registry),
        json!({"task_description": "ship the feature", "session_id": session_id}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams,
    )
    .await
    .expect("task.run should succeed");
    await_terminal(&registry, &session_id).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }

    let (spawned, calls) = spawns_and_tool_calls(&registry, &session_id);
    assert!(
        spawned.iter().any(|a| a == "python-engineer"),
        "delegate: true must keep the PM's delegation; spawned {spawned:?}, calls {calls:?}"
    );
}

/// #8184: `no_delegate: true` against a DELEGATING session is rejected, and
/// the session's reported shape is what the run would have used.
///
/// Why: the effective shape and the persisted one must never diverge —
/// `session.status`/`session.list` keep reporting the persisted value, so a
/// call that silently ran the other shape is the record-vs-run divergence the
/// sibling `project` guard exists to prevent (PR #3189). Rejecting is what
/// makes "a session's reported shape IS the shape it runs" true by
/// construction.
/// What: mints a delegating session through `session.create`, then asserts
/// (a) `task.run` with `no_delegate: true` is `-32003 invalid_argument`,
/// (b) the session still reports `no_delegate: false`, and (c) the same call
/// WITHOUT the param is accepted, so the guard rejects only the mismatch.
/// Test: this test.
#[tokio::test]
async fn task_run_no_delegate_against_a_delegating_session_is_rejected() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let workstreams = crate::workstreams::test_shared_store().await;
    let session_id = create_session(
        Arc::clone(&registry),
        workstreams.clone(),
        project.path(),
        json!({"delegate": true}),
    )
    .await;

    let err = task_run(
        Arc::clone(&registry),
        json!({
            "task_description": "say hi",
            "session_id": session_id,
            "no_delegate": true,
        }),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams.clone(),
    )
    .await
    .expect_err("a shape mismatch must be rejected");
    assert_eq!(err.code, -32003);

    let session = serde_json::to_value(registry.status(&session_id).expect("session must exist"))
        .expect("serialize");
    assert_eq!(
        session["no_delegate"],
        json!(false),
        "the rejected call must not have changed the reported shape: {session}"
    );

    // The guard rejects the MISMATCH, not the session.
    task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "session_id": session_id}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        workstreams,
    )
    .await
    .expect("restating the session's own shape must be accepted");
    await_terminal(&registry, &session_id).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
}

/// #8184: a `task.run` that mints its OWN session records that call's shape.
///
/// Why: the inheritance above only works if the mint path persists what it
/// was asked for — otherwise a `tcode run-task --no-delegate` session would
/// silently regain `delegate_to_agent` on its second turn.
/// What: `task.run` with `no_delegate: true` and no `session_id`, asserting
/// the minted session reports `no_delegate: true`. FAILS before #8184 — the
/// field did not exist, so the assertion reads `null`.
/// Test: this test.
#[tokio::test]
async fn task_run_minted_session_records_its_no_delegate() {
    let _guard = super::super::mock_llm::MOCK_LLM_ENV_LOCK.lock().await;
    // SAFETY: test-only env mutation; serialized by the lock above.
    unsafe {
        std::env::set_var(
            super::super::mock_llm::MOCK_LLM_ENV,
            super::super::mock_llm::MOCK_LLM_ECHO,
        );
    }
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let value = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "no_delegate": true}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect("task.run should succeed");
    let session_id = value["session_id"]
        .as_str()
        .expect("session_id")
        .to_string();
    await_terminal(&registry, &session_id).await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }

    let session = serde_json::to_value(registry.status(&session_id).expect("session must exist"))
        .expect("serialize");
    assert_eq!(
        session["no_delegate"],
        json!(true),
        "a --no-delegate run's session must remember it; got {session}"
    );
}

/// #8128: `max_turns: 0` is rejected with `-32003 invalid_argument` before a
/// session is minted.
///
/// Why: a zero-turn loop makes no LLM call at all and would report the empty
/// result as a normal run. Rejecting it in the handler — rather than letting
/// it through to `AgentLoopConfig` — is also what keeps a direct RPC caller
/// from bypassing the CLI flag's own `value_parser` range check.
/// What: drives the real `task_run` handler with a zero cap and asserts the
/// error code.
/// Test: this test.
#[tokio::test]
async fn task_run_rejects_zero_max_turns() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let err = task_run(
        registry,
        json!({"task_description": "say hi", "max_turns": 0}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32003);
}

// ---------------------------------------------------------------------------
// #12518 (S1): `managed_session_id` — a tm-managed id survives a restart.
// ---------------------------------------------------------------------------

/// A tm-style managed session id (a UUID, as `TM_MANAGED_SESSION_ID` carries).
const MANAGED_ID: &str = "6f1c2e4a-8b3d-4c5e-9f7a-1b2c3d4e5f60";

/// Drive `task_run` with the offline echo LLM, serialized on the env lock.
async fn run_with_mock_llm(
    registry: Arc<SessionRegistry>,
    params: Value,
    binding: ProjectBinding,
) -> Result<Value, RpcError> {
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
        binding,
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await;
    unsafe {
        std::env::remove_var(super::super::mock_llm::MOCK_LLM_ENV);
    }
    result
}

/// Call `session.create` through a real router over `registry`.
async fn session_create_rpc(
    registry: &Arc<SessionRegistry>,
    params: Value,
) -> crate::jsonrpc::Response {
    let mut router = Router::new();
    crate::session::protocol::register(
        &mut router,
        Arc::clone(registry),
        crate::workstreams::test_shared_store().await,
    );
    let req = Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "session.create".to_string(),
        params: Some(params),
    };
    router.dispatch(req, &test_ctx()).await
}

/// #12518: an unknown `managed_session_id` mints the session under exactly
/// that id. Fails before #12518: the id is a fresh UUIDv4.
/// Test: this test.
#[tokio::test]
async fn task_run_mints_under_an_unknown_managed_session_id() {
    let registry = Arc::new(SessionRegistry::new());
    let value = run_with_mock_llm(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "managed_session_id": MANAGED_ID}),
        ProjectBinding::None,
    )
    .await
    .expect("task.run with a managed id must succeed");
    assert_eq!(value["session_id"], MANAGED_ID, "got {value}");
    assert!(
        registry.status(MANAGED_ID).is_ok(),
        "the registry must hold the managed id"
    );
}

/// #12518 identity half of the restart test: a second `task.run` with the same
/// managed id against a NEW registry (a restarted daemon) gets the same
/// session id back. State restore is S2 and is not asserted here.
/// Test: this test.
#[tokio::test]
async fn task_run_managed_session_id_survives_a_registry_restart() {
    let before = Arc::new(SessionRegistry::new());
    let first = run_with_mock_llm(
        before,
        json!({"task_description": "first run", "managed_session_id": MANAGED_ID}),
        ProjectBinding::None,
    )
    .await
    .expect("first task.run must succeed");

    // The daemon restarts: every in-memory session is gone.
    let after = Arc::new(SessionRegistry::new());
    let second = run_with_mock_llm(
        Arc::clone(&after),
        json!({"task_description": "second run", "managed_session_id": MANAGED_ID}),
        ProjectBinding::None,
    )
    .await
    .expect("task.run after the restart must succeed");

    assert_eq!(first["session_id"], MANAGED_ID, "first run: {first}");
    assert_eq!(
        second["session_id"], first["session_id"],
        "the restarted daemon must hand back the same session id"
    );
}

/// #12518: a KNOWN managed id is adopted, not minted again.
/// Test: this test.
#[tokio::test]
async fn task_run_adopts_a_known_managed_session_id() {
    let registry = Arc::new(SessionRegistry::new());
    let created = session_create_rpc(
        &registry,
        json!({"task": "say hi", "managed_session_id": MANAGED_ID}),
    )
    .await;
    assert!(
        created.error.is_none(),
        "session.create: {:?}",
        created.error
    );

    let value = run_with_mock_llm(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "managed_session_id": MANAGED_ID}),
        ProjectBinding::None,
    )
    .await
    .expect("adopting a known managed id must succeed");
    assert_eq!(value["session_id"], MANAGED_ID, "got {value}");
    assert_eq!(
        registry.list().len(),
        1,
        "adopt must not mint a second session"
    );
}

/// #12518: adopting a known managed id keeps the reuse arm's project guard.
/// Test: this test.
#[tokio::test]
async fn task_run_managed_session_id_adopt_keeps_the_project_guard() {
    let registry = Arc::new(SessionRegistry::new());
    let session_project = tempfile::tempdir().expect("session project tempdir");
    let other_project = tempfile::tempdir().expect("other project tempdir");
    let created = session_create_rpc(
        &registry,
        json!({
            "task": "say hi",
            "project": session_project.path().to_string_lossy(),
            "managed_session_id": MANAGED_ID,
        }),
    )
    .await;
    assert!(
        created.error.is_none(),
        "session.create: {:?}",
        created.error
    );

    let err = run_with_mock_llm(
        registry,
        json!({
            "task_description": "say hi",
            "managed_session_id": MANAGED_ID,
            "project": other_project.path().to_string_lossy(),
        }),
        ProjectBinding::None,
    )
    .await
    .expect_err("a different project must be rejected on adopt");
    assert_eq!(err.code, -32003);
    assert!(
        err.message.contains("does not match session"),
        "{}",
        err.message
    );
}

/// #12518: a malformed managed id is `-32003 invalid_argument`.
/// Test: this test.
#[tokio::test]
async fn task_run_rejects_a_malformed_managed_session_id() {
    let registry = Arc::new(SessionRegistry::new());
    let err = run_with_mock_llm(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "managed_session_id": "not-a-uuid"}),
        ProjectBinding::None,
    )
    .await
    .expect_err("a malformed managed id must be rejected");
    assert_eq!(err.code, -32003);
    assert!(
        registry.list().is_empty(),
        "a rejected call must mint nothing"
    );
}

/// #12518: `session_id` and `managed_session_id` together are ambiguous.
/// Test: this test.
#[tokio::test]
async fn task_run_rejects_session_id_with_managed_session_id() {
    let registry = Arc::new(SessionRegistry::new());
    let existing = registry.create("say hi".to_string(), None, ProjectBinding::None);
    let err = run_with_mock_llm(
        registry,
        json!({
            "task_description": "say hi",
            "session_id": existing.id,
            "managed_session_id": MANAGED_ID,
        }),
        ProjectBinding::None,
    )
    .await
    .expect_err("both ids at once must be rejected");
    assert_eq!(err.code, -32003);
}

/// #12518 (code-critic MEDIUM): a managed-id mint that loses a race to a
/// concurrent mint answers `already_exists` and never binds the winner's id
/// into the caller's workstream on disk.
///
/// Why: a pre-inserted id is simply adopted, so the race is staged: the test
/// holds the workstream store lock while `task.run` passes its registry lookup
/// and parks on that lock, inserts the id, then releases the lock.
/// What: asserts `-32009 already_exists` and that the open workstream's `session_ids` stays
/// free of the id.
/// Test: this test.
#[tokio::test]
async fn task_run_refused_managed_mint_never_binds_a_workstream() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let workstreams = crate::workstreams::test_shared_store().await;
    let ws = workstreams
        .lock()
        .await
        .create("open")
        .await
        .expect("create");
    let guard = workstreams.lock().await;
    let run = task_run(
        Arc::clone(&registry),
        json!({
            "task_description": "say hi",
            "managed_session_id": MANAGED_ID,
            "workstream_id": ws.to_string(),
        }),
        ProjectBinding::None,
        agents.path().to_path_buf(),
        workstreams.clone(),
    );
    let racer = async {
        tokio::task::yield_now().await;
        registry
            .create_with_id(
                MANAGED_ID.to_string(),
                "winner".to_string(),
                None,
                ProjectBinding::None,
                false,
            )
            .expect("the racing mint wins");
        drop(guard);
    };
    let (result, ()) = tokio::join!(run, racer);
    let err = result.expect_err("the losing mint must be refused");
    assert_eq!(err.code, -32009, "already_exists: {}", err.message);
    let bound = workstreams
        .lock()
        .await
        .get(ws)
        .await
        .expect("get")
        .session_ids;
    assert!(
        !bound.contains(&MANAGED_ID.to_string()),
        "a refused mint must not bind the workstream: {bound:?}"
    );
}

// ── #12518: `task.run`'s provider fields ───────────────────────────────────

/// Why (#12518): the provider sits beside each model on `task.run`.
/// What: `pm_provider`/`provider_override` parse to the typed provider, and an
/// omitted field is `None` (pre-#12518 bodies keep parsing).
/// Test: this test.
#[test]
fn task_run_params_parse_providers() {
    let p: TaskRunRequestParams = serde_json::from_value(json!({
        "task_description": "say hi",
        "pm_model": "us.moonshotai.kimi-k3",
        "pm_provider": "bedrock",
        "provider_override": "openrouter",
    }))
    .expect("body with providers parses");
    assert_eq!(p.pm_provider, Some(crate::provider::RouteProvider::Bedrock));
    assert_eq!(
        p.provider_override,
        Some(crate::provider::RouteProvider::OpenRouter)
    );
    let bare: TaskRunRequestParams =
        serde_json::from_value(json!({"task_description": "say hi"})).expect("minimal body");
    assert!(bare.pm_provider.is_none() && bare.provider_override.is_none());
}

/// Why (#12518): an unknown provider must be a clear error before a session
/// is minted, never a silent OpenRouter fallback.
/// What: `pm_provider: "azure"` is `invalid_params` naming the provider.
/// Test: this test.
#[tokio::test]
async fn task_run_rejects_an_unknown_provider() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let err = task_run(
        Arc::clone(&registry),
        json!({"task_description": "say hi", "pm_provider": "azure"}),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, -32602, "{err:?}");
    assert!(err.message.contains("unknown provider `azure`"), "{err:?}");
}

/// Why (#12518): a provider for an agent that does not load must fail the
/// call, never pin `DEFAULT_MODEL` to that provider and run.
/// What: `pm_provider: bedrock` for a missing agent is `invalid_params`
/// naming the agent, before any session is minted.
/// Test: this test.
#[tokio::test]
async fn task_run_rejects_a_provider_for_an_agent_that_does_not_load() {
    let registry = Arc::new(SessionRegistry::new());
    let agents = agents_dir();
    let project = tempfile::tempdir().expect("project tempdir");
    let err = task_run(
        Arc::clone(&registry),
        json!({
            "task_description": "say hi",
            "agent_name": "no-such-agent-12518",
            "pm_provider": "bedrock",
        }),
        ProjectBinding::resolve(Some(project.path().to_path_buf())).expect("tempdir must bind"),
        agents.path().to_path_buf(),
        crate::workstreams::test_shared_store().await,
    )
    .await
    .expect_err("a provider for an unloadable agent must fail the call");
    assert_eq!(err.code, -32602, "{err:?}");
    assert!(err.message.contains("no-such-agent-12518"), "{err:?}");
}
