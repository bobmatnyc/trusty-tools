//! Unit tests for [`super::ProjectRegistry`].
//!
//! Why: extracted from `registry.rs`'s inline `#[cfg(test)] mod tests` —
//! the #3822 `register_from_session` regression coverage pushed that file
//! over the 500-SLOC production cap (the whole file, prod + inline tests,
//! counts against the production cap since its basename doesn't match the
//! test-file naming convention). Following this crate's established
//! colocated-test-file pattern (e.g. `daemon/tmux.rs` + `daemon/tmux_tests.rs`,
//! `session_manager/manager.rs` + `session_manager/tests.rs`). Pure code
//! motion for the pre-existing tests — no behavior/assertion change.
//! What: register/get/list/update_with coverage, config seeding,
//! session-history auto-registration (`auto_register_from_sessions`), and
//! the #3822 spawn-time `register_from_session` create→list round-trip.
//! Test: this file IS the test module; run with `cargo test -p trusty-mpm`.

use super::*;
use crate::session_manager::record::{ManagedSessionId, ManagedSessionState, SessionRecord};
use chrono::Utc;
use std::path::PathBuf;
use tempfile::TempDir;

fn make_session_with_repo(repo_url: &str, branch: Option<&str>) -> SessionRecord {
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-test".into(),
        cwd: PathBuf::from("/tmp"),
        task: "test".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: Some(repo_url.to_string()),
        branch: branch.map(String::from),
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
    }
}

fn make_session_no_repo() -> SessionRecord {
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: "tmpm-no-repo".into(),
        cwd: PathBuf::from("/tmp"),
        task: "no repo".into(),
        state: ManagedSessionState::Active,
        created_at: Utc::now(),
        last_activity_at: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        pending_decision: None,
        proposed_default: None,
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        correlation: Default::default(),
        runtime: Default::default(),
        ephemeral: false,
        workspace_owned: false,
        source_id: None,
        conversation: Default::default(),
        claude_session_id: None,
        scrollback_path: None,
        last_cwd: None,
        deliverable_id: None,
        pane_id: None,
        tmux_server: None,
        tmux_socket: None,
        injection_status: Default::default(),
        worktree_owner: None,
        terminal_at: None,
        stop_cause: None,
        kind: Default::default(),
        claude_sandbox: false,
    }
}

#[tokio::test]
async fn registry_register_idempotent() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    let p = Project {
        name: "alpha".into(),
        repo_url: "https://github.com/o/alpha".into(),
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
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    };
    registry.register(p.clone()).await.expect("register once");
    registry
        .register(p)
        .await
        .expect("register again (idempotent)");

    let all = registry.list().await.expect("list");
    assert_eq!(all.len(), 1, "idempotent registration must not duplicate");
}

#[tokio::test]
async fn registry_get() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    let p = Project {
        name: "beta".into(),
        repo_url: "https://github.com/o/beta".into(),
        default_branch: "develop".into(),
        stack_hint: Some("rust".into()),
        tags: vec!["backend".into()],
        description: Some("desc".into()),
        gh_user: Some("bob-work".into()),
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        worktree: None,
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    };
    registry.register(p.clone()).await.expect("register");

    let got = registry.get("beta").await.expect("get");
    assert_eq!(got.name, "beta");
    assert_eq!(got.default_branch, "develop");
    assert_eq!(got.stack_hint.as_deref(), Some("rust"));
    assert_eq!(got.gh_user.as_deref(), Some("bob-work"));

    let err = registry.get("nonexistent").await;
    assert!(matches!(err, Err(ProjectStoreError::NotFound(_))));
}

fn make_project(name: &str) -> Project {
    Project {
        name: name.into(),
        repo_url: format!("https://github.com/o/{name}"),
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
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    }
}

/// `update_with` propagates `NotFound` for an unregistered project and
/// never calls the mutation closure (there is nothing to mutate).
#[tokio::test]
async fn update_with_unknown_project_errors() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    let err = registry
        .update_with("nope", |p| p)
        .await
        .expect_err("unknown project must error");
    assert!(matches!(err, ProjectStoreError::NotFound(_)));
}

