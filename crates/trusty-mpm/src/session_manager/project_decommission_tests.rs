//! Tests for [`SessionManager::decommission_project`] (#10988). Hermetic: a
//! scratch manager over the recording `FakeTmuxDriver` and a scratch registry.

use std::path::PathBuf;
use std::sync::Arc;

use super::super::tests::{FakeTmuxDriver, seed_record};
use super::ProjectDecommissionError;
use crate::project::{Project, ProjectRegistry, ProjectStoreError};
use crate::session_manager::{ManagedSessionId, ManagedSessionState, SessionKind, SessionManager};

const REPO: &str = "https://github.com/acme/widget";

/// A manager and a registry holding project `widget`, each on its own dir.
async fn fixture() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<FakeTmuxDriver>,
    SessionManager,
    ProjectRegistry,
) {
    let dir = crate::test_support::hermetic_temp_dir();
    let reg_dir = crate::test_support::hermetic_temp_dir();
    let fake = FakeTmuxDriver::new();
    let mgr = SessionManager::new(dir.path(), fake.clone())
        .await
        .expect("manager");
    let registry = ProjectRegistry::load(reg_dir.path())
        .await
        .expect("registry");
    registry
        .register(Project {
            name: "widget".into(),
            repo_url: REPO.into(),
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
            decommissioned_at: None,
            archived_at: None,
            registered_via: None,
        })
        .await
        .expect("register");
    (dir, reg_dir, fake, mgr, registry)
}

/// Seed a record bound to `widget` in `state`, of `kind`; return id and workspace.
async fn seed_bound(
    mgr: &SessionManager,
    dir: &tempfile::TempDir,
    state: ManagedSessionState,
    kind: SessionKind,
) -> (ManagedSessionId, PathBuf) {
    let id = ManagedSessionId::new();
    let ws = seed_record(mgr, dir, id, state, false).await;
    let mut record = mgr.get(&id).await.expect("seeded");
    record.repo_url = Some(REPO.into());
    record.kind = kind;
    mgr.store.write().await.upsert(record).await.expect("bind");
    (id, ws)
}

async fn state_of(mgr: &SessionManager, id: &ManagedSessionId) -> ManagedSessionState {
    mgr.get(id).await.expect("record").state
}

