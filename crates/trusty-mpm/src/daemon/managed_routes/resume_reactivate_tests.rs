//! An operator resume reactivates the decommissioned project its session binds
//! to (#11983), by the rule `spawn_managed` uses.
//!
//! Why: `resume_managed` unparked the index but left `decommissioned_at` and
//! `archived_at` set, so a running session's project still read decommissioned.
//! What: decommissions a project against a stateful trusty-search stand-in,
//! drives the real `resume_managed` over a driver that accepts the launch line,
//! and asserts on the registry record, the park, and the route's result. Each
//! test plants a fake `claude` first on `PATH` and runs `#[serial]`: the route
//! resolves the binary before the launch line (#7862).
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use trusty_common::search_rpc::METHOD_PROJECT_OPEN as METHOD_OPEN;

use crate::daemon::state::DaemonState;
use crate::project::Project;
use crate::session_manager::index_restore::METHOD_MAP;
use crate::session_manager::index_restore::tests::{
    Parked, open_still_loading, stateful_search, unreadable_map,
};
use crate::session_manager::index_shutdown::tests::{Rig, healthy_memory, rig};
use crate::session_manager::{
    ManagedError, ManagedSessionId, ManagedSessionState, ManagedTmuxDriver, SessionRecord,
};

use super::resume_error::ResumeManagedError;

const REPO: &str = "https://github.com/acme/widget";

/// A driver whose panes name their sessions. With `refuse_launch` unset it
/// accepts every line, so the route runs to its end; it lists no sessions, so
/// the post-send launch check reads "unverifiable" and changes nothing. With
/// `refuse_launch` set it refuses the launch line (`--launch-spec`), so
/// `spawn_resume` fails after the resume began.
struct LaunchDriver {
    refuse_launch: bool,
}

impl ManagedTmuxDriver for LaunchDriver {
    fn create_session(&self, _name: &str, _workdir: &str) -> Result<(), ManagedError> {
        Ok(())
    }

    fn kill_session(&self, _name: &str) -> Result<(), ManagedError> {
        Ok(())
    }

    fn send_line(&self, _name: &str, text: &str) -> Result<(), ManagedError> {
        if self.refuse_launch && text.contains(" --launch-spec ") {
            return Err(ManagedError::TmuxUnavailable("launch refused".into()));
        }
        Ok(())
    }

    fn capture(&self, _name: &str, _lines: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }

    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(Vec::new())
    }

    fn get_pane_id(&self, name: &str) -> Option<String> {
        Some(crate::test_support::self_describing_pane(name))
    }

    fn pane_identity(
        &self,
        pane_id: &str,
    ) -> Result<crate::session_manager::pane_identity::PaneIdentity, ManagedError> {
        Ok(crate::test_support::self_describing_identity(pane_id))
    }
}

/// A live (never decommissioned) project record named `name` for `repo_url`.
fn project(name: &str, repo_url: &str, key: &str) -> Project {
    Project {
        name: name.into(),
        repo_url: repo_url.into(),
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
        project_key: Some(key.into()),
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    }
}

/// A daemon with project `widget` registered and one `Active` session bound
/// to it, over a [`LaunchDriver`] that accepts the launch line.
async fn bound_session(dir: &std::path::Path) -> (Arc<DaemonState>, ManagedSessionId) {
    bound_session_over(dir, false).await
}