/// Reproduces, using the still-available low-level primitives (`get` +
/// `register`), the EXACT pre-fix PATCH hazard the #2481 review flagged as
/// a HIGH: a `get` under one lock followed LATER by a separate `register`
/// under a second lock leaves a window in which another task's own
/// get-then-register sequence can run to completion entirely — both tasks
/// build their full replacement record from the SAME stale snapshot, so
/// whichever `register` lands last silently discards the other's
/// already-"successful" field edit. This is the exact two-call shape the
/// OLD `patch_project_registry_route` used (fetch under one lock, mutate a
/// clone, then persist under a later, separate lock) — the shape
/// `update_with` replaces. A `tokio::sync::Notify` gate forces the
/// deterministic interleave (B's whole get-mutate-register sequence
/// completes while A is parked between its OWN get and its OWN register),
/// so the outcome never depends on scheduler luck.
/// Test: this IS the test (the #2481 HIGH regression guard, negative case).
#[tokio::test]
async fn get_then_register_pattern_reproduces_lost_update_pre_fix() {
    let dir = TempDir::new().expect("tempdir");
    let registry = Arc::new(ProjectRegistry::load(dir.path()).await.expect("load"));
    registry
        .register(make_project("widget"))
        .await
        .expect("seed");

    // Gate: task A fetches, then PARKS here — simulating the exact window
    // the two-lock pattern leaves open between its `get` and its
    // `register` — until B has fetched, mutated, AND registered its own
    // (different field) edit.
    let gate = Arc::new(tokio::sync::Notify::new());

    let reg_a = Arc::clone(&registry);
    let gate_a = Arc::clone(&gate);
    let a = tokio::spawn(async move {
        // Lock #1 (fetch), released as soon as `get` returns — exactly the
        // OLD handler's read.
        let mut current = reg_a.get("widget").await.unwrap();
        // Park until B's own get-mutate-register has fully landed.
        gate_a.notified().await;
        current.description = Some("set by A".into());
        // Lock #2 (register) — a SEPARATE, later acquisition than lock #1.
        reg_a.register(current).await.unwrap();
    });

    let reg_b = Arc::clone(&registry);
    let gate_b = Arc::clone(&gate);
    let b = tokio::spawn(async move {
        let mut current = reg_b.get("widget").await.unwrap();
        current.stack_hint = Some("rust".into());
        reg_b.register(current).await.unwrap();
        // B's committed write has landed — release A to clobber it.
        gate_b.notify_one();
    });

    b.await.unwrap();
    a.await.unwrap();

    // The bug: B's committed `stack_hint` edit is silently discarded — A's
    // later `register` persists a full record built from a snapshot taken
    // BEFORE B's write, so A's own field lands but B's is gone, with no
    // error ever surfaced to B's caller (B's own call returned Ok).
    let final_state = registry.get("widget").await.unwrap();
    assert_eq!(final_state.description.as_deref(), Some("set by A"));
    assert_eq!(
        final_state.stack_hint, None,
        "demonstrates the pre-fix hazard: B's committed stack_hint edit is \
         lost — silently clobbered by A's later register() against a \
         stale snapshot, even though B's own call reported success"
    );
}

/// Proves the fix: racing two `update_with` calls that edit DIFFERENT
/// fields of the SAME project can never lose either edit — both are
/// present in the final persisted record, regardless of which task's
/// write lands first. Pre-fix (the two-lock pattern exercised by
/// `get_then_register_pattern_reproduces_lost_update_pre_fix` above), this
/// same race would silently drop whichever edit lost the race.
/// Test: this IS the test (the #2481 HIGH regression guard, positive case).
#[tokio::test]
async fn update_with_serializes_concurrent_field_edits() {
    let dir = TempDir::new().expect("tempdir");
    let registry = Arc::new(ProjectRegistry::load(dir.path()).await.expect("load"));
    registry
        .register(make_project("widget"))
        .await
        .expect("seed");

    let reg_a = Arc::clone(&registry);
    let a = tokio::spawn(async move {
        reg_a
            .update_with("widget", |mut p| {
                p.description = Some("set by A".into());
                p
            })
            .await
    });

    let reg_b = Arc::clone(&registry);
    let b = tokio::spawn(async move {
        reg_b
            .update_with("widget", |mut p| {
                p.stack_hint = Some("rust".into());
                p
            })
            .await
    });

    a.await.unwrap().expect("A's update must succeed");
    b.await.unwrap().expect("B's update must succeed");

    // Both concurrent field edits must be present — neither was lost,
    // regardless of which task's write landed first.
    let final_state = registry.get("widget").await.unwrap();
    assert_eq!(final_state.description.as_deref(), Some("set by A"));
    assert_eq!(final_state.stack_hint.as_deref(), Some("rust"));
}

#[tokio::test]
async fn registry_list() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    for name in ["gamma", "delta", "epsilon"] {
        let p = Project {
            name: name.into(),
            repo_url: format!("https://github.com/o/{name}"),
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
            project_key: None,
            decommissioned_at: None,
            archived_at: None,
            registered_via: None,
        };
        registry.register(p).await.expect("register");
    }

    let all = registry.list().await.expect("list");
    assert_eq!(all.len(), 3);
}

