//! Tests for daemon-side session-checkout registration (#10368).
//!
//! Every test runs a daemon state under its own temp framework root, so the
//! registry it writes is `<temp>/project-registry`, never `~/.trusty-mpm`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;

use super::*;
use crate::daemon::api::{RegisterSession, register_session};
use crate::project::{registered_checkout, registry_data_dir_under};

/// A git checkout at `dir` whose origin is `remote`, canonicalized.
fn checkout(dir: &Path, remote: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir checkout");
    for args in [
        &["init", "-q"][..],
        &["remote", "add", "origin", remote][..],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }
    dir.canonicalize().expect("canonical checkout")
}

/// A `POST /sessions` body that registers (no spawn) a session in `dir`.
fn body_for(dir: &Path) -> RegisterSession {
    RegisterSession {
        project: dir.display().to_string(),
        project_path: Some(dir.to_path_buf()),
        name: None,
        workdir: None,
        tmux_socket: None,
    }
}

/// The regression: a session registered with the daemon in an unregistered
/// checkout writes the `projects.json` row `tm secrets assign` resolves
/// (`registered_checkout`, the `RegistryResolver` lookup). On the pre-fix
/// daemon nothing wrote the row and the lookup answered `NotRegistered`. A
/// second start for the same checkout keeps the file byte-identical.
#[tokio::test]
async fn a_registered_session_registers_its_checkout_as_a_project() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let state = Arc::new(DaemonState::with_root(root.clone()));
    let repo = checkout(&tmp.path().join("widget"), "git@github.com:Acme/Widget.git");

    let Json(first_id) = register_session(State(Arc::clone(&state)), Json(body_for(&repo)))
        .await
        .expect("registration succeeds");
    assert!(
        state.session(first_id.id).is_some(),
        "the session is registered"
    );

    let registry = registry_data_dir_under(&root);
    assert_eq!(
        registered_checkout(&registry, "acme/widget").expect("assign resolves the project"),
        repo
    );
    let first = std::fs::read(registry.join("projects.json")).expect("row written");
    let _second = register_session(State(Arc::clone(&state)), Json(body_for(&repo)))
        .await
        .expect("second registration succeeds");
    assert_eq!(
        std::fs::read(registry.join("projects.json")).expect("still present"),
        first,
        "a second session start must not rewrite or duplicate the row"
    );
}

/// #11217: a session the daemon sees in a linked worktree writes the main
/// checkout's row, which `tm secrets assign` resolves. Pre-fix, the outcome
/// was `LinkedWorktree` and no row existed.
#[tokio::test]
async fn a_linked_worktree_session_registers_the_main_checkout_from_the_daemon_11217() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let state = Arc::new(DaemonState::with_root(root.clone()));
    let main = checkout(&tmp.path().join("widget"), "https://github.com/acme/widget");
    let wt = tmp.path().join("widget-wt");
    for args in [
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
        &["worktree", "add", "-q", "-b", "wt", &wt.to_string_lossy()][..],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&main)
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    let _ = register_session(State(Arc::clone(&state)), Json(body_for(&wt)))
        .await
        .expect("registration succeeds");

    let registry = registry_data_dir_under(&root);
    assert_eq!(
        registered_checkout(&registry, "acme/widget").expect("assign resolves the project"),
        main
    );
}

/// The error arm: a registry that cannot be written leaves the session
/// registered, the call successful, and one warn line naming the cause.
#[tokio::test]
async fn a_failed_registry_write_leaves_the_session_registered_and_warns() {
    use std::os::unix::fs::PermissionsExt as _;
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let state = Arc::new(DaemonState::with_root(root.clone()));
    let repo = checkout(&tmp.path().join("widget"), "https://github.com/acme/widget");
    let registry = registry_data_dir_under(&root);
    std::fs::create_dir_all(&registry).expect("mkdir registry");
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o500))
        .expect("make the registry read-only");
    // Precondition: the write must really fail (a root run ignores the mode).
    assert!(
        std::fs::write(registry.join("probe"), b"x").is_err(),
        "the registry directory is still writable; this test cannot fail the write"
    );

    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let outcome = register_session(State(Arc::clone(&state)), Json(body_for(&repo)))
        .with_subscriber(subscriber)
        .await;
    std::fs::set_permissions(&registry, std::fs::Permissions::from_mode(0o700))
        .expect("restore the registry mode");

    let Json(response) = outcome.expect("a registry failure never fails the session start");
    assert!(
        state.list_sessions().iter().any(|s| s.id == response.id),
        "the session stays registered"
    );
    assert!(
        !registry.join("projects.json").exists(),
        "no row was written"
    );
    let lines = buffer.tail(64);
    assert!(
        lines.iter().any(|l| l.contains("WARN")
            && l.contains("#10368")
            && l.contains("was not registered as a project")),
        "no warn line named the failure: {lines:?}"
    );
}

