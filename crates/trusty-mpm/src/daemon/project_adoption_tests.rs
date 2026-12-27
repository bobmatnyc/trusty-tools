//! Both registration transports adopt the same worktrees, and say so (#7357).
//!
//! Why: #7357's first round wired the backfill into the MCP tool only, so
//! `tm projects register` — which goes through `POST /api/v1/projects` —
//! persisted a project record and adopted nothing. A test that exercises ONE
//! transport cannot catch that; these two drive both against the same checkout
//! and compare what each wrote.
//! What: a transport-parity test over the adoption store, and a response-shape
//! test asserting a skipped worktree reaches the caller.
//! Test: this file IS the test module.

use super::*;
use crate::daemon::managed_routes::project_registry_routes::{
    RegisterProjectBody, register_project_registry_op,
};
use crate::daemon::mcp_project::project_register;
use crate::daemon::search_project_ensure::search_project_ensure_tests::FakeSearch;
use crate::project::{AdoptionStore, SkipReason};
use crate::session_manager::worktree_git_fixture::GitWorktreeFixture;

async fn isolated_state() -> Arc<DaemonState> {
    let root = tempfile::tempdir().expect("tempdir").keep();
    Arc::new(DaemonState::with_root_isolated_managed(root).await)
}

/// Every adoption record a state holds, as `(project, worktree basename)`.
fn adopted(state: &Arc<DaemonState>) -> Vec<(String, String)> {
    let store = AdoptionStore::load(&crate::project::registry_data_dir_under(
        state.framework_root(),
    ));
    let mut rows: Vec<(String, String)> = store
        .entries()
        .iter()
        .map(|e| {
            (
                e.project.clone(),
                e.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    rows.sort();
    rows
}

fn register_body(name: &str, repo_url: &str) -> RegisterProjectBody {
    RegisterProjectBody {
        name: name.to_string(),
        repo_url: repo_url.to_string(),
        default_branch: None,
        description: None,
        tags: None,
        stack_hint: None,
        gh_user: None,
        gh_account: None,
        gh_config_dir: None,
        worktree: None,
    }
}

/// The CLI transport must adopt exactly what the MCP tool adopts (#7357 review
/// finding 1).
///
/// Why: `tm projects register` calls `POST /api/v1/projects`, whose body
/// persisted the record and ran no backfill — the reported bug, still live on
/// the command an operator is most likely to run. Red against the round-1 fix.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_register_adopts_the_same_worktrees_across_transports() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("pre-one");
    fx.add_worktree("pre-two");
    let checkout = fx.repo.to_str().expect("utf8 checkout");

    let via_mcp = isolated_state().await;
    project_register(
        &via_mcp, "gnomish", checkout, None, None, None, None, None, None,
    )
    .await
    .expect("MCP register");

    let via_cli = isolated_state().await;
    register_project_registry_op(&via_cli, register_body("gnomish", checkout))
        .await
        .expect("CLI/HTTP register");

    let mcp_rows = adopted(&via_mcp);
    assert_eq!(mcp_rows.len(), 2, "the MCP transport adopts both worktrees");
    assert_eq!(
        adopted(&via_cli),
        mcp_rows,
        "both transports must write the same adoption records"
    );
}

/// A skipped worktree reaches the caller in the registration RESPONSE, not
/// only a `tracing` line (#7357 review finding 4).
///
/// Why: registration still succeeds when a candidate cannot be adopted, so the
/// report is the only way a caller learns that a worktree stayed invisible.
/// Test: this function IS the test.
#[tokio::test]
async fn register_response_names_a_skipped_worktree() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("pre-one");
    let broken = fx.repo.join(".claude").join("worktrees").join("broken");
    std::fs::create_dir_all(&broken).expect("broken worktree dir");
    let checkout = fx.repo.to_str().expect("utf8 checkout");

    let state = isolated_state().await;
    let response = register_project_registry_op(&state, register_body("gnomish", checkout))
        .await
        .expect("register must still succeed");

    assert_eq!(response.adoption.recorded, 1);
    assert_eq!(response.adoption.skipped, 1);
    let skipped = response
        .adoption
        .unrecorded
        .iter()
        .find(|u| u.reason == SkipReason::NoGitdirPointer)
        .expect("the skipped worktree must be named");
    assert!(skipped.path.ends_with("broken"), "got {:?}", skipped.path);

    // And it survives serialization — this is what an HTTP/RPC caller sees.
    let body = serde_json::to_value(&response).expect("serialize the response");
    assert_eq!(body["name"], "gnomish", "the record stays at the top level");
    assert_eq!(body["adoption"]["recorded"], 1);
    assert_eq!(
        body["adoption"]["unrecorded"][0]["reason"],
        "no_gitdir_pointer"
    );
}

/// Registry A — what `tm project init` calls — must adopt what registry B
/// adopts (#7588).
///
/// Why: #7357 wired the backfill into `POST /api/v1/projects` and the MCP tool,
/// leaving `POST /projects` registering a path and nothing else. The operator
/// who reached for the singular verb got exit 0, no `worktrees.json`, and
/// concluded the #7357 fix was broken. Red before this fix: the store is empty.
/// Test: this function IS the test.
#[tokio::test]
async fn register_project_op_backfills_pre_existing_worktrees_7588() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("pre-one");
    fx.add_worktree("pre-two");

    let state = isolated_state().await;
    crate::daemon::rpc::registry::projects::register_project_op(&state, fx.repo.clone())
        .await
        .expect("the fixture has an origin remote");

    let rows = adopted(&state);
    let trees: Vec<&str> = rows.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
        trees,
        vec!["pre-one", "pre-two"],
        "tm project init must record the checkout's pre-existing worktrees"
    );
}