#[tokio::test]
async fn registry_seed_from_config() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    let config_entries = vec![
        ProjectConfig {
            name: "from-config-a".into(),
            repo_url: "https://github.com/o/from-config-a".into(),
            default_branch: Some("main".into()),
            stack_hint: Some("python".into()),
            tags: Some(vec!["ml".into()]),
            description: Some("ml project".into()),
            gh_user: Some("bobmatnyc".into()),
            gh_account: Some("bobmatnyc".into()),
            github: Some(crate::core::trusty_tools_config::GithubConfig {
                config_dir: Some("/home/bob/.config/gh-ml".into()),
                token_env: None,
                account: None,
                host: None,
            }),
            commit_name: Some("ML Bot".into()),
            commit_email: Some("ml-bot@example.com".into()),
            untracked_sync: None,
            worktree: None,
        },
        ProjectConfig {
            name: "from-config-b".into(),
            repo_url: "https://github.com/o/from-config-b".into(),
            default_branch: None,
            stack_hint: None,
            tags: None,
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: None,
            commit_email: None,
            untracked_sync: None,
            worktree: None,
        },
    ];

    registry.seed_from_config(&config_entries).await;

    let all = registry.list().await.expect("list after seed");
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"from-config-a"), "{names:?}");
    assert!(names.contains(&"from-config-b"), "{names:?}");

    let a = registry.get("from-config-a").await.expect("get a");
    assert_eq!(a.stack_hint.as_deref(), Some("python"));
    assert_eq!(a.default_branch, "main");
    assert_eq!(a.gh_user.as_deref(), Some("bobmatnyc"));
    assert_eq!(a.gh_account.as_deref(), Some("bobmatnyc"));
    // #2184: the github/commit-identity binding must be mirrored onto the
    // registry record verbatim.
    assert_eq!(
        a.github.as_ref().and_then(|g| g.config_dir.as_deref()),
        Some(std::path::Path::new("/home/bob/.config/gh-ml"))
    );
    assert_eq!(a.commit_name.as_deref(), Some("ML Bot"));
    assert_eq!(a.commit_email.as_deref(), Some("ml-bot@example.com"));

    // Entry without default_branch must fall back to "main"; gh_user and
    // the #2184 github/commit-identity fields stay unset (no regression
    // for configs that predate #2081/#2184).
    let b = registry.get("from-config-b").await.expect("get b");
    assert_eq!(b.default_branch, "main");
    assert_eq!(b.gh_user, None);
    assert_eq!(b.gh_account, None);
    assert_eq!(b.github, None);
    assert_eq!(b.commit_name, None);
    assert_eq!(b.commit_email, None);
}

#[tokio::test]
async fn registry_auto_register_from_sessions() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    let sessions = vec![
        make_session_with_repo("https://github.com/owner/trusty-tools.git", Some("main")),
        make_session_with_repo("https://github.com/owner/another-repo", None),
        make_session_no_repo(), // must be silently skipped
    ];
    registry.auto_register_from_sessions(&sessions).await;

    let all = registry.list().await.expect("list after auto-register");
    let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"trusty-tools"), "{names:?}");
    assert!(names.contains(&"another-repo"), "{names:?}");
    assert_eq!(all.len(), 2, "no-repo session must be skipped");

    let p = registry
        .get("trusty-tools")
        .await
        .expect("get trusty-tools");
    assert_eq!(p.default_branch, "main");
    assert_eq!(p.repo_url, "https://github.com/owner/trusty-tools.git");

    let p2 = registry
        .get("another-repo")
        .await
        .expect("get another-repo");
    assert_eq!(p2.default_branch, "main", "no branch falls back to main");
}

// ── #3822: spawn-time `register_from_session` (create→list round-trip) ──