/// Register an adopted session named `name`, hosted by `origin`, in `repo`.
fn adopt(state: &DaemonState, name: &str, origin: crate::core::session::SessionHost, repo: &Path) {
    use crate::core::session::{ControlModel, Session, SessionId};
    let mut session = Session::new(SessionId::new(), String::new(), ControlModel::Tmux, None);
    session.tmux_name = name.into();
    session.origin = origin;
    session.project_path = Some(repo.to_path_buf());
    state.register_session(session);
}

/// D50: a plain `claude` process the native scan adopted is not a tm session,
/// so its cwd must never become a registered checkout. Fails on d91d05face,
/// which registered every adopted cwd.
#[tokio::test]
async fn a_native_adopted_cwd_writes_no_project_row() {
    use crate::core::session::SessionHost;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let state = DaemonState::with_root(root.clone());
    let repo = checkout(&tmp.path().join("plain"), "https://github.com/acme/plain");
    // A native name is `<cwd-basename>-<pid>`; a `tm-` folder must not pass.
    adopt(&state, "tm-plain-4242", SessionHost::Native, &repo);

    register_adopted_sessions(&state, &["tm-plain-4242".to_string()]).await;

    let registry = registry_data_dir_under(&root);
    assert!(
        !registry.join("projects.json").exists(),
        "a native-adopted cwd wrote a project row"
    );
}

/// A tmux session tm launched (`tm-`/`tmpm-` name) registers its checkout when
/// a scan adopts it; an external tmux session running `claude` does not.
/// Fails on d91d05face, which registered the external session too.
#[tokio::test]
async fn only_a_tm_launched_tmux_session_registers_when_adopted() {
    use crate::core::session::SessionHost;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let state = DaemonState::with_root(root.clone());
    let ours = checkout(&tmp.path().join("gadget"), "https://github.com/acme/gadget");
    let theirs = checkout(&tmp.path().join("other"), "https://github.com/acme/other");
    adopt(&state, "tm-gadget", SessionHost::Tmux, &ours);
    adopt(&state, "work", SessionHost::Tmux, &theirs);

    register_adopted_sessions(&state, &["tm-gadget".to_string(), "work".to_string()]).await;

    let registry = registry_data_dir_under(&root);
    assert_eq!(
        registered_checkout(&registry, "acme/gadget").expect("the tm session's project resolves"),
        ours
    );
    assert!(
        matches!(
            registered_checkout(&registry, "acme/other"),
            Err(crate::project::CheckoutLookupError::NotRegistered(_))
        ),
        "an external tmux session's cwd was registered"
    );
}

/// Why: #14528 — a session start is load-only for a project tm knows; the row
/// it writes itself is a registration, and that one builds the first index.
/// What: the first start of an unregistered checkout queues one build, the
/// second sends nothing, and a registered project with no index gets nothing.
/// Test: this test. On the old code the first start sends nothing.
#[tokio::test]
#[serial_test::serial]
async fn only_the_session_start_that_registers_a_project_builds_its_index_14528() {
    use crate::daemon::search_project_ensure::search_project_ensure_tests::FakeSearch;

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let repo = checkout(&tmp.path().join("widget"), "https://github.com/acme/widget");
    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();

    register_seen_session_project(&root, &repo)
        .await
        .expect("registered");
    search.until_calls(2).await;
    let path = repo.display().to_string();
    let first: Vec<(String, String)> = vec![
        ("search.project.open".into(), path.clone()),
        ("search.project.ensure".into(), path),
    ];
    assert_eq!(search.calls(), first);
    assert_eq!(search.builds(), 1);

    register_seen_session_project(&root, &repo)
        .await
        .expect("known");
    // The project stays registered; its index is gone.
    let empty = FakeSearch::start(&[]).await;
    let _there = empty.point_here();
    register_seen_session_project(&root, &repo)
        .await
        .expect("known");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(search.calls(), first, "a known project sends nothing");
    assert!(empty.calls().is_empty(), "a missing index is not built");
}