/// The two registration surfaces must attribute one checkout to ONE project
/// name (#7588).
///
/// Why: registry A derives a name from the directory and registry B takes the
/// operator's. Recording under both would make every worktree `ClaimedByAnother`
/// for whichever ran second — a correct registration reported as a wall of
/// skips. The store's existing attribution wins.
/// Test: this function IS the test.
#[tokio::test]
async fn register_project_op_adopts_under_the_owning_projects_name_7588() {
    let fx = GitWorktreeFixture::new();
    fx.add_worktree("pre-one");
    let checkout = fx.repo.to_str().expect("utf8 checkout");

    let state = isolated_state().await;
    register_project_registry_op(&state, register_body("gnomish", checkout))
        .await
        .expect("registry B registers");
    crate::daemon::rpc::registry::projects::register_project_op(&state, fx.repo.clone())
        .await
        .expect("the fixture has an origin remote");

    let rows = adopted(&state);
    assert_eq!(rows, vec![("gnomish".to_string(), "pre-one".to_string())]);
}

const WIDGET_URL: &str = "https://github.com/acme/widget";

/// A state holding `widget` decommissioned AND archived, over a trusty-search
/// stand-in whose `widget-idx` is parked from a decommission (#11969).
/// Answers the state, the parked rows and the rig, which must outlive the test.
async fn decommissioned_widget() -> (
    Arc<DaemonState>,
    crate::session_manager::index_restore::tests::Parked,
    crate::session_manager::index_shutdown::tests::Rig,
) {
    use crate::session_manager::index_restore::tests::{Parked, row, stateful_search};
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let state = isolated_state().await;
    let now = chrono::Utc::now();
    state
        .project_registry()
        .await
        .register(Project {
            name: "widget".into(),
            repo_url: WIDGET_URL.into(),
            default_branch: "main".into(),
            stack_hint: None,
            tags: vec![],
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: None,
            commit_email: None,
            worktree: None,
            project_key: Some("acme/widget".into()),
            decommissioned_at: Some(now),
            archived_at: Some(now),
            registered_via: None,
        })
        .await
        .expect("register decommissioned widget");
    let parked: Parked = Arc::default();
    parked
        .lock()
        .expect("parked")
        .push(row("widget-idx", "acme/widget", "decommissioned"));
    let search = rig(stateful_search(&parked), healthy_memory()).await;
    let _ = state
        .session_manager()
        .await
        .index_restore_socket
        .set(search.search_socket());
    (state, parked, search)
}