/// The core #3822 regression: a session created AFTER the registry's
/// one-shot `auto_register_from_sessions` boot pass has already run
/// (simulated here by simply never calling it) must still become
/// visible to `list()` once `register_from_session` is called — the
/// explicit spawn-time counterpart the lifecycle spawn paths now call.
#[tokio::test]
async fn registry_register_from_session_registers_new_project() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    // Registry starts empty — as it would for a daemon whose boot
    // auto-register pass saw zero sessions (the #3822 repro: `tm start`
    // touches the registry before any session exists).
    assert!(registry.list().await.expect("list").is_empty());

    let session =
        make_session_with_repo("https://github.com/octocat/Hello-World.git", Some("master"));
    // #14528: the new name is answered once, so its first index is built once.
    let new = registry.register_from_session(&session).await;
    assert_eq!(new.as_deref(), Some("Hello-World"));
    assert_eq!(registry.register_from_session(&session).await, None);

    let all = registry
        .list()
        .await
        .expect("list after register_from_session");
    assert_eq!(
        all.len(),
        1,
        "the session's project must be visible immediately after create — no dependency \
         on which caller happened to touch the registry first"
    );
    let p = registry.get("Hello-World").await.expect("get Hello-World");
    assert_eq!(p.repo_url, "https://github.com/octocat/Hello-World.git");
    assert_eq!(p.default_branch, "master");
}

/// A session with no `repo_url` (e.g. a bare local-path spawn with no
/// parseable remote) must be a silent no-op — never an error, never a
/// spurious registration.
#[tokio::test]
async fn registry_register_from_session_skips_when_repo_url_missing() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    registry
        .register_from_session(&make_session_no_repo())
        .await;

    assert!(
        registry.list().await.expect("list").is_empty(),
        "a repo_url-less session must never produce a project entry"
    );
}

/// `register_from_session` must never clobber an existing entry —
/// mirrors `auto_register_from_sessions`'s own "skip if already
/// registered" guarantee, so a manually-configured project's fields
/// (stack_hint, tags, gh identity, …) survive a later session spawn for
/// the same repo.
#[tokio::test]
async fn registry_register_from_session_does_not_overwrite_existing() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    let manual = Project {
        name: "Hello-World".into(),
        repo_url: "https://github.com/octocat/Hello-World.git".into(),
        default_branch: "main".into(),
        stack_hint: Some("rust".into()),
        tags: vec!["manual".into()],
        description: Some("hand-configured".into()),
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        worktree: None,
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    };
    registry
        .register(manual.clone())
        .await
        .expect("manual register");

    let session =
        make_session_with_repo("https://github.com/octocat/Hello-World.git", Some("master"));
    registry.register_from_session(&session).await;

    let all = registry.list().await.expect("list");
    assert_eq!(all.len(), 1, "must not duplicate");
    let p = registry.get("Hello-World").await.expect("get");
    assert_eq!(
        p.stack_hint,
        Some("rust".into()),
        "the manually-configured entry's fields must survive untouched"
    );
    assert_eq!(
        p.default_branch, "main",
        "must not be overwritten by the session's branch"
    );
}

#[tokio::test]
async fn registry_auto_register_skips_already_registered() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");

    // Pre-register with explicit description.
    let existing = Project {
        name: "trusty-tools".into(),
        repo_url: "https://github.com/owner/trusty-tools".into(),
        default_branch: "develop".into(),
        stack_hint: Some("rust".into()),
        tags: vec![],
        description: Some("manually registered".into()),
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        worktree: None,
        project_key: None,
        decommissioned_at: None,
        archived_at: None,
        registered_via: None,
    };
    registry.register(existing).await.expect("pre-register");

    // Auto-register with a different URL for the same name — must not overwrite.
    let sessions = vec![make_session_with_repo(
        "https://github.com/owner/trusty-tools.git",
        Some("feature"),
    )];
    registry.auto_register_from_sessions(&sessions).await;

    let p = registry.get("trusty-tools").await.expect("get");
    assert_eq!(
        p.description.as_deref(),
        Some("manually registered"),
        "auto-register must not overwrite existing entry"
    );
    assert_eq!(p.default_branch, "develop");
}

/// #9124 delta critic: the arm that cannot name a project logged the raw
/// `repo_url`, so `https://u:<token>@host/` put the token in the daemon log.
/// What: one session whose URL names no project (the `warn!` arm) and one that
/// registers (the `info!` arm), both carrying a synthetic token; every captured
/// line must omit it, and each arm must have logged, so the check is not
/// vacuous.
/// Test: this test.
#[tokio::test]
async fn implicit_registration_never_logs_a_credentialed_url() {
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    const TOKEN: &str = "ghp_9124RegistrySyntheticToken0000";
    crate::test_support::enable_event_capture();
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    let sessions = [
        make_session_with_repo(&format!("https://u:{TOKEN}@host/"), None),
        make_session_with_repo(
            &format!("https://octo:{TOKEN}@github.com/acme/widget.git"),
            None,
        ),
    ];

    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    registry
        .auto_register_from_sessions(&sessions)
        .with_subscriber(subscriber)
        .await;

    let lines = buffer.tail(64);
    assert!(
        lines.iter().all(|l| !l.contains(TOKEN)),
        "a log line carried the token ({} lines)",
        lines.len()
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("could not derive project name")),
        "the warn arm did not log ({} lines)",
        lines.len()
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("registered project from session history")),
        "the info arm did not log ({} lines)",
        lines.len()
    );
}