/// [`bound_session`] over a [`LaunchDriver`] with `refuse_launch` as given.
async fn bound_session_over(
    dir: &std::path::Path,
    refuse_launch: bool,
) -> (Arc<DaemonState>, ManagedSessionId) {
    let state = Arc::new(
        DaemonState::with_root_isolated_managed_and_driver(
            dir.join("framework"),
            Arc::new(LaunchDriver { refuse_launch }),
        )
        .await,
    );
    let mgr = state.session_manager().await;
    state
        .project_registry()
        .await
        .register(project("widget", REPO, "acme/widget"))
        .await
        .expect("register");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("workspace dir");
    let record = mgr
        .create(
            "reactivate-on-resume".into(),
            Some(ws.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    let id = record.id;
    mgr.set_workspace(&id, ws, ManagedSessionState::Active)
        .await
        .expect("set Active");
    let mut record = mgr.get(&id).await.expect("record");
    record.repo_url = Some(REPO.into());
    mgr.store.write().await.upsert(record).await.expect("bind");
    (state, id)
}

/// Decommission and archive `widget` against a stateful search that parks
/// into `parked`, then point the restore at that search. Returns the rig,
/// which must outlive the resume.
async fn decommission(state: &Arc<DaemonState>, id: &ManagedSessionId, parked: &Parked) -> Rig {
    let mgr = state.session_manager().await;
    let registry = state.project_registry().await;
    let rig = rig(stateful_search(parked), healthy_memory()).await;
    mgr.decommission_project_with(&registry, "widget", Ok(rig.capability()))
        .await
        .expect("decommission");
    registry
        .mark_archived("widget", Utc::now())
        .await
        .expect("archive");
    let _ = mgr.index_restore_socket.set(rig.search_socket());
    let widget = registry.get("widget").await.expect("row");
    assert!(
        widget.is_decommissioned() && widget.is_archived(),
        "premise"
    );
    assert_eq!(
        mgr.get(id).await.expect("record").state,
        ManagedSessionState::Stopped,
        "premise: decommission stopped the session"
    );
    rig
}

/// Run the real operator resume route inside a budget.
async fn resume(
    state: &Arc<DaemonState>,
    id: &ManagedSessionId,
) -> Result<SessionRecord, ResumeManagedError> {
    tokio::time::timeout(
        Duration::from_secs(60),
        super::lifecycle::resume_managed(state, id),
    )
    .await
    .expect("resume_managed must finish inside the budget")
}

/// #11983 criteria 1 and 2: an operator resume clears `decommissioned_at` and
/// `archived_at` on the bound project and still unparks its index.
/// Test: this function IS the test. Fails if `resume_managed` does not run
/// `ProjectRegistry::reactivate_for_session`, or stops unparking.
#[cfg(unix)]
#[serial_test::serial]
#[tokio::test]
async fn an_operator_resume_reactivates_the_bound_decommissioned_project() {
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let rig = decommission(&state, &id, &parked).await;

    let got = resume(&state, &id).await;

    assert!(got.is_ok(), "the resume must succeed: {got:?}");
    let widget = state
        .project_registry()
        .await
        .get("widget")
        .await
        .expect("row");
    assert!(
        !widget.is_decommissioned(),
        "the resumed session's project still reads decommissioned"
    );
    assert!(
        !widget.is_archived(),
        "the resumed session's project still reads archived"
    );
    assert!(
        parked.lock().expect("parked").is_empty(),
        "the resume left the decommission park in place: {:?}",
        rig.methods()
    );
    assert!(rig.methods().contains(&format!("search:{METHOD_OPEN}")));
}

/// #11983 criterion 1: a decommissioned project the resumed session does not
/// bind to stays decommissioned.
/// Test: this function IS the test. Fails if the resume reactivates projects
/// other than the one `resolve_session_project` binds the record to.
#[cfg(unix)]
#[serial_test::serial]
#[tokio::test]
async fn an_operator_resume_leaves_an_unbound_decommissioned_project_decommissioned() {
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _rig = decommission(&state, &id, &parked).await;
    let registry = state.project_registry().await;
    registry
        .register(project(
            "gadget",
            "https://github.com/acme/gadget",
            "acme/gadget",
        ))
        .await
        .expect("register gadget");
    registry
        .mark_decommissioned("gadget", Utc::now())
        .await
        .expect("decommission gadget");

    let got = resume(&state, &id).await;

    assert!(got.is_ok(), "the resume must succeed: {got:?}");
    assert!(
        registry
            .get("gadget")
            .await
            .expect("row")
            .is_decommissioned(),
        "a resume reactivated a project its session does not bind to"
    );
}

/// #11983 criterion 3, Fail-Open Check: a reactivation that fails on operator
/// resume is the route's error, and the project record does not advance.
/// Test: this function IS the test. Fails if `resume_managed` drops the
/// reactivation failure, reports another error in its place, or answers `Ok`.
#[cfg(unix)]
#[serial_test::serial]
#[tokio::test]
async fn a_failed_reactivation_on_operator_resume_is_the_route_error() {
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session(dir.path()).await;
    let parked: Parked = Arc::default();
    let _rig = decommission(&state, &id, &parked).await;
    let file = crate::project::registry_data_dir_under(&dir.path().join("framework"))
        .join("projects.json");
    let saved = std::fs::read(&file).expect("read the registry");
    std::fs::write(&file, "{ not json").expect("corrupt the registry");

    let got = resume(&state, &id).await;

    let err = got.expect_err("a failed reactivation must fail the resume");
    let msg = err.to_string();
    assert!(
        msg.contains("could not be reactivated"),
        "the route error must be the reactivation failure: {msg}"
    );
    assert!(
        matches!(err, ResumeManagedError::Other(_)),
        "a reactivation failure is an internal route error: {err:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("re-read"),
        "{ not json",
        "nothing may rewrite the registry after a failed reactivation"
    );
    std::fs::write(&file, saved).expect("restore the registry");
    assert!(
        state
            .project_registry()
            .await
            .get("widget")
            .await
            .expect("row")
            .is_decommissioned(),
        "a failed reactivation must leave the record decommissioned"
    );
}

/// #11983 Fail-Open Check: a launch that fails after the resume began leaves
/// the project decommissioned, and the route error is the launch's own.
/// Test: this function IS the test. Fails if `resume_managed` reactivates the
/// project before the launch gates pass.
#[cfg(unix)]
#[serial_test::serial]
#[tokio::test]
async fn a_failed_launch_on_operator_resume_leaves_the_project_decommissioned() {
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    let dir = tempfile::tempdir().expect("tempdir");
    let (state, id) = bound_session_over(dir.path(), true).await;
    let parked: Parked = Arc::default();
    let _rig = decommission(&state, &id, &parked).await;

    let got = resume(&state, &id).await;

    let msg = got
        .expect_err("the refused launch line must fail the resume")
        .to_string();
    // A missing `claude` binary also reads "resume spawn failed", so pin the
    // driver's own refusal.
    assert!(
        msg.contains("resume spawn failed") && msg.contains("launch refused"),
        "the route error must be the refused launch line: {msg}"
    );
    let widget = state
        .project_registry()
        .await
        .get("widget")
        .await
        .expect("row");
    assert!(
        widget.is_decommissioned() && widget.is_archived(),
        "a failed launch reactivated the project"
    );
}

/// Why: #14528 rule 1 — an index that still loads, or a project map that cannot
/// be read, must not fail or abort a resume; #14185 — it must be reported.
/// What: the runtime is launched, the project reactivated and the warning kept.
/// Test: this function IS the test. On the old code both arms answer an error.
#[cfg(unix)]
#[serial_test::serial]
#[tokio::test]
async fn a_resume_goes_on_whatever_the_index_state_and_reports_it_14528() {
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    for (want, search) in [
        ("widget-idx", open_still_loading()),
        (METHOD_MAP, unreadable_map()),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, id) = bound_session(dir.path()).await;
        let mgr = state.session_manager().await;
        mgr.stop(&id).await.expect("stop");
        let registry = state.project_registry().await;
        registry
            .mark_decommissioned("widget", Utc::now())
            .await
            .expect("decommission");
        let search = rig(search, healthy_memory()).await;
        let _ = mgr.index_restore_socket.set(search.search_socket());

        if let Err(e) = resume(&state, &id).await {
            panic!("{want}: the resume must go on: {e}");
        }

        let now = mgr.get(&id).await.expect("record").state;
        assert_eq!(now, ManagedSessionState::Active, "{want}");
        let widget = registry.get("widget").await.expect("row");
        assert!(!widget.is_decommissioned(), "{want}: no launch");
        let told = mgr.index_warning(&id).unwrap_or_default();
        assert!(told.contains(want), "{want}: {told}");
    }
}