/// Criteria 5 and 6 for one surface's serialized response: the flags stay
/// set, nothing unparked, and the body carries the start-a-session reason.
async fn assert_register_kept_it_decommissioned(
    state: &Arc<DaemonState>,
    parked: &crate::session_manager::index_restore::tests::Parked,
    search: &crate::session_manager::index_shutdown::tests::Rig,
    body: &serde_json::Value,
) {
    let widget = state
        .project_registry()
        .await
        .get("widget")
        .await
        .expect("widget row");
    assert!(
        widget.is_decommissioned() && widget.is_archived(),
        "a register call reactivated a decommissioned project: {widget:?}"
    );
    assert_eq!(
        parked.lock().expect("parked").len(),
        1,
        "the park was undone"
    );
    assert!(
        !search.methods().iter().any(|m| m.starts_with("search:")),
        "a register call reached trusty-search: {:?}",
        search.methods()
    );
    let reason = body["inactive_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("decommissioned") && reason.contains("start a session"),
        "the response must name how to reactivate the project: {body:#}"
    );
}

/// #11969 criteria 5–6, MCP surface: `project_register` on a decommissioned
/// project keeps both flags, unparks nothing, and returns the reason.
/// Test: this function IS the test. Fails if the MCP body clears a flag,
/// unparks, or answers without `inactive_reason`.
#[tokio::test]
async fn mcp_project_register_keeps_a_decommissioned_project_and_names_the_way_back() {
    let (state, parked, search) = decommissioned_widget().await;
    let body = project_register(
        &state, "widget", WIDGET_URL, None, None, None, None, None, None,
    )
    .await
    .expect("MCP register");
    assert_register_kept_it_decommissioned(&state, &parked, &search, &body).await;
}

/// #11969 criteria 5–6, HTTP/RPC surface: `register_project_registry_op`
/// (`POST /api/v1/projects`, `mpm.projects.registry.register`) on a
/// decommissioned project keeps both flags, unparks nothing, and returns the
/// reason.
/// Test: this function IS the test. Fails if the HTTP body clears a flag,
/// unparks, or answers without `inactive_reason`.
#[tokio::test]
async fn http_project_register_keeps_a_decommissioned_project_and_names_the_way_back() {
    let (state, parked, search) = decommissioned_widget().await;
    let response = register_project_registry_op(&state, register_body("widget", WIDGET_URL))
        .await
        .expect("HTTP register");
    let body = serde_json::to_value(&response).expect("serialize the response");
    assert_register_kept_it_decommissioned(&state, &parked, &search, &body).await;
}

/// #11969: an active project's register response carries no `inactive_reason`
/// key at all, so existing callers see the body they saw before.
/// Test: this function IS the test.
#[tokio::test]
async fn register_of_an_active_project_omits_the_inactive_reason() {
    let state = isolated_state().await;
    let response = register_project_registry_op(&state, register_body("widget", WIDGET_URL))
        .await
        .expect("HTTP register");
    let body = serde_json::to_value(&response).expect("serialize the response");
    assert!(body.get("inactive_reason").is_none(), "{body:#}");
}

// ── #11998: `POST /projects` (`tm project init`) names the way back too ──

/// A git checkout at `<tmp>/widget` whose `origin` is [`WIDGET_URL`], so
/// `POST /projects` derives the name `widget` and accepts the directory.
/// `None` when git is not on this runner.
fn widget_checkout() -> Option<std::path::PathBuf> {
    let repo = tempfile::tempdir().expect("tempdir").keep().join("widget");
    std::fs::create_dir_all(&repo).expect("mkdir widget");
    let git_ok = |args: &[&str]| {
        trusty_common::git::command_in(&repo)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !git_ok(&["init", "-q", "."]) {
        return None;
    }
    assert!(
        git_ok(&["remote", "add", "origin", WIDGET_URL]),
        "add origin"
    );
    Some(repo)
}

/// Drive `POST /projects` through the real daemon router; answer status and
/// decoded body, so a test sees the route's status code, not the op's.
async fn post_projects(
    state: &Arc<DaemonState>,
    path: &std::path::Path,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/projects")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::to_vec(&serde_json::json!({ "path": path })).expect("encode"),
        ))
        .expect("build request");
    let response = crate::daemon::api::router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("the router must answer");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