/// Load a registry whose `projects.json` holds `records` verbatim, so a record
/// can be legacy (no stored `project_key`) or malformed.
async fn registry_with_raw_records(dir: &TempDir, records: serde_json::Value) -> ProjectRegistry {
    let raw = serde_json::json!({ "projects": records });
    std::fs::write(dir.path().join("projects.json"), raw.to_string()).expect("write projects.json");
    ProjectRegistry::load(dir.path()).await.expect("load")
}

/// Why (#10696): a directory-named record keyed `acme/widget` must stop a
/// session on the same origin from registering `widget`. Before the fix the
/// store refused that write and the pass logged it as a failure.
/// Test: this test.
#[tokio::test]
async fn implicit_registration_skips_a_keyed_record_with_the_same_origin() {
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    crate::test_support::enable_event_capture();
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    let mut dir_named = make_project("widget-checkout");
    dir_named.repo_url = "https://github.com/acme/widget.git".into();
    registry.register(dir_named).await.expect("register");

    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let session = make_session_with_repo("https://github.com/acme/widget", None);
    registry
        .register_from_session(&session)
        .with_subscriber(subscriber)
        .await;

    let names: Vec<String> = registry
        .list()
        .await
        .expect("list")
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        vec!["widget-checkout".to_string()],
        "must not duplicate"
    );
    let lines = buffer.tail(64);
    assert!(
        lines.iter().all(|l| !l.contains("failed to register")),
        "a same-origin session must be skipped, not refused: {lines:?}"
    );
}

/// Why (#10696, #10586 MEDIUM 1): a legacy record has no stored key, so a
/// session on its repo — over https, or the identical URL — added a second
/// record under the URL-derived name.
/// Test: this test.
#[tokio::test]
async fn implicit_registration_skips_a_legacy_ssh_record_for_the_same_repo() {
    for legacy_url in [
        "git@github.com:acme/widget.git",
        "https://github.com/acme/widget.git",
    ] {
        let dir = TempDir::new().expect("tempdir");
        let registry = registry_with_raw_records(
            &dir,
            serde_json::json!({ "widget-checkout": {
                "name": "widget-checkout", "repo_url": legacy_url, "default_branch": "main"
            }}),
        )
        .await;

        let session = make_session_with_repo("https://github.com/acme/widget.git", None);
        registry.register_from_session(&session).await;

        let names: Vec<String> = registry
            .list()
            .await
            .expect("list")
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(
            names,
            vec!["widget-checkout".to_string()],
            "legacy record at {legacy_url} must not be duplicated"
        );
    }
}

/// Why (#10696): the origin match must not swallow a different repo, and a
/// malformed legacy record (empty `repo_url`) must not panic the pass.
/// Test: this test.
#[tokio::test]
async fn implicit_registration_registers_a_different_origin() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(
        &dir,
        serde_json::json!({
            "widget-checkout": {
                "name": "widget-checkout", "repo_url": "git@github.com:acme/widget.git", "default_branch": "main"
            },
            "broken": { "name": "broken", "repo_url": "", "default_branch": "main" },
        }),
    )
    .await;

    let session = make_session_with_repo("https://github.com/acme/gadget.git", None);
    registry.register_from_session(&session).await;

    let gadget = registry
        .get("gadget")
        .await
        .expect("a different origin registers");
    assert_eq!(gadget.repo_url, "https://github.com/acme/gadget.git");
    assert_eq!(registry.list().await.expect("list").len(), 3);
}

// #10696: the `list()` error arm of both implicit-registration entry points.
/// Why: when `projects.json` cannot be read, implicit registration must warn and
/// register nothing rather than proceed against an empty view of the registry.
/// What: corrupts `projects.json` after load so `list()` fails, runs both entry
/// points, and asserts each warned, neither attempted a write, and the file is
/// byte-for-byte unchanged.
/// Test: this test.
#[tokio::test]
async fn implicit_registration_warns_and_registers_nothing_when_list_fails() {
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    crate::test_support::enable_event_capture();
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    let path = dir.path().join("projects.json");
    const CORRUPT: &str = "{ not json";
    std::fs::write(&path, CORRUPT).expect("corrupt projects.json");
    assert!(
        registry.list().await.is_err(),
        "list() must fail on a corrupt file"
    );

    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let session = make_session_with_repo("https://github.com/acme/widget.git", None);
    async {
        registry.register_from_session(&session).await;
        registry
            .auto_register_from_sessions(std::slice::from_ref(&session))
            .await;
    }
    .with_subscriber(subscriber)
    .await;

    let lines = buffer.tail(64);
    for prefix in ["register_from_session", "auto_register"] {
        let warned = format!("{prefix}: failed to list existing projects");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("WARN") && l.contains(&warned)),
            "{prefix} did not warn: {lines:?}"
        );
    }
    assert!(
        lines
            .iter()
            .all(|l| !l.contains("failed to register") && !l.contains("registered project")),
        "a failed list() must not reach the register step: {lines:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read projects.json"),
        CORRUPT,
        "projects.json must be left unchanged"
    );
}