/// Criteria 1–2: live sessions stop, a stopped one is left alone, every
/// workspace stays, and the row is stamped and visible in its JSON.
#[tokio::test]
async fn decommission_project_stops_live_sessions_and_keeps_the_workspace() {
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (live, live_ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let (idle, idle_ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Stopped,
        SessionKind::default(),
    )
    .await;

    let report = mgr
        .decommission_project(&registry, "widget")
        .await
        .expect("decommission");

    assert_eq!(report.stopped, vec![live.to_string()]);
    assert_eq!(report.left_as_is, vec![idle.to_string()]);
    assert_eq!(state_of(&mgr, &live).await, ManagedSessionState::Stopped);
    assert!(live_ws.is_dir(), "the live session's workspace was removed");
    assert!(
        idle_ws.is_dir(),
        "the stopped session's workspace was removed"
    );
    let stored = registry.get("widget").await.expect("row kept");
    assert!(stored.is_decommissioned(), "the row was not stamped");
    let json = serde_json::to_value(&stored).expect("serialize");
    assert!(
        json.get("decommissioned_at").is_some_and(|v| !v.is_null()),
        "project_list/project_get must show the state: {json}"
    );
}

/// Criterion 3: an Architect session refuses the verb before any stop.
#[tokio::test]
async fn decommission_project_refuses_an_architect_session() {
    let (dir, _reg, fake, mgr, registry) = fixture().await;
    let (arch, _) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::Architect,
    )
    .await;
    let (work, _) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;

    let err = mgr
        .decommission_project(&registry, "widget")
        .await
        .expect_err("must refuse");

    assert!(
        matches!(&err, ProjectDecommissionError::Protected(why) if why.contains("decommission")),
        "{err}"
    );
    assert_eq!(state_of(&mgr, &arch).await, ManagedSessionState::Active);
    assert_eq!(state_of(&mgr, &work).await, ManagedSessionState::Active);
    assert!(
        fake.kill_calls.lock().unwrap().is_empty(),
        "a pane was killed"
    );
    assert!(
        !registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// Criterion 4: a stop that fails leaves the project active and names the
/// failure; the error is never swallowed into a success.
#[tokio::test]
async fn decommission_project_failed_stop_leaves_the_project_active() {
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (id, ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    // A corrupt Architect sidecar makes the kill floor undeterminable, so the
    // stop aborts with `KillRefused` (see `architect_tests`).
    let sidecars = dir.path().join("architect-launch");
    std::fs::create_dir_all(&sidecars).expect("sidecar dir");
    std::fs::write(sidecars.join("1.architect-session"), "not json").expect("corrupt");

    let err = mgr
        .decommission_project(&registry, "widget")
        .await
        .expect_err("a failed stop must fail the verb");

    match &err {
        ProjectDecommissionError::PartialStop {
            stopped, failed, ..
        } => {
            assert!(stopped.is_empty(), "{err}");
            assert_eq!(failed.len(), 1, "{err}");
            assert_eq!(failed[0].0, id.to_string());
        }
        other => panic!("expected PartialStop, got {other}"),
    }
    assert!(
        !registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned(),
        "a failed stop marked the project decommissioned"
    );
    assert_eq!(state_of(&mgr, &id).await, ManagedSessionState::Active);
    assert!(ws.is_dir());
}

/// #10988: a registry stamp that fails after every stop succeeded names the
/// stopped sessions and leaves the project active.
///
/// Why: the bare `Registry` error lost the stopped list, so a caller could not
/// tell its sessions were already down (code-critic HIGH, fail-open).
/// Test: this function IS the test.
#[cfg(unix)]
#[tokio::test]
async fn decommission_project_stamp_failure_reports_the_stopped_sessions() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, reg, _fake, mgr, registry) = fixture().await;
    let (live, ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    // A read-only registry dir: reads still work, the atomic-rename write fails.
    let perms = std::fs::metadata(reg.path()).expect("meta").permissions();
    std::fs::set_permissions(reg.path(), std::fs::Permissions::from_mode(0o555)).expect("ro");

    let result = mgr.decommission_project(&registry, "widget").await;
    // Restore FIRST so TempDir cleanup works even on assert failure.
    std::fs::set_permissions(reg.path(), perms).expect("restore perms");

    let err = result.expect_err("a failed stamp must fail the verb");
    match &err {
        ProjectDecommissionError::StampFailed { stopped, .. } => {
            assert_eq!(stopped, &vec![live.to_string()], "{err}");
        }
        other => panic!("expected StampFailed, got {other}"),
    }
    assert!(
        err.to_string().contains(&live.to_string()),
        "the message the MCP layer surfaces must name the stopped session: {err}"
    );
    assert!(
        registry
            .get("widget")
            .await
            .expect("row")
            .decommissioned_at
            .is_none(),
        "a failed stamp marked the project decommissioned"
    );
    assert_eq!(state_of(&mgr, &live).await, ManagedSessionState::Stopped);
    assert!(ws.is_dir());
}

/// #10988: ruling D8e — project decommission keeps each session record, and the
/// kept record still resumes.
///
/// Why: "kept" alone would pass for a record that survives as an unresumable
/// tombstone; the ruling says records stay resumable.
/// Test: this function IS the test.
#[tokio::test]
async fn decommission_project_keeps_records_resumable() {
    let (dir, _reg, fake, mgr, registry) = fixture().await;
    let (live, _ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    // #8935/#9101: the record proves its pane, so a resume may act on it.
    *fake.pane_id_override.lock().expect("pane override") = Some("%1".into());
    super::super::tests::bind_pane(&mgr, &live).await;

    mgr.decommission_project(&registry, "widget")
        .await
        .expect("decommission");

    assert_eq!(
        state_of(&mgr, &live).await,
        ManagedSessionState::Stopped,
        "the record must survive project decommission as Stopped, not as a tombstone"
    );
    let resumed = mgr
        .resume(&live)
        .await
        .expect("a session stopped by project decommission must stay resumable");
    assert_eq!(resumed.state, ManagedSessionState::Active);
}

/// #10989 acceptance 3: decommission parks the project's index and unloads its
/// palace through the non-destructive capability, and sends no delete.
/// Test: this function IS the test. Fails if decommission skips the park or
/// the unload, or reaches any delete method.
#[tokio::test]
async fn decommission_project_parks_and_unloads_and_never_deletes() {
    use crate::session_manager::index_shutdown::tests::{healthy_memory, healthy_search, rig};
    use crate::session_manager::index_shutdown::{
        METHOD_PALACE_UNLOAD, METHOD_PARK, ShutdownState,
    };
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (live, ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let rig = rig(healthy_search(), healthy_memory()).await;

    let report = mgr
        .decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect("decommission");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    assert_eq!(
        shutdown.search,
        ShutdownState::Unloaded {
            id: "widget-idx".into()
        }
    );
    assert!(
        matches!(shutdown.palace, ShutdownState::Unloaded { .. }),
        "{shutdown:?}"
    );
    let methods = rig.methods();
    assert!(
        methods.contains(&format!("search:{METHOD_PARK}")),
        "{methods:?}"
    );
    assert!(
        methods.contains(&format!("memory:{METHOD_PALACE_UNLOAD}")),
        "{methods:?}"
    );
    assert!(!methods.iter().any(|m| m.contains("delete")), "{methods:?}");
    assert_eq!(
        rig.params_of(METHOD_PARK).expect("park")["decommission"],
        true
    );
    assert_eq!(report.stopped, vec![live.to_string()]);
    assert!(
        registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned()
    );
    assert!(ws.is_dir(), "the workspace is kept");
}

/// #10989 Fail-Open Check: a refused park fails the verb by name and leaves the
/// project active; the stopped session is reported.
/// Test: this function IS the test. Fails if the `IndexShutdown` arm in
/// `decommission_project_with` is removed (the project would be stamped).
#[tokio::test]
async fn decommission_project_failed_park_leaves_the_project_active() {
    use crate::session_manager::index_shutdown::tests::{busy_search, healthy_memory, rig};
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (live, _ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let rig = rig(busy_search(), healthy_memory()).await;

    let err = mgr
        .decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect_err("a refused park must fail the verb");

    match &err {
        ProjectDecommissionError::IndexShutdown {
            stopped,
            still_loaded,
            ..
        } => {
            assert_eq!(stopped, &vec![live.to_string()], "{err}");
            assert_eq!(still_loaded.len(), 1, "{err}");
            assert!(still_loaded[0].contains("widget-idx"), "{err}");
        }
        other => panic!("expected IndexShutdown, got {other}"),
    }
    assert!(
        !registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// #10989 Fail-Open Check: a refused palace unload fails the verb the same way.
/// Test: this function IS the test.
#[tokio::test]
async fn decommission_project_failed_unload_leaves_the_project_active() {
    use crate::session_manager::index_shutdown::tests::{busy_memory, healthy_search, rig};
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let rig = rig(healthy_search(), busy_memory()).await;

    let err = mgr
        .decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect_err("a refused unload must fail the verb");

    assert!(
        matches!(&err, ProjectDecommissionError::IndexShutdown { still_loaded, .. }
            if still_loaded.len() == 1 && still_loaded[0].starts_with("memory palace")),
        "{err}"
    );
    assert!(
        !registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// An unknown project is the registry's `NotFound`, with nothing stopped.
#[tokio::test]
async fn decommission_project_unknown_name_errors() {
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let err = mgr
        .decommission_project(&registry, "nope")
        .await
        .expect_err("unknown");
    assert!(
        matches!(
            err,
            ProjectDecommissionError::Registry(ProjectStoreError::NotFound(_))
        ),
        "{err}"
    );
}

/// #10989 HIGH finding: a project started again after its decommission gets
/// its index back. Decommission parks it `decommissioned`; the spawn tail
/// (`reactivate_for_session`, then `restore_for_session`) unparks it.
/// Test: this function IS the test. Fails if the spawn tail leaves the
/// decommission park in place.
#[tokio::test]
async fn decommission_then_spawn_unparks_the_index() {
    use crate::session_manager::index_restore::tests::{Parked, stateful_search};
    use crate::session_manager::index_restore::{
        IndexRestore, METHOD_UNPARK, RestoreState, restore_for_session,
    };
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let parked: Parked = Arc::default();
    let rig = rig(stateful_search(&parked), healthy_memory()).await;
    mgr.decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect("decommission");
    assert_eq!(
        parked.lock().expect("parked")[0]["reason"],
        "decommissioned",
        "premise: decommission parked the index"
    );

    let (new, _ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let record = mgr.get(&new).await.expect("new session");
    registry
        .reactivate_for_session(&record)
        .await
        .expect("reactivate");
    let state = restore_for_session(
        &registry,
        &record,
        Ok(IndexRestore::at(Some(rig.search_socket()))),
    )
    .await
    .expect("the restore succeeds");

    assert_eq!(
        state,
        RestoreState::Unparked {
            ids: vec!["widget-idx".into()]
        }
    );
    assert!(
        parked.lock().expect("parked").is_empty(),
        "nothing stays parked"
    );
    assert!(rig.methods().contains(&format!("search:{METHOD_UNPARK}")));
    assert!(
        !registry
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// #10989 Fail-Open Check: an unpark that fails is the spawn's named error —
/// it names the session and the still-parked index, and never reads as live.
/// Test: this function IS the test. Fails if `restore_for_session` maps
/// `RestoreState::Failed` to `Ok`.
#[tokio::test]
async fn a_failed_unpark_fails_the_spawn_by_name() {
    use crate::session_manager::index_restore::tests::row;
    use crate::session_manager::index_restore::{IndexRestore, METHOD_MAP, restore_for_session};
    use crate::session_manager::index_shutdown::tests::{Answer, healthy_memory, rig};
    use crate::uds_mock::RpcError;
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (id, _ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let record = mgr.get(&id).await.expect("session");
    let search: Answer = Arc::new(|m: &str, _: &serde_json::Value| match m {
        METHOD_MAP => Ok(serde_json::json!({
            "parked": [row("widget-idx", "acme/widget", "decommissioned")]
        })),
        _ => Err(RpcError::new(-32603, "project map unwritable")),
    });
    let rig = rig(search, healthy_memory()).await;

    let err = restore_for_session(
        &registry,
        &record,
        Ok(IndexRestore::at(Some(rig.search_socket()))),
    )
    .await
    .expect_err("a failed unpark fails the spawn");

    assert!(err.contains(&id.to_string()), "{err}");
    assert!(err.contains("widget-idx"), "{err}");
    assert!(err.contains("still parked"), "{err}");
}

/// Why: #14185 — with the project map unread, no index is known to be parked,
/// yet the error said one was, with an empty name.
/// Test: this function IS the test.
#[tokio::test]
async fn an_unread_map_claims_no_parked_index_14185() {
    use crate::session_manager::index_restore::tests::unreadable_map;
    use crate::session_manager::index_restore::{IndexRestore, METHOD_MAP, restore_for_session};
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let (dir, _reg, _fake, mgr, registry) = fixture().await;
    let (id, _ws) = seed_bound(
        &mgr,
        &dir,
        ManagedSessionState::Active,
        SessionKind::default(),
    )
    .await;
    let record = mgr.get(&id).await.expect("session");
    let rig = rig(unreadable_map(), healthy_memory()).await;
    let cap = Ok(IndexRestore::at(Some(rig.search_socket())));

    let err = restore_for_session(&registry, &record, cap)
        .await
        .expect_err("an unread map is a failure");

    assert!(err.contains(METHOD_MAP), "{err}");
    assert!(!err.contains("still parked"), "{err}");
    assert!(!err.contains("[]"), "{err}");
}

/// #10989 F2: a project with no session records still has a palace to unload.
/// Its checkout comes from the registry row (`local_checkout_for`), so the
/// decommission succeeds while a healthy trusty-memory runs.
/// Test: this function IS the test. Fails if `shutdown_target` takes the root
/// only from session records (the palace is then unresolved and the verb
/// refuses with `IndexShutdown`).
#[tokio::test]
async fn decommission_project_without_records_unloads_by_its_checkout() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::{healthy_memory, healthy_search, rig};
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let checkout = crate::test_support::hermetic_temp_dir();
    let mut project = registry.get("widget").await.expect("row");
    project.name = "local-proj".into();
    project.repo_url = checkout.path().to_string_lossy().into_owned();
    project.project_key = Some("local:1234".into());
    registry.register(project).await.expect("register");
    let rig = rig(healthy_search(), healthy_memory()).await;

    let report = mgr
        .decommission_project_with(&registry, "local-proj", Ok(rig.capability()))
        .await
        .expect("a project with no records decommissions");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    assert!(
        matches!(shutdown.palace, ShutdownState::Unloaded { .. }),
        "{shutdown:?}"
    );
    assert!(report.stopped.is_empty() && report.left_as_is.is_empty());
}

/// #11551 (critic round): a GitHub project whose clone is gone still names its
/// `owner/repo` palace, which may be loaded; it must be unloaded, never
/// reported NotLoaded.
/// Test: this function IS the test.
#[tokio::test]
async fn decommission_project_with_a_deleted_github_clone_unloads_its_palace() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::{healthy_memory, healthy_search, rig};
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let project = registry.get("widget").await.expect("row");
    assert!(
        crate::project::local_checkout_for(&project).is_none_or(|p| !p.is_dir()),
        "premise: no checkout on disk"
    );
    let rig = rig(healthy_search(), healthy_memory()).await;

    let report = mgr
        .decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect("the palace unloads");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    assert!(
        matches!(shutdown.palace, ShutdownState::Unloaded { .. }),
        "{shutdown:?}"
    );
    assert!(
        rig.params_of("memory.palace_unload").is_some(),
        "the unload was asked"
    );
}

/// Register scratch project `name`: a `local:` key, no remote, and a
/// path-form `repo_url` whose directory is gone. Returns the dir's guard.
async fn register_scratch(registry: &ProjectRegistry, name: &str) -> tempfile::TempDir {
    let gone = crate::test_support::hermetic_temp_dir();
    let mut project = registry.get("widget").await.expect("row");
    project.name = name.into();
    project.repo_url = gone.path().join(name).to_string_lossy().into_owned();
    project.project_key = Some("local:5678".into());
    registry.register(project).await.expect("register");
    gone
}

/// trusty-search's "not found": no index is registered for the scratch path.
fn search_not_found() -> crate::session_manager::index_shutdown::tests::Answer {
    Arc::new(|_, _| Err(crate::uds_mock::RpcError::new(-32004, "no such project")))
}

/// A trusty-memory whose `memory.palace_get` answers `code`; unloads succeed.
fn memory_lookup_fails(code: i64) -> crate::session_manager::index_shutdown::tests::Answer {
    let healthy = crate::session_manager::index_shutdown::tests::healthy_memory();
    Arc::new(move |method, params| match method {
        "memory.palace_get" => Err(crate::uds_mock::RpcError::new(code, "lookup")),
        _ => healthy(method, params),
    })
}

/// #11551 criterion 1: a scratch project with no checkout and no remote
/// still names its palace (the `parent-dir` slug of its recorded path); it
/// exists, so it is unloaded.
/// Test: this function IS the test. Fails if a no-checkout path project
/// derives no palace id (reported NotLoaded, no unload asked).
#[tokio::test]
async fn decommission_scratch_project_without_checkout_unloads_its_palace() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let gone = register_scratch(&registry, "qa-scratch").await;
    let expected = trusty_common::palace_id::parent_dir_slug(&gone.path().join("qa-scratch"));
    let rig = rig(search_not_found(), healthy_memory()).await;

    let report = mgr
        .decommission_project_with(&registry, "qa-scratch", Ok(rig.capability()))
        .await
        .expect("the palace unloads");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    assert_eq!(
        shutdown.palace,
        ShutdownState::Unloaded {
            id: expected.clone().expect("a slug")
        }
    );
    assert_eq!(
        rig.params_of("memory.palace_get").expect("looked up")["palace_id"],
        expected.expect("a slug")
    );
}

/// #11551 criterion 2: no palace exists for the scratch project, so the
/// unload is skipped, the skip is reported, and the decommission completes.
/// Test: this function IS the test. Fails if trusty-memory is never asked
/// whether the palace exists.
#[tokio::test]
async fn decommission_scratch_project_with_no_palace_skips_the_unload() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::rig;
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let _gone = register_scratch(&registry, "gone-proj").await;
    let rig = rig(search_not_found(), memory_lookup_fails(-32004)).await;

    let report = mgr
        .decommission_project_with(&registry, "gone-proj", Ok(rig.capability()))
        .await
        .expect("an absent palace must not refuse the decommission");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    match &shutdown.palace {
        ShutdownState::NotLoaded { reason } => assert!(reason.contains("skipped"), "{reason}"),
        other => panic!("expected a reported skip, got {other:?}"),
    }
    assert!(rig.params_of("memory.palace_get").is_some(), "looked up");
    assert!(rig.params_of("memory.palace_unload").is_none(), "no unload");
    assert!(
        registry
            .get("gone-proj")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// #11551 fail-open check: a palace lookup that errors (not "not found")
/// fails the shutdown loudly and leaves the project active.
/// Test: this function IS the test. Fails if a lookup error reads as absent.
#[tokio::test]
async fn decommission_scratch_project_palace_lookup_error_refuses() {
    use crate::session_manager::index_shutdown::tests::rig;
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let _gone = register_scratch(&registry, "err-proj").await;
    let rig = rig(search_not_found(), memory_lookup_fails(-32603)).await;

    let err = mgr
        .decommission_project_with(&registry, "err-proj", Ok(rig.capability()))
        .await
        .expect_err("a lookup error must refuse");

    assert!(
        matches!(err, ProjectDecommissionError::IndexShutdown { .. }),
        "{err:?}"
    );
    assert!(rig.params_of("memory.palace_unload").is_none(), "no unload");
    assert!(
        !registry
            .get("err-proj")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// #11643 criterion 2: two scratch projects with the same last two path parts
/// under different roots (`<a>/code/app`, `<b>/code/app`) derive the same
/// palace id. Decommissioning one skips the unload, reports the skip naming
/// the other, and still completes.
/// Test: this function IS the test. Fails if the decommission unloads (or
/// looks up) the shared palace id.
#[tokio::test]
async fn decommission_skips_the_unload_when_another_project_shares_the_palace_id() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let (root_a, root_b) = (
        crate::test_support::hermetic_temp_dir(),
        crate::test_support::hermetic_temp_dir(),
    );
    for (name, root) in [("app-a", &root_a), ("app-b", &root_b)] {
        let mut project = registry.get("widget").await.expect("row");
        project.name = name.into();
        let path = root.path().join("code").join("app");
        assert!(!path.exists(), "premise: no checkout on disk");
        project.repo_url = path.to_string_lossy().into_owned();
        project.project_key = Some(format!("local:{name}"));
        registry.register(project).await.expect("register");
    }
    let rig = rig(search_not_found(), healthy_memory()).await;

    let report = mgr
        .decommission_project_with(&registry, "app-a", Ok(rig.capability()))
        .await
        .expect("a skipped unload must not refuse the decommission");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    match &shutdown.palace {
        ShutdownState::Skipped { reason } => {
            assert!(
                reason.contains("app-b") && reason.contains("code-app"),
                "{reason}"
            )
        }
        other => panic!("expected a reported skip, got {other:?}"),
    }
    assert!(rig.params_of("memory.palace_get").is_none(), "no lookup");
    assert!(rig.params_of("memory.palace_unload").is_none(), "no unload");
    assert!(
        registry
            .get("app-a")
            .await
            .expect("row")
            .is_decommissioned()
    );
    assert!(
        !registry
            .get("app-b")
            .await
            .expect("row")
            .is_decommissioned()
    );
}

/// Why: #11977 acceptance 2 — two registered projects whose derived ids
/// differ (`code-app`, `work-app`) but alias to one canonical palace `app`;
/// decommissioning one must leave the shared palace loaded.
/// Test: this test. Fails if decommission sends `memory.palace_unload`.
#[tokio::test]
async fn decommission_skips_the_unload_when_an_alias_joins_two_palaces() {
    use crate::session_manager::index_shutdown::ShutdownState;
    use crate::session_manager::index_shutdown::tests::{aliased_registry, aliasing_memory, rig};
    let (_dir, _reg, _fake, mgr, registry) = fixture().await;
    let (root_a, root_b) = (
        crate::test_support::hermetic_temp_dir(),
        crate::test_support::hermetic_temp_dir(),
    );
    for (name, path) in [
        ("app-a", root_a.path().join("code").join("app")),
        ("app-b", root_b.path().join("work").join("app")),
    ] {
        let mut project = registry.get("widget").await.expect("row");
        project.name = name.into();
        project.repo_url = path.to_string_lossy().into_owned();
        project.project_key = Some(format!("local:{name}"));
        registry.register(project).await.expect("register");
    }
    let palaces = aliased_registry();
    let rig = rig(search_not_found(), aliasing_memory(palaces.path().into())).await;

    let report = mgr
        .decommission_project_with(&registry, "app-a", Ok(rig.capability()))
        .await
        .expect("a skipped unload must not refuse the decommission");

    let shutdown = report.index_shutdown.expect("the shutdown is reported");
    match &shutdown.palace {
        ShutdownState::Skipped { reason } => {
            assert!(
                reason.contains("app-b") && reason.contains("palace app"),
                "{reason}"
            )
        }
        other => panic!("expected a reported skip, got {other:?}"),
    }
    assert!(rig.params_of("memory.palace_unload").is_none(), "no unload");
}