/// #11998 criteria 1–2: `POST /projects` on a decommissioned and archived
/// project answers `200`, keeps both flags, unparks nothing, and carries an
/// `inactive_reason` naming a session start.
/// Test: this function IS the test. Fails if the route clears a flag,
/// unparks, changes its status, or answers without `inactive_reason`.
#[tokio::test]
async fn post_projects_keeps_a_decommissioned_project_and_names_the_way_back_11998() {
    let Some(repo) = widget_checkout() else {
        return; // no git on this runner
    };
    let (state, parked, search) = decommissioned_widget().await;
    let (status, body) = post_projects(&state, &repo).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body:#}");
    assert_register_kept_it_decommissioned(&state, &parked, &search, &body).await;
}

/// #11998 criterion 2: the key is absent while the project is active, and
/// appears, with the status still `200`, once the same project is archived.
/// Test: this function IS the test. Fails if an active project carries the
/// key, or an archived one answers without it.
#[tokio::test]
async fn post_projects_names_the_reason_only_while_the_project_is_inactive_11998() {
    let Some(repo) = widget_checkout() else {
        return; // no git on this runner
    };
    let state = isolated_state().await;
    let (status, active) = post_projects(&state, &repo).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{active:#}");
    assert_eq!(active["name"], "widget", "{active:#}");
    assert!(active.get("inactive_reason").is_none(), "{active:#}");

    state
        .project_registry()
        .await
        .mark_archived("widget", chrono::Utc::now())
        .await
        .expect("archive widget");
    let (status, archived) = post_projects(&state, &repo).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{archived:#}");
    let reason = archived["inactive_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("widget is archived") && reason.contains("start a session"),
        "{archived:#}"
    );
}

/// Why: #14185 — the caller learns that the project's index was refused, and a
/// clean registration keeps its old shape.
/// Test: this test.
#[tokio::test]
async fn register_response_carries_the_search_index_error_14185() {
    let project: Project = serde_json::from_value(serde_json::json!({
        "name": "demo", "repo_url": "/no/such/dir-14185", "default_branch": "main",
    }))
    .expect("project");
    let mut response = RegisterProjectResponse::new(project, BackfillReport::default());
    let clean = serde_json::to_value(&response).expect("json");
    assert!(clean.get("search_index_error").is_none(), "{clean}");

    response.search_index_error = Some("index_loading".into());
    let body = serde_json::to_value(&response).expect("json");
    let read: crate::client::http_client::projects::RegisteredProject =
        serde_json::from_value(body).expect("the tm client reads it");
    assert_eq!(read.search_index_error.as_deref(), Some("index_loading"));
    let read: crate::client::http_client::projects::RegisteredProject =
        serde_json::from_value(clean).expect("an older daemon's body");
    assert_eq!(read.search_index_error, None);
}

/// Why: #14185 — the registration itself, not only its response type, must
/// carry a refused index to the caller.
/// What: `finish_registration` against a trusty-search stand-in that refuses
/// the index, one that is not running, and one that creates it. #14528: the
/// text names the command, and the repeat builds nothing.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn finish_registration_reports_a_refused_index_14185() {
    use crate::secret_source::test_env::EnvVarGuard;
    let _allow = EnvVarGuard::set(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1");
    let _host = EnvVarGuard::set(crate::core::host_state_gate::ALLOW_HOST_STATE_ENV, "1");
    let checkout = tempfile::tempdir().expect("checkout");
    let project: Project = serde_json::from_value(serde_json::json!({
        "name": "demo", "repo_url": checkout.path(), "default_branch": "main",
        "project_key": "acme/demo",
    }))
    .expect("project");
    let state = isolated_state().await;
    let refusing = crate::uds_mock::spawn(|method, _| {
        let missing = method == trusty_common::search_rpc::METHOD_PROJECT_OPEN;
        Box::pin(async move {
            Err(if missing {
                crate::uds_mock::RpcError::new(-32004, "no index")
                    .with_data(serde_json::json!({ "error": "project_not_indexed" }))
            } else {
                crate::uds_mock::RpcError::new(-32009, "project_root_overlap")
            })
        })
    })
    .await;
    let none = checkout.path().join("none.sock");
    let command = format!("`trusty-search index {}`", checkout.path().display());
    for (socket, want) in [
        (refusing.socket(), "project_root_overlap"),
        (none.as_path(), "has no search index"),
    ] {
        let _socket = EnvVarGuard::set(trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV, socket);
        let done = finish_registration(&state, project.clone(), true).await;
        let error = done.search_index_error.expect("a problem");
        assert!(error.contains(want) && error.contains(&command), "{error}");
    }

    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();
    for new in [true, false] {
        let done = finish_registration(&state, project.clone(), new).await;
        assert_eq!(done.search_index_error, None, "new={new}");
    }
    assert_eq!(search.builds(), 1);
}

/// Why: #11969 — only a session start revives a decommissioned project's
/// index; an open would clear its park.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn a_repeated_registration_of_a_decommissioned_project_sends_nothing_14528() {
    let checkout = tempfile::tempdir().expect("checkout");
    let project: Project = serde_json::from_value(serde_json::json!({
        "name": "demo", "repo_url": checkout.path(), "default_branch": "main",
        "project_key": "acme/demo", "decommissioned_at": "2026-12-01T00:00:00Z",
    }))
    .expect("project");
    let state = isolated_state().await;
    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();
    let done = finish_registration(&state, project, false).await;
    assert_eq!(done.search_index_error, None);
    assert!(done.inactive_reason.is_some(), "the way back is named");
    assert!(search.calls().is_empty(), "{:?}", search.calls());
}

/// Why: #14528 — the route decides what "first" means, on both transports.
/// What: registers one checkout twice; the second call builds nothing.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn both_registration_transports_build_the_first_index_once_14528() {
    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();
    let (http, mcp) = (
        tempfile::tempdir().expect("checkout"),
        tempfile::tempdir().expect("checkout"),
    );
    let state = isolated_state().await;
    for _ in 0..2 {
        let url = http.path().to_str().expect("utf8");
        let done = register_project_registry_op(&state, register_body("one", url))
            .await
            .expect("HTTP register");
        assert_eq!(done.search_index_error, None);
        let url = mcp.path().to_str().expect("utf8");
        let done = project_register(&state, "two", url, None, None, None, None, None, None)
            .await
            .expect("MCP register");
        assert!(done.get("search_index_error").is_none(), "{done}");
    }
    assert_eq!(search.builds(), 2, "one per project: {:?}", search.calls());
}

/// Why: #14528 — a project registered by URL before it is cloned gets no index,
/// and a later session start builds none, so the registration must say so.
/// What: only the first registration speaks, and nothing is sent.
/// Test: this test. On the old code the answer carries no error at all.
#[tokio::test]
#[serial_test::serial]
async fn a_first_registration_with_no_checkout_says_no_index_was_built_14528() {
    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();
    let state = isolated_state().await;
    let url = "https://github.com/acme/never-cloned-14528";

    let first = register_project_registry_op(&state, register_body("never-cloned", url))
        .await
        .expect("the registration succeeds");
    let told = first.search_index_error.expect("the missing index is told");
    assert!(told.contains("no search index was built"), "{told}");
    assert!(told.contains("no local checkout"), "{told}");
    assert!(told.contains("`trusty-search index <path>`"), "{told}");

    let again = register_project_registry_op(&state, register_body("never-cloned", url))
        .await
        .expect("the repeat succeeds");
    assert_eq!(again.search_index_error, None);
    assert!(search.calls().is_empty(), "{:?}", search.calls());
}