/// `register_unless_present` keys on `owner/repo`, not the URL string (#10586).
///
/// Why: `tm project init` read the origin as `git@github.com:o/r.git` while
/// the record said `https://github.com/o/r`; the old string compare missed it
/// and `upsert` then refused on the shared key. The name, the same string and
/// the stored key must each count as "present", and nothing is written then.
/// Test: this function IS the test.
#[tokio::test]
async fn register_unless_present_matches_on_project_key() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    registry
        .register(make_project("gizmo"))
        .await
        .expect("seed");

    let mut ssh = make_project("checkout-dir");
    ssh.repo_url = "git@github.com:O/gizmo.git".into();
    let same_name = Project {
        repo_url: "https://github.com/o/elsewhere".into(),
        ..make_project("gizmo")
    };
    for candidate in [ssh, same_name, make_project("gizmo")] {
        let kept = registry
            .register_unless_present(candidate.clone())
            .await
            .expect("no store error");
        // #10586: the kept record comes back, so the caller can name it.
        let kept = kept.unwrap_or_else(|| panic!("{candidate:?} is already covered"));
        assert_eq!(kept.name, "gizmo");
    }
    let all = registry.list().await.expect("list");
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].repo_url, "https://github.com/o/gizmo");

    let fresh = registry
        .register_unless_present(make_project("other"))
        .await
        .expect("insert");
    assert!(fresh.is_none(), "a new repo under a new name is inserted");
    let other = registry.get("other").await.expect("get");
    assert_eq!(other.project_key.as_deref(), Some("o/other"));
}

/// `register_unless_present` keeps a legacy record that stores no key (#10586).
///
/// Why: a pre-key record for `acme/widget` must stop an https init of the same
/// repo; matching only a stored key wrote a second record beside it.
/// Test: this function IS the test.
#[tokio::test]
async fn register_unless_present_keeps_a_legacy_record_without_a_key() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(
        &dir,
        serde_json::json!({ "widget-checkout": {
            "name": "widget-checkout",
            "repo_url": "git@github.com:acme/widget.git",
            "default_branch": "main"
        }}),
    )
    .await;

    let mut init = make_project("widget");
    init.repo_url = "https://github.com/acme/widget".into();
    let kept = registry
        .register_unless_present(init)
        .await
        .expect("no store error");
    assert_eq!(kept.map(|p| p.name).as_deref(), Some("widget-checkout"));
    assert_eq!(registry.list().await.expect("list").len(), 1);
}

// ── #10988: a decommissioned project stays decommissioned until a new session ──

fn widget_config() -> ProjectConfig {
    ProjectConfig {
        name: "widget".into(),
        repo_url: "https://github.com/acme/widget".into(),
        default_branch: None,
        stack_hint: None,
        tags: None,
        description: None,
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        untracked_sync: None,
        worktree: None,
    }
}

/// Register `widget` from config, then mark it decommissioned.
async fn decommissioned_widget(dir: &TempDir) -> ProjectRegistry {
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    registry.seed_from_config(&[widget_config()]).await;
    registry
        .mark_decommissioned("widget", Utc::now())
        .await
        .expect("mark");
    assert!(
        registry
            .get("widget")
            .await
            .expect("get")
            .is_decommissioned()
    );
    registry
}

/// The boot pass replays OLD session records; it must not re-list the project
/// as active, under its own name or as a second row for its origin.
#[tokio::test]
async fn auto_register_keeps_a_decommissioned_project_decommissioned() {
    let dir = TempDir::new().expect("tempdir");
    let registry = decommissioned_widget(&dir).await;
    let old = [
        make_session_with_repo("https://github.com/acme/widget", None),
        make_session_with_repo("git@github.com:acme/widget.git", None),
    ];
    registry.auto_register_from_sessions(&old).await;
    let all = registry.list().await.expect("list");
    assert_eq!(all.len(), 1, "a second row re-listed the project: {all:?}");
    assert!(
        all[0].is_decommissioned(),
        "auto-registration re-listed a decommissioned project as active"
    );
}

/// The config seed runs every boot and upserts a whole record; it must not
/// clear the state either.
#[tokio::test]
async fn seed_from_config_keeps_a_decommissioned_project_decommissioned() {
    let dir = TempDir::new().expect("tempdir");
    let registry = decommissioned_widget(&dir).await;
    registry.seed_from_config(&[widget_config()]).await;
    assert!(
        registry
            .get("widget")
            .await
            .expect("get")
            .is_decommissioned(),
        "a boot-time config seed re-listed a decommissioned project as active"
    );
}

/// A NEW session for the project reactivates it; one for another repo does not.
#[tokio::test]
async fn reactivate_for_session_clears_a_decommissioned_project() {
    let dir = TempDir::new().expect("tempdir");
    let registry = decommissioned_widget(&dir).await;
    let other = make_session_with_repo("https://github.com/acme/gadget", None);
    let cleared = registry.reactivate_for_session(&other).await.expect("ok");
    assert!(cleared.is_empty(), "{cleared:?}");
    assert!(
        registry
            .get("widget")
            .await
            .expect("get")
            .is_decommissioned(),
        "a session for another repo reactivated the project"
    );
    let new = make_session_with_repo("https://github.com/acme/widget.git", None);
    let cleared = registry.reactivate_for_session(&new).await.expect("ok");
    assert_eq!(cleared, vec!["widget".to_string()]);
    assert!(
        !registry
            .get("widget")
            .await
            .expect("get")
            .is_decommissioned(),
        "a new session must clear the decommissioned state"
    );
}

/// #10991: a new session for an archived project lifts the archived state, so
/// the TUI stops dimming a project that runs again.
#[tokio::test]
async fn reactivate_for_session_clears_an_archived_project() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    registry.seed_from_config(&[widget_config()]).await;
    registry
        .mark_archived("widget", Utc::now())
        .await
        .expect("mark");
    let new = make_session_with_repo("https://github.com/acme/widget.git", None);
    let cleared = registry.reactivate_for_session(&new).await.expect("ok");
    assert_eq!(cleared, vec!["widget".to_string()]);
    assert!(!registry.get("widget").await.expect("get").is_archived());
}

/// #10988: an unreadable registry is returned to the caller, not only logged.
#[tokio::test]
async fn reactivate_for_session_returns_a_list_failure() {
    let dir = TempDir::new().expect("tempdir");
    let registry = decommissioned_widget(&dir).await;
    std::fs::write(dir.path().join("projects.json"), "{ not json").expect("corrupt");
    let new = make_session_with_repo("https://github.com/acme/widget.git", None);
    assert!(registry.reactivate_for_session(&new).await.is_err());
}

// ── #12216: every writer records how a row was registered ──

/// The `registered_via` value a row serialises with, or `None` when absent.
///
/// Read through serde so the assertion is on the persisted shape.
fn origin_of(p: &Project) -> Option<String> {
    serde_json::to_value(p)
        .ok()?
        .get("registered_via")?
        .as_str()
        .map(str::to_string)
}

/// `p` with `registered_via` set to `origin`, built through serde.
fn with_origin(p: Project, origin: &str) -> Project {
    let mut value = serde_json::to_value(p).expect("serialise project");
    value["registered_via"] = serde_json::json!(origin);
    serde_json::from_value(value).expect("deserialise project")
}

/// A raw `projects.json` row for `widget` carrying `origin` (or none).
fn widget_row(origin: Option<&str>) -> serde_json::Value {
    let mut row = serde_json::json!({
        "name": "widget",
        "repo_url": "https://github.com/acme/widget",
        "default_branch": "main",
    });
    if let Some(origin) = origin {
        row["registered_via"] = serde_json::json!(origin);
    }
    serde_json::json!({ "widget": row })
}

/// AC 1 (#12216): the spawn-time and boot-time implicit passes write `auto`.
#[tokio::test]
async fn implicit_registration_records_auto_origin_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    let spawned = make_session_with_repo("https://github.com/acme/spawned.git", None);
    registry.register_from_session(&spawned).await;
    let booted = make_session_with_repo("https://github.com/acme/booted.git", None);
    registry
        .auto_register_from_sessions(std::slice::from_ref(&booted))
        .await;

    for name in ["spawned", "booted"] {
        let p = registry.get(name).await.expect("registered");
        assert_eq!(origin_of(&p).as_deref(), Some("auto"), "{name}: {p:?}");
    }
}

/// AC 1 (#12216): a `config.yaml` seed is neither explicit nor automatic.
#[tokio::test]
async fn seed_from_config_records_config_origin_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = ProjectRegistry::load(dir.path()).await.expect("load");
    registry.seed_from_config(&[widget_config()]).await;
    let p = registry.get("widget").await.expect("seeded");
    assert_eq!(origin_of(&p).as_deref(), Some("config"), "{p:?}");
}

/// AC 2 (#12216): a legacy row loads with no origin and keeps none on disk.
#[tokio::test]
async fn legacy_row_without_origin_loads_as_unknown_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(&dir, widget_row(None)).await;
    let p = registry.get("widget").await.expect("legacy row loads");
    assert_eq!(origin_of(&p), None, "{p:?}");
}

/// Fail-open (#12216): an origin value this build does not know still loads
/// the whole registry, and the row stays listed.
#[tokio::test]
async fn unrecognised_origin_value_still_loads_the_row_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(&dir, widget_row(Some("from-the-future"))).await;
    let all = registry.list().await.expect("the registry still loads");
    assert_eq!(all.len(), 1, "{all:?}");
    assert_ne!(origin_of(&all[0]).as_deref(), Some("auto"), "{all:?}");
}

/// AC 4 (#12216): an explicit re-register upgrades an `auto` row.
#[tokio::test]
async fn explicit_register_upgrades_an_auto_row_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(&dir, widget_row(Some("auto"))).await;
    let mut explicit = with_origin(make_project("widget"), "explicit");
    explicit.repo_url = "https://github.com/acme/widget".into();
    registry.register(explicit).await.expect("register");
    let p = registry.get("widget").await.expect("get");
    assert_eq!(origin_of(&p).as_deref(), Some("explicit"), "{p:?}");
}

/// AC 4 (#12216): `tm project init` on a kept `auto` row upgrades only its
/// origin, and a kept `explicit` row is never downgraded by an automatic one.
#[tokio::test]
async fn register_unless_present_upgrades_auto_and_never_downgrades_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(&dir, widget_row(Some("auto"))).await;
    let mut init = with_origin(make_project("widget"), "explicit");
    init.repo_url = "https://github.com/acme/widget".into();
    let kept = registry
        .register_unless_present(init)
        .await
        .expect("no store error");
    assert!(kept.is_some(), "the row was kept, not replaced");
    let p = registry.get("widget").await.expect("get");
    assert_eq!(origin_of(&p).as_deref(), Some("explicit"), "{p:?}");

    let mut auto = with_origin(make_project("widget"), "auto");
    auto.repo_url = "https://github.com/acme/widget".into();
    registry
        .register_unless_present(auto)
        .await
        .expect("no store error");
    let p = registry.get("widget").await.expect("get");
    assert_eq!(origin_of(&p).as_deref(), Some("explicit"), "{p:?}");
}

/// AC 4 (#12216): an automatic upsert never downgrades an `explicit` row, and
/// never classifies a legacy row it did not create.
#[tokio::test]
async fn automatic_upsert_never_downgrades_or_classifies_12216() {
    for (stored, want) in [(Some("explicit"), Some("explicit")), (None, None)] {
        let dir = TempDir::new().expect("tempdir");
        let registry = registry_with_raw_records(&dir, widget_row(stored)).await;
        let mut auto = with_origin(make_project("widget"), "auto");
        auto.repo_url = "https://github.com/acme/widget".into();
        registry.register(auto).await.expect("register");
        let p = registry.get("widget").await.expect("get");
        assert_eq!(origin_of(&p).as_deref(), want, "stored {stored:?}: {p:?}");
    }
}

/// #12216: an init refused because a different repo holds the name leaves
/// that row's `registered_via` as it was.
#[tokio::test]
async fn refused_init_for_a_different_repo_leaves_the_row_unchanged_12216() {
    let dir = TempDir::new().expect("tempdir");
    let registry = registry_with_raw_records(&dir, widget_row(Some("auto"))).await;
    let mut init = with_origin(make_project("widget"), "explicit");
    init.repo_url = "https://github.com/other/gadget".into();
    let kept = registry
        .register_unless_present(init)
        .await
        .expect("no store error");
    assert!(kept.is_some(), "the name holder was kept");
    let p = registry.get("widget").await.expect("get");
    assert_eq!(p.repo_url, "https://github.com/acme/widget", "{p:?}");
    assert_eq!(origin_of(&p).as_deref(), Some("auto"), "{p:?}");
}
