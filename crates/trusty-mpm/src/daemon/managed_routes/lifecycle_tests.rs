//! Tests for `daemon::managed_routes::lifecycle` (managed-session spawn,
//! reconnect, and deployment-completeness logic).
//!
//! Why: split out of the large inline `#[cfg(test)] mod tests` in
//! `lifecycle.rs` (issue #3312 review follow-up) purely to keep
//! `lifecycle.rs` — a production file already grandfathered on the
//! `.line-cap-allowlist.tsv` SLOC ratchet — from growing further: this file
//! is classified as a test file (1500 SLOC cap) by its `_tests.rs` suffix,
//! mirroring the exact convention `core::gh_account_spawn_env_tests`
//! established for the same reason. Pure code motion — no behavior change;
//! every test below is verbatim from `lifecycle.rs`'s former inline module.
//! What: `StubTmux` + `stub_record` fixtures and the
//! `find_reusable_inproject_session_*`/`reconnect_candidate_*`/
//! `prepare_inproject_session_*`/`reserve_inproject_worktree_*`/
//! `ensure_deployment_complete_*`/`carrier_reachable_*`/
//! `warn_if_no_persona_carrier_*` test groups.
//! Test: this file IS the test module.

use super::*;
use crate::core::content_source::test_support::rc;
// #8545: moved here from `lifecycle.rs`, which imported them only for these tests.
use super::super::deployment_check::{carrier_reachable, warn_if_no_persona_carrier};
use trusty_common::install_paths::TOOLS_DIR_NAME;

/// RAII guard restoring `$HOME` on drop (including panic) — mirrors the
/// identical pattern in `core::session_launch::tests::EnvVarGuard`,
/// `core::standalone::load::tests::HomeGuard`, and
/// `provisioner::workspace::tests::HomeGuard` (not reachable from here — each
/// module needs its own copy, see those sites' docs for why `pub(super)`
/// visibility can't be shared across sibling module trees).
///
/// Why (#3965): `prepare_inproject_session` calls
/// `session_launch::prepare_session_with_repo_url`, which seeds
/// `$HOME/.claude.json` via the REAL process `$HOME`, not via the `fw`
/// parameter. Pairs with `#[serial_test::serial]`.
/// Test: used by `prepare_inproject_session_runs_the_prep_12077` and
/// `prepare_inproject_session_emits_stage_events_in_order`.
struct HomeGuard(Option<String>);
impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY: paired with `#[serial_test::serial]` — no other thread
        // reads/writes the environment concurrently.
        match self.0 {
            Some(ref p) => unsafe { std::env::set_var("HOME", p) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

/// Point `$HOME` at `home` for the duration of the caller's scope. Callers
/// MUST be `#[serial_test::serial]` — see [`HomeGuard`].
fn set_home(home: &std::path::Path) -> HomeGuard {
    let prior = std::env::var("HOME").ok();
    // SAFETY: serialized via `#[serial_test::serial]`.
    unsafe { std::env::set_var("HOME", home) };
    HomeGuard(prior)
}

/// A scratch `$HOME` whose trusty-mpm config sets `disk.max_usage_pct: <pct>`.
///
/// Why (#7497): `create_session_worktree` gates on the REAL volume against the
/// threshold read from `$HOME`, so an unpinned test's verdict tracks how full
/// the host disk is and whichever `$HOME` a neighbour test left behind.
fn disk_threshold_home(pct: u8) -> tempfile::TempDir {
    let home = tempfile::TempDir::new().expect("tmp home");
    let dir = home.path().join(TOOLS_DIR_NAME).join("trusty-mpm");
    std::fs::create_dir_all(&dir).expect("create config dir");
    std::fs::write(
        dir.join("config.yaml"),
        format!("disk:\n  max_usage_pct: {pct}\n"),
    )
    .expect("write config");
    home
}

/// Minimal `ManagedTmuxDriver` test double scoped to this module.
///
/// Why (issue #1931): [`find_reusable_inproject_session`] only needs
/// `session_exists`, so this fake needs no real tmux process — just a
/// settable list of session names considered "alive". The crate's other
/// `FakeTmuxDriver` (`session_manager::tests`) is not reachable from here
/// (it lives in a private sibling module), so a tiny local double is
/// simpler than threading visibility through the module tree.
/// What: `session_exists` returns `true` iff `name` is in `alive`; every
/// other trait method is unused by this module's tests and panics if
/// called, so a wiring mistake fails loudly instead of silently passing.
/// Test: used by the `find_reusable_inproject_session_*` tests below.
struct StubTmux {
    alive: Vec<String>,
}

impl crate::session_manager::ManagedTmuxDriver for StubTmux {
    fn create_session(&self, _name: &str, _workdir: &str) -> Result<(), ManagedError> {
        unimplemented!("not exercised by find_reusable_inproject_session tests")
    }
    fn kill_session(&self, _name: &str) -> Result<(), ManagedError> {
        unimplemented!("not exercised by find_reusable_inproject_session tests")
    }
    fn send_line(&self, _name: &str, _text: &str) -> Result<(), ManagedError> {
        unimplemented!("not exercised by find_reusable_inproject_session tests")
    }
    fn capture(&self, _name: &str, _lines: usize) -> Result<String, ManagedError> {
        unimplemented!("not exercised by find_reusable_inproject_session tests")
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(self.alive.clone())
    }
}

/// Builds a minimal [`SessionRecord`] for [`find_reusable_inproject_session`]
/// tests — only `source_id`, `state`, and `tmux_name` affect the predicate;
/// every other field is an arbitrary placeholder.
///
/// `#[rustfmt::skip]`: the trailing always-placeholder fields are
/// deliberately paired up two-per-line — this file is grandfathered at a
/// frozen SLOC budget (`.line-cap-allowlist.tsv`, #2364), so a
/// one-line-per-field expansion here would ratchet it up.
#[rustfmt::skip]
fn stub_record(
    source_id: Option<&str>,
    state: ManagedSessionState,
    tmux_name: &str,
) -> SessionRecord {
    SessionRecord {
        context_usage: None,
        parent_session_id: None,
        tmux_session_id: None,
        id: ManagedSessionId::new(),
        tmux_name: tmux_name.to_owned(),
        cwd: std::path::PathBuf::from("/tmp/project"),
        task: "task".into(),
        state,
        created_at: chrono::Utc::now(),
        last_activity_at: None,
        workspace_path: None, repo_url: None,
        branch: None, pending_decision: None,
        proposed_default: None, correlation: Default::default(),
        pending_decision_id: None,
        last_answer: None,
        blocked_prompt: None,
        runtime: Default::default(),
        ephemeral: false, workspace_owned: false,
        source_id: source_id.map(str::to_owned),
        conversation: Default::default(),
        claude_session_id: None, scrollback_path: None,
        last_cwd: None, deliverable_id: None,
        pane_id: None, injection_status: Default::default(),
        tmux_server: None,
        tmux_socket: None,
            worktree_owner: None,
            terminal_at: None,
            stop_cause: None,
            kind: Default::default(),
        claude_sandbox: false,
        sandbox_not_enforcing: None,
    }
}

/// Issue #1931 regression guard (symptom 1 investigation): proves the
/// exact predicate `tm` relies on to reconnect to an already-provisioned
/// managed project instead of spawning a duplicate clone/worktree — an
/// Active record with a matching `source_id` AND a still-live tmux
/// session must be returned.
#[test]
fn find_reusable_inproject_session_matches_active_live_session() {
    let records = vec![stub_record(
        Some("bobmatnyc/trusty-tools"),
        ManagedSessionState::Active,
        "tmpm-trusty-tools-abc123",
    )];
    let tmux = StubTmux {
        alive: vec!["tmpm-trusty-tools-abc123".to_owned()],
    };

    let found = find_reusable_inproject_session(&records, "bobmatnyc/trusty-tools", &tmux);

    assert!(
        found.is_some(),
        "an Active record with a live tmux session for the same source_id must be reused"
    );
    assert_eq!(found.unwrap().tmux_name, "tmpm-trusty-tools-abc123");
}

/// Issue #1931: three ways the predicate must correctly say "no reusable
/// session" — a different project's source_id, a non-Active state (e.g.
/// `Stopped`, matching the real symptom-1 investigation where prior
/// sessions were `state=stopped`), and a record whose tmux session has
/// died. Any of these incorrectly matching would either miss a reconnect
/// opportunity or, worse, hand back a dead session record.
#[test]
fn find_reusable_inproject_session_ignores_stopped_or_dead_or_other_project() {
    let records = vec![
        stub_record(
            Some("bobmatnyc/xflux"),
            ManagedSessionState::Active,
            "tmpm-xflux-live",
        ),
        stub_record(
            Some("bobmatnyc/trusty-tools"),
            ManagedSessionState::Stopped,
            "tmpm-trusty-tools-stopped",
        ),
        stub_record(
            Some("bobmatnyc/trusty-tools"),
            ManagedSessionState::Active,
            "tmpm-trusty-tools-dead-tmux",
        ),
    ];
    let tmux = StubTmux {
        alive: vec!["tmpm-xflux-live".to_owned()],
    };

    let found = find_reusable_inproject_session(&records, "bobmatnyc/trusty-tools", &tmux);

    assert!(
        found.is_none(),
        "must not reuse a different project's session, a Stopped record, \
         or an Active record whose tmux session is no longer alive; got: {found:?}"
    );
}

/// #2450: `force_new = true` must SKIP the reconnect entirely — even when a
/// perfectly reusable Active+live session for the same project exists. This
/// is the exact opt-out the picker's "launch new session" choice relies on
/// so it can never inject its task into an unrelated live session.
#[test]
fn reconnect_candidate_none_when_force_new() {
    let records = vec![stub_record(
        Some("bobmatnyc/trusty-tools"),
        ManagedSessionState::Active,
        "tmpm-trusty-tools-abc123",
    )];
    let tmux = StubTmux {
        alive: vec!["tmpm-trusty-tools-abc123".to_owned()],
    };

    // Sanity: without force_new this same input DOES reconnect (below).
    let forced = reconnect_candidate(true, &records, "bobmatnyc/trusty-tools", &tmux);

    assert!(
        forced.is_none(),
        "force_new must skip the reconnect even when a live session exists"
    );
}

/// #2450 companion: `force_new = false` must PRESERVE the #1707 reconnect —
/// `reconnect_candidate` delegates to the unchanged predicate, so an
/// Active+live session for the same project is still adopted. Guards against
/// the opt-out accidentally disabling reconnect for the default path.
#[test]
fn reconnect_candidate_reconnects_when_not_forced() {
    let records = vec![stub_record(
        Some("bobmatnyc/trusty-tools"),
        ManagedSessionState::Active,
        "tmpm-trusty-tools-abc123",
    )];
    let tmux = StubTmux {
        alive: vec!["tmpm-trusty-tools-abc123".to_owned()],
    };

    let found = reconnect_candidate(false, &records, "bobmatnyc/trusty-tools", &tmux);

    assert_eq!(
        found.map(|r| r.tmux_name),
        Some("tmpm-trusty-tools-abc123".to_owned()),
        "without force_new the #1707 reconnect must still adopt a live session"
    );
}

/// #1913 regression guard: [`prepare_inproject_session`] — the call this fix
/// adds to [`spawn_managed_inproject`] BEFORE `adapter.spawn` — must actually
/// run the preparation pipeline. #12077: the proof is the launch-key record
/// the prep writes; tm's `statusLine` rides on the `--settings` body, so
/// `<worktree>/.claude/settings.json` stays absent.
///
/// Why hermetic: `spawn_managed_inproject` itself needs a live `DaemonState`
/// (tmux driver, session store) plus a real git worktree from
/// `try_inproject_spawn`, which the crate's existing test suite deliberately
/// avoids driving end-to-end (see `handler_spawn_wires_provision_and_spawn`'s
/// comment in `tests/session_manager_mvp.rs` — replicating handler steps
/// rather than calling the private handler). `prepare_inproject_session` was
/// extracted specifically so the ONE new call this fix adds is independently
/// testable: point `FrameworkPaths::under` at a tempdir (never the operator's
/// real `~/.trusty-mpm`/`~/.claude`) and call it directly against a plain
/// temp directory standing in for the worktree — no daemon, tmux, or git
/// required, matching how `session_launch::tests` already exercises
/// `prepare_session*` hermetically.
/// What: calls `prepare_inproject_session` with a hermetic `fw` and a fresh
/// temp "worktree" dir, then asserts the launch-key record exists (the prep
/// ran) and `<worktree>/.claude/settings.json` does not.
/// Test: this function IS the test.
#[test]
#[serial_test::serial]
fn prepare_inproject_session_runs_the_prep_12077() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let _home = set_home(tmp_home.path());
    let worktree = tempfile::TempDir::new().expect("tmp worktree");
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());
    let session_id = ManagedSessionId::new();

    prepare_inproject_session(
        &fw,
        &session_id,
        worktree.path(),
        worktree.path(),
        Some("https://github.com/owner/repo"),
        &home_host(tmp_home.path()),
    )
    .expect("prep succeeds (#4752: only a compiled-prompt write failure is fatal)");

    let record = crate::core::session_launch::launch_keys_record_path(worktree.path());
    assert!(record.is_file(), "the prep ran: {}", record.display());
    let settings_path = worktree.path().join(".claude").join("settings.json");
    assert!(
        !settings_path.exists(),
        "#12077: the prep writes no project settings file"
    );
}

/// #10025: a host naming only `home`, the pre-#10025 prep layout.
fn home_host(home: &std::path::Path) -> RepairHost {
    RepairHost {
        home: Some(home.to_path_buf()),
        claude_config_dir: None,
    }
}

/// #10025: the in-project prep writes the user tier under the host's config
/// dir and leaves `<home>/.claude` and `<home>/.claude.json` untouched.
///
/// What: [`prepare_inproject_session`] with a [`RepairHost`] naming a temp
/// home and a temp config dir, as `RepairHost::for_state` resolves them.
/// Test: itself.
#[test]
#[serial_test::serial]
fn prepare_inproject_session_writes_the_user_tier_under_the_config_dir_10025() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let _home = set_home(tmp_home.path());
    let config_dir = tempfile::TempDir::new().expect("config dir");
    let worktree = tempfile::TempDir::new().expect("tmp worktree");
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());
    let host = RepairHost {
        home: Some(tmp_home.path().to_path_buf()),
        claude_config_dir: Some(config_dir.path().to_path_buf()),
    };

    let id = ManagedSessionId::new();
    prepare_inproject_session(&fw, &id, worktree.path(), worktree.path(), None, &host)
        .expect("prep succeeds");

    // #12077: no `statusLine` in either tier; the `--settings` body carries it.
    let user = std::fs::read_to_string(config_dir.path().join("settings.json")).unwrap_or_default();
    assert!(!user.contains("statusLine"), "{user}");
    let claude_json = std::fs::read_to_string(config_dir.path().join(".claude.json"))
        .expect("the trust seed lands in <config_dir>/.claude.json");
    assert!(
        claude_json.contains("hasTrustDialogAccepted"),
        "{claude_json}"
    );
    for stray in [".claude/settings.json", ".claude.json"] {
        assert!(
            !tmp_home.path().join(stray).exists(),
            "{stray} must not be written under the home when a config dir is named"
        );
    }
}

/// #1919 regression guard: [`spawn_managed_inproject`]'s call tree —
/// specifically [`prepare_inproject_session`] → `prepare_session_with_repo_url`
/// → `prepare_session_inner` — must emit its `DeployingAgents`/
/// `DeployingSkills`/`BuildingInstructions`/`ConfiguringMcp` stage events
/// when a [`crate::core::provisioning_stage::StageEmitter`] scope is
/// active. Before #1919, `spawn_managed`'s `is_local_workdir` branch
/// (which routes to `spawn_managed_inproject`) returned BEFORE the scope
/// was ever installed, so these `emit(...)` calls fired into the void for
/// every in-project spawn — the dominant path since #1916.
///
/// Why hermetic: same rationale as
/// `prepare_inproject_session_runs_the_prep_12077` above —
/// `spawn_managed_inproject` needs a live `DaemonState`/tmux/git worktree
/// the crate's test suite deliberately avoids driving end-to-end, but
/// `prepare_inproject_session` is the one new call #1913 added to that
/// function's call tree, and it is independently testable against a
/// hermetic `FrameworkPaths::under` tempdir plus a plain temp directory
/// standing in for the worktree — mirroring
/// `session_launch::tests::prepare_session_emits_stage_events_in_order`,
/// which proves the identical emit sites fire correctly on the
/// clone-based path.
/// What: wraps `prepare_inproject_session` in a `scoped(...)` backed by a
/// fresh broadcast channel, drains every event it emitted, and asserts
/// the four `session_launch`-owned stages appear, IN ORDER. This is the
/// same call path `spawn_managed_inproject` now exercises for real once
/// #1919 moved the `StageEmitter` scope up to cover the in-project branch.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn prepare_inproject_session_emits_stage_events_in_order() {
    use crate::core::provisioning_stage::{ProvisioningStage, StageEmitter, scoped};

    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    // #3965: `#[serial]` + `$HOME` override — see `HomeGuard` above.
    let _home = set_home(tmp_home.path());
    let worktree = tempfile::TempDir::new().expect("tmp worktree");
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());
    let session_id = ManagedSessionId::new();

    let (tx, mut rx) = tokio::sync::broadcast::channel(32);
    let emitter = StageEmitter::new(session_id.to_string(), "https://github.com/owner/repo", tx);

    scoped(emitter, async {
        prepare_inproject_session(
            &fw,
            &session_id,
            worktree.path(),
            worktree.path(),
            Some("https://github.com/owner/repo"),
            &home_host(tmp_home.path()),
        )
        .expect("prep succeeds (#4752: only a compiled-prompt write failure is fatal)");
    })
    .await;

    let mut stages = Vec::new();
    while let Ok(value) = rx.try_recv() {
        assert_eq!(value["kind"], "provisioning_stage");
        assert_eq!(value["repo_url"], "https://github.com/owner/repo");
        stages.push(value["stage"].as_str().unwrap().to_string());
    }

    assert_eq!(
        stages,
        vec![
            ProvisioningStage::DeployingAgents.wire_name(),
            ProvisioningStage::DeployingSkills.wire_name(),
            ProvisioningStage::BuildingInstructions.wire_name(),
            ProvisioningStage::ConfiguringMcp.wire_name(),
        ],
        "prepare_inproject_session's call tree must emit exactly these \
         four stages, in order, when a StageEmitter scope is active"
    );
}

/// Issue #2032: [`reserve_inproject_worktree`] must name the per-session
/// worktree/branch after the SEMANTIC tmux name (`tm-<repo>[-NN]`), not the
/// raw session UUID — and the returned name must be the exact name used
/// for both the worktree directory and (via `create_session_worktree`)
/// the `session/<name>` branch.
///
/// Why hermetic: `DaemonState::with_root_isolated_managed` (the same
/// helper `tests/session_manager_mvp.rs` uses) gives this test a real
/// `SessionManager` backed by `FakeNoopTmuxDriver` — no real tmux, no
/// production store — while a real temp git repo stands in for the base
/// clone so `create_session_worktree`'s `git worktree add` actually runs.
/// What: builds a real git repo (init + one commit) as `base`, calls
/// `reserve_inproject_worktree` with `repo = "trusty-tools"`, and asserts
/// (a) the resolved name matches `tm-trusty-tools-01` (NOT a UUID); (b)
/// the returned worktree path ends with that exact name; (c) the
/// worktree directory actually exists on disk.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn reserve_inproject_worktree_uses_semantic_name_not_uuid() {
    // #7497: pin the disk threshold so the host volume cannot refuse the
    // worktree this test exists to name.
    let home = disk_threshold_home(100);
    let _home = set_home(home.path());
    let data_root = tempfile::TempDir::new().expect("tmp data root");
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(
            data_root.path().to_path_buf(),
        )
        .await,
    );

    let base_dir = tempfile::TempDir::new().expect("tmp base dir");
    let base = base_dir.path().to_path_buf();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .current_dir(&base)
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        "git init must succeed in this test fixture"
    );
    for (k, v) in [("user.email", "t@example.com"), ("user.name", "T")] {
        let _ = std::process::Command::new("git")
            .args(["-C", base.to_str().unwrap(), "config", k, v])
            .status();
    }
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                base.to_str().unwrap(),
                "commit",
                "--allow-empty",
                "-m",
                "init",
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        "git commit must succeed in this test fixture"
    );

    let session_id = ManagedSessionId::new();
    let params = SpawnParams {
        repo_url: base.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        task: "task".into(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        // #5274: this test drives `reserve_inproject_worktree` directly — the
        // branch an explicit worktree request routes to.
        worktree: true,
        claude_sandbox: false,
    };

    let config = crate::core::trusty_tools_config::TrustyToolsConfig::default();
    let (worktree, reserved_name) = reserve_inproject_worktree(
        &state,
        &session_id,
        &params,
        &base,
        &base,
        "trusty-tools",
        &config,
    )
    .await
    .expect("reserve_inproject_worktree must succeed against a real git repo");

    assert_eq!(
        reserved_name, "tm-trusty-tools",
        "the resolved name must be the SEMANTIC tm-<repo> form (#10478: bare first name), \
         not the raw session UUID"
    );
    assert!(
        worktree.ends_with(&reserved_name),
        "the worktree path must end with the resolved semantic name, got {}",
        worktree.display()
    );
    assert!(
        !worktree.to_string_lossy().contains(&session_id.to_string()),
        "the worktree path must NOT contain the raw session UUID (issue #2032), got {}",
        worktree.display()
    );
    assert!(
        worktree.is_dir(),
        "the worktree directory must exist on disk, got {}",
        worktree.display()
    );
}

/// A committed git repository, the base `reserve_inproject_worktree` branches from.
fn committed_repo_8994() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("tmp base dir");
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "fixture: git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "T"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    dir
}

/// Drive the daemon's provisioning call against `base` under the current `$HOME`.
async fn reserve_8994(base: &std::path::Path) -> Result<(std::path::PathBuf, String), String> {
    let data_root = tempfile::TempDir::new().expect("tmp data root");
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(
            data_root.path().to_path_buf(),
        )
        .await,
    );
    let params = SpawnParams {
        repo_url: base.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        task: "task".into(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        worktree: true,
        claude_sandbox: false,
    };
    let config = crate::core::trusty_tools_config::TrustyToolsConfig::default();
    let id = ManagedSessionId::new();
    reserve_inproject_worktree(&state, &id, &params, base, base, "trusty-tools", &config).await
}

/// #8994 criterion 1: a ledger the daemon cannot append to refuses the
/// provisioning call, and no worktree is left on disk.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn reserve_inproject_worktree_refuses_when_the_ledger_cannot_record() {
    let home = disk_threshold_home(100);
    // The ledger path is a directory, so the append open fails for any user.
    let ledger = crate::core::worktree_ledger::WorktreeLedger::under_home(home.path());
    std::fs::create_dir_all(ledger.path()).expect("block the ledger path");
    let _home = set_home(home.path());
    let base = committed_repo_8994();

    let err = reserve_8994(base.path())
        .await
        .expect_err("an unwritable ledger must refuse the provisioning call");

    assert!(
        err.contains("worktree ledger"),
        "the error must name the ledger: {err}"
    );
    let worktrees = base.path().join(".worktrees");
    let created: Vec<_> = std::fs::read_dir(&worktrees)
        .map(|it| it.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(created.is_empty(), "no worktree may exist: {created:?}");
}

/// #8994: the daemon's provisioning call records one `created` event.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn reserve_inproject_worktree_records_the_created_tree() {
    use crate::core::worktree_ledger::{Origin, WorktreeLedger, fold::fold, ledger_key};
    let home = disk_threshold_home(100);
    let _home = set_home(home.path());
    let base = committed_repo_8994();

    let (worktree, _) = reserve_8994(base.path()).await.expect("reserve");

    let read = WorktreeLedger::under_home(home.path())
        .read()
        .expect("ledger");
    let state = fold(&read.events);
    assert_eq!(state.live.len(), 1, "{state:?}");
    let entry = &state.live[&ledger_key(&worktree)];
    assert_eq!(entry.origin, Origin::TmDaemon);
    assert_eq!(entry.repo, ledger_key(base.path()));
    // #10478: the first session name is bare.
    assert_eq!(entry.branch.as_deref(), Some("session/tm-trusty-tools"));
}

/// Why (#2158): the adopted-session sentinel `/unknown` (and any
/// non-existent workspace) must never be handed to `validate_and_repair`
/// — there is nothing on disk to diff, and the repair pipeline would
/// fail trying to `create_dir_all` under it. The gate must silently no-op
/// instead.
/// Test: itself.
#[test]
fn ensure_deployment_complete_noops_for_unknown_workspace() {
    // `fw`'s fields are never dereferenced on this early-return path, so
    // a fixed placeholder base (no I/O, no tempdir) is sufficient.
    let id = ManagedSessionId::new();
    let fw = crate::core::paths::FrameworkPaths::under("/nonexistent-fw-base-for-test");
    let result = ensure_deployment_complete(
        &fw,
        std::path::Path::new("/unknown"),
        None,
        &id,
        RepairHost::default(),
    );
    assert!(result.is_ok());

    let missing = std::path::Path::new("/this/path/does/not/exist/anywhere");
    let result = ensure_deployment_complete(&fw, missing, None, &id, RepairHost::default());
    assert!(result.is_ok());
}

/// Why (#2158): a workspace whose `.claude/` payload already matches the
/// canonical roster must pass the gate without attempting a repair.
/// Test: itself.
#[test]
fn ensure_deployment_complete_ok_when_already_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let (fw, workspace) = manifested_workspace(
        tmp.path(),
        r#"{"outputStyle": "trusty-mpm", "hooks": {"SessionStart": []}}"#,
    );
    let id = ManagedSessionId::new();
    let result = ensure_deployment_complete(&fw, &workspace, None, &id, RepairHost::default());
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

/// Why: #12488 — the resume path never runs session preparation, so a
/// workspace whose launch record was lost (moved dir, removed record dir)
/// reports only the never-launched note; the gate must still rewrite the
/// record, or the resumed session launches without `outputStyle`.
/// What: a complete, manifested workspace with no `outputStyle` and no launch
/// record goes through [`ensure_deployment_complete`]; afterwards the record
/// exists and carries `outputStyle`.
/// Test: This is the test.
#[test]
#[serial_test::serial]
fn the_gate_rewrites_a_missing_launch_record_before_resume_12488() {
    // #12488: the gate's repair names credential-shaped launch keys, so the
    // #9123 scan counts this a credential test; the sandbox isolates it.
    let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let fake_home = tempfile::tempdir().unwrap();
    let _home = set_home(fake_home.path());
    let tmp = tempfile::tempdir().unwrap();
    let (fw, workspace) = manifested_workspace(tmp.path(), "{}");
    let report = crate::core::deploy_validate::validate_workspace(&fw);
    assert!(report.is_complete(), "{:?}", report.gaps);
    assert!(!report.notes.is_empty(), "the fixture is in the note state");

    let host = RepairHost {
        home: Some(fake_home.path().to_path_buf()),
        claude_config_dir: None,
    };
    let result = ensure_deployment_complete(&fw, &workspace, None, &ManagedSessionId::new(), host);
    assert!(result.is_ok(), "expected Ok, got {result:?}");

    let keys = crate::core::session_launch::read_launch_keys(&workspace)
        .expect("the record reads")
        .expect("the gate rewrites the launch record");
    assert!(
        keys.get(crate::core::session_launch::launch_keys::OUTPUT_STYLE_KEY)
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "the record carries outputStyle: {keys:?}"
    );
}

/// A managed workspace under `base` with empty agent/skill manifests, the
/// default output-style file, and `settings` as its `settings.json`.
fn manifested_workspace(
    base: &std::path::Path,
    settings: &str,
) -> (crate::core::paths::FrameworkPaths, std::path::PathBuf) {
    use crate::core::agent_manifest::AgentManifest;
    use crate::core::paths::FrameworkPaths;
    use crate::core::skill_manifest::SkillManifest;

    let workspace = base.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    // Fully hermetic: `trusty_mpm_root = None` forces the canonical SOURCE
    // dirs to resolve under the temp `fw.agents`/`fw.skills` (empty here),
    // never the real daemon-default `~/.trusty-mpm` — so this test's
    // verdict cannot depend on what happens to be installed on the
    // machine running it. An empty canonical roster plus a fully
    // manifested + settings-configured target is "complete" by
    // definition (nothing to diff against).
    let mut fw = FrameworkPaths::for_managed_project(base, &workspace);
    fw.trusty_mpm_root = None;
    // #4409: the agent ownership manifest lives in the tm-managed config-dir
    // tier now, not the workspace.
    let agents_dir = fw.agent_deploy_dir();
    std::fs::create_dir_all(&agents_dir).unwrap();
    AgentManifest::default().save(&agents_dir).unwrap();
    // #6586: bundled skills, and so the manifest that tracks them, live in the
    // managed config-dir tier — the workspace tier no longer receives them.
    let skills_dir = fw.skill_deploy_dir();
    std::fs::create_dir_all(&skills_dir).unwrap();
    SkillManifest::default().save(&skills_dir).unwrap();

    // #6586: `workspace/.claude` used to exist only as a side effect of
    // creating the workspace skill tier above. That tier moved, so create it.
    let claude_dir = workspace.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::fs::write(claude_dir.join("settings.json"), settings).unwrap();
    let style_dir = claude_dir.join("output-styles");
    std::fs::create_dir_all(&style_dir).unwrap();
    let default_style = crate::core::bundle::OUTPUT_STYLES[0];
    std::fs::write(
        style_dir.join(default_style.file_name),
        default_style.content(rc()),
    )
    .unwrap();
    (fw, workspace)
}

/// #9999: the daemon's deployment repair takes its user tier from the state —
/// the config dir when one is set — so the trust seed lands there and nothing
/// is written under `<home>/.claude`. #12077: no `statusLine` is written into
/// either; the launch's `--settings` body carries it.
#[test]
fn the_daemon_repair_writes_the_user_tier_under_the_config_dir_9999() {
    let root = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut state = crate::daemon::state::DaemonState::with_root(root.path().join("fw"));
    state.pin_user_tier(home.clone(), config_dir.path().to_path_buf());
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut fw = crate::core::paths::FrameworkPaths::for_managed_project(root.path(), &workspace);
    fw.trusty_mpm_root = None;

    let host = RepairHost::for_state(&state);
    let _ = ensure_deployment_complete(&fw, &workspace, None, &ManagedSessionId::new(), host);

    let user = std::fs::read_to_string(config_dir.path().join("settings.json")).unwrap_or_default();
    assert!(!user.contains("statusLine"), "{user}");
    assert!(config_dir.path().join(".claude.json").exists());
    for stray in [".claude", ".claude.json"] {
        assert!(
            !home.join(stray).exists(),
            "nothing may be written to <home>/{stray} when a config dir is named"
        );
    }
}

/// Why (#2231): when neither carrier is present (no output-style gap
/// resolved AND no prompt-file stash), an empty `gaps` slice trivially
/// satisfies the output-style branch — this proves that specific
/// short-circuit.
/// Test: itself.
#[test]
fn carrier_reachable_true_when_no_output_style_gap() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        carrier_reachable(&[], tmp.path()),
        "no output-style gap at all must be treated as carrier-reachable"
    );
}

/// Why (#2231): the prompt-file carrier is an ALTERNATIVE to the
/// output-style carrier — a workspace with an output-style gap but a
/// present, non-empty `.trusty-mpm/last-instructions.md` must still be
/// reachable.
/// Test: itself.
#[test]
fn carrier_reachable_true_when_prompt_file_present_despite_style_gap() {
    let tmp = tempfile::tempdir().unwrap();
    let stash_dir = tmp.path().join(".trusty-mpm");
    std::fs::create_dir_all(&stash_dir).unwrap();
    std::fs::write(stash_dir.join("last-instructions.md"), "you are the PM").unwrap();

    let gaps = vec![crate::core::deploy_validate::DeploymentGap::OutputStyleKeyMissing];
    assert!(
        carrier_reachable(&gaps, tmp.path()),
        "a present, non-empty prompt-file stash must satisfy the carrier check \
         even when the output-style carrier has a gap"
    );
}

/// Why (#2231): the false case — an output-style gap AND no prompt-file
/// stash at all — must resolve to "no carrier reachable" so the warn-only
/// diagnostic fires.
/// Test: itself.
#[test]
fn carrier_reachable_false_when_neither_carrier_present() {
    let tmp = tempfile::tempdir().unwrap();
    let gaps = vec![
        crate::core::deploy_validate::DeploymentGap::OutputStyleFileMissing(
            "trusty-mpm".to_string(),
        ),
    ];
    assert!(
        !carrier_reachable(&gaps, tmp.path()),
        "an output-style gap with no prompt-file stash must be unreachable"
    );
}

/// Why (#2231): an EMPTY (zero-byte) prompt-file stash must not count as
/// "wired" — a truncated/placeholder file is not a real carrier.
/// Test: itself.
#[test]
fn carrier_reachable_false_when_prompt_file_present_but_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let stash_dir = tmp.path().join(".trusty-mpm");
    std::fs::create_dir_all(&stash_dir).unwrap();
    std::fs::write(stash_dir.join("last-instructions.md"), "").unwrap();

    let gaps = vec![
        crate::core::deploy_validate::DeploymentGap::OutputStyleUnknownId("bogus".to_string()),
    ];
    assert!(!carrier_reachable(&gaps, tmp.path()));
}

/// Why (#2231): [`warn_if_no_persona_carrier`] returns `()` and is the
/// ONLY thing `ensure_deployment_complete` calls for this self-check — its
/// signature already makes it structurally impossible to turn the
/// caller's `Ok` into an `Err`. This proves it also never PANICS when
/// neither carrier is reachable (the exact condition that makes it log).
/// Test: itself — reaching the end of this test without panicking IS the
/// assertion.
#[test]
fn warn_if_no_persona_carrier_does_not_panic_when_neither_carrier_present() {
    let tmp = tempfile::tempdir().unwrap();
    let gaps = vec![crate::core::deploy_validate::DeploymentGap::OutputStyleKeyMissing];
    let id = ManagedSessionId::new();
    warn_if_no_persona_carrier(&gaps, tmp.path(), &id);
}

/// Why (#2231): full-pipeline regression guard — even when auto-repair
/// cannot write anything at all (workspace directory made read-only, so
/// NEITHER the output-style file nor the `.trusty-mpm/last-instructions.md`
/// stash can be created), `ensure_deployment_complete` must still RETURN
/// (not panic/hang) — the carrier self-check is purely additive logging
/// and can never abort this call. The pre-existing (unrelated, #2172)
/// contract — an unrepairable gap surfaces as `Err` for the caller to log
/// non-blockingly — is asserted too, proving this diagnostic didn't change
/// it. Skipped when running as root: a read-only directory does not block
/// root's writes, so the "nothing got written" precondition cannot be
/// established.
/// Test: itself. Unix-only (permission bits).
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn ensure_deployment_complete_does_not_abort_when_no_carrier_reachable() {
    use std::os::unix::fs::PermissionsExt;

    // #3965: the workspace being incomplete means `ensure_deployment_complete`
    // falls through to `validate_and_repair` -> `prepare_session_with_repo_url`,
    // which seeds `$HOME/.claude.json` via the REAL process `$HOME` — `#[serial]`
    // + this override keep it off the operator's real file. See `HomeGuard` above.
    let fake_home = tempfile::tempdir().unwrap();
    let _home = set_home(fake_home.path());

    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o555)).unwrap();

    // Confirm the read-only precondition actually holds before relying on
    // it — running as root would silently defeat it.
    let probe = workspace.join(".probe");
    if std::fs::write(&probe, "x").is_ok() {
        let _ = std::fs::remove_file(&probe);
        let _ = std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o755));
        eprintln!(
            "skipping ensure_deployment_complete_does_not_abort_when_no_carrier_reachable: \
             read-only directory did not block a write (likely running as root)"
        );
        return;
    }

    let mut fw = crate::core::paths::FrameworkPaths::for_managed_project(tmp.path(), &workspace);
    fw.trusty_mpm_root = None;
    let id = ManagedSessionId::new();

    let result = ensure_deployment_complete(&fw, &workspace, None, &id, RepairHost::default());

    // Restore write permission so the TempDir can clean itself up.
    let _ = std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o755));

    assert!(
        result.is_err(),
        "expected the pre-existing incomplete-after-repair contract to still hold \
         (unrelated to the new carrier self-check); got {result:?}"
    );
}

// ── #3455 "launch on main" opt-out ──────────────────────────────────────────
//
// The functions under test moved out of `lifecycle` into the sibling
// `launch_on_main` module (500-SLOC cap on `lifecycle.rs`); their tests stay
// here with the rest of the spawn-surface tests and reach them via the
// managed_routes-scoped `pub(super)` path.
//
// #4300 moved the registry-keyed `worktree_enabled_for_origin` decision (and
// its two tests) out to `crate::project::worktree_policy`, so the CLI paths
// that provision worktrees in their own process can consult the SAME rule;
// what remains here is the daemon-side spawn surface.
use super::super::launch_on_main::{has_concurrent_main_checkout_session, spawn_managed_on_main};

/// `spawn_managed_on_main` creates a normal `Active` session record rooted
/// DIRECTLY at `local_path` — no worktree, no clone, `workspace_owned =
/// false` so decommission never auto-deletes the operator's own checkout
/// (#3455).
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn spawn_managed_on_main_creates_record_without_worktree() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    // #4206: `#[serial]` + `$HOME` override — see `HomeGuard` above. Without
    // this, `spawn_managed_on_main`'s real Claude Code spawn path resolves
    // `managed_claude_config_dir()` via the REAL `$HOME` and leaks a
    // `projects.<tempdir>` entry into the operator's own `.claude.json`.
    let _home = set_home(tmp_home.path());
    let data_root = tempfile::TempDir::new().expect("tmp data root");
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(
            data_root.path().to_path_buf(),
        )
        .await,
    );

    // The operator's own checkout — a real git repo, used directly, not cloned.
    let checkout = tempfile::TempDir::new().expect("tmp checkout dir");
    let local_path = checkout.path();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .current_dir(local_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        "git init must succeed in this test fixture"
    );

    let session_id = ManagedSessionId::new();
    let params = SpawnParams {
        repo_url: local_path.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        task: "".into(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        // #5274: this test drives `spawn_managed_on_main` directly, which is
        // the branch a spawn carrying no worktree request lands on.
        worktree: false,
        claude_sandbox: false,
    };

    let record = spawn_managed_on_main(
        &state,
        &session_id,
        &params,
        crate::runtime::RuntimeKind::ClaudeCode,
        super::super::launch_on_main::Dirs {
            placement: local_path,
            launch: local_path,
        },
        &super::super::local_only_spawn::SessionSource::github("acme", "writing"),
    )
    .await
    .expect("spawn_managed_on_main must succeed against a real git repo");

    assert_eq!(
        record.cwd, local_path,
        "the session cwd must be the main checkout itself, not a worktree"
    );
    assert_eq!(
        record.workspace_path.as_deref(),
        Some(local_path),
        "workspace_path must point at the main checkout"
    );
    assert!(
        !record.workspace_owned,
        "workspace_owned must be false — decommission must never auto-delete \
         the operator's own checkout"
    );
    assert!(
        !local_path.join(".worktrees").exists(),
        "no .worktrees/ directory must ever be created for a launch-on-main session"
    );
    assert_eq!(
        record.source_id.as_deref(),
        Some("acme/writing"),
        "source_id must still be set so reconnect works normally"
    );
}

/// A launch-on-main spawn leaves the operator's checkout byte-for-byte clean.
///
/// Why (#7879): this path's workspace IS the live checkout, and it used to drop
/// the session's brief into it as `TASK.md` — a 32-byte untracked file that
/// dirtied a tracked-file guard, and which the session could not clean up. The
/// observable the issue reports is `git status --porcelain`, so that is what
/// this asserts, over a real repo with a real (non-empty) task.
/// What: drives the real `spawn_managed_on_main` with a non-empty task and
/// requires `git status --porcelain` to name no `TASK.md` and the file itself to
/// be absent. Fails on pre-#7879 code, where the write happens before
/// `prepare_inproject_session`.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn spawn_managed_on_main_never_writes_task_md_into_the_checkout() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    let _home = set_home(tmp_home.path());
    let data_root = tempfile::TempDir::new().expect("tmp data root");
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(
            data_root.path().to_path_buf(),
        )
        .await,
    );

    let checkout = tempfile::TempDir::new().expect("tmp checkout dir");
    let local_path = checkout.path();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .current_dir(local_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        "git init must succeed in this test fixture"
    );

    let session_id = ManagedSessionId::new();
    let params = SpawnParams {
        repo_url: local_path.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        // The exact brief the #7879 report found stranded in the checkout.
        task: "qa-8066 verification throwaway".into(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        worktree: false,
        claude_sandbox: false,
    };

    spawn_managed_on_main(
        &state,
        &session_id,
        &params,
        crate::runtime::RuntimeKind::ClaudeCode,
        super::super::launch_on_main::Dirs {
            placement: local_path,
            launch: local_path,
        },
        &super::super::local_only_spawn::SessionSource::github("acme", "writing"),
    )
    .await
    .expect("spawn_managed_on_main must succeed against a real git repo");

    assert!(
        !local_path.join("TASK.md").exists(),
        "TASK.md must never be written into a live checkout (#7879)"
    );
    let porcelain = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(local_path)
        .output()
        .expect("git status must run");
    let porcelain = String::from_utf8_lossy(&porcelain.stdout);
    assert!(
        !porcelain.contains("TASK.md"),
        "the checkout's `git status --porcelain` must not gain a TASK.md entry, got:\n{porcelain}"
    );
}

/// `tm connect`'s launch-on-main spawn writes auto memory off with trusty-memory
/// down (#8436).
///
/// Why: auto memory is off for every session (Bob Db0 Q5a, 2026-10-14). The
/// retired #7685 fallback turned it back on whenever trusty-memory did not
/// answer; this drives the daemon's real launch route through that failure
/// branch.
/// What: points trusty-memory's socket at a path nothing listens on, drives the
/// real `spawn_managed_on_main` (preparation, deployment gate and its repair),
/// and reads the `autoMemoryEnabled` the launch recorded for its `--settings`
/// flag tier (#12127).
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn spawn_managed_on_main_writes_auto_memory_off_with_trusty_memory_down() {
    let tmp_home = tempfile::TempDir::new().expect("tmp home");
    let _home = set_home(tmp_home.path());
    let _memory = crate::secret_source::test_env::EnvVarGuard::set(
        trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
        tmp_home.path().join("no-trusty-memory.sock"),
    );
    let data_root = tempfile::TempDir::new().expect("tmp data root");
    let state = std::sync::Arc::new(
        crate::daemon::state::DaemonState::with_root_isolated_managed(
            data_root.path().to_path_buf(),
        )
        .await,
    );
    let checkout = tempfile::TempDir::new().expect("tmp checkout dir");
    let local_path = checkout.path();
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .current_dir(local_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        "git init must succeed in this test fixture"
    );
    let params = SpawnParams {
        repo_url: local_path.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        task: "".into(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: false,
        worktree: false,
        claude_sandbox: false,
    };

    spawn_managed_on_main(
        &state,
        &ManagedSessionId::new(),
        &params,
        crate::runtime::RuntimeKind::ClaudeCode,
        super::super::launch_on_main::Dirs {
            placement: local_path,
            launch: local_path,
        },
        &super::super::local_only_spawn::SessionSource::github("acme", "writing"),
    )
    .await
    .expect("spawn_managed_on_main must succeed against a real git repo");

    // #12127: auto memory rides the launch's `--settings` flag tier.
    let value = crate::core::session_launch::effective_settings(local_path);
    // #8436: auto-memory off for every session (Bob Db0 Q5a, 2026-10-14).
    assert_eq!(
        value["autoMemoryEnabled"],
        serde_json::json!(false),
        "the launch must turn auto memory off with trusty-memory down: {value}"
    );
}

/// The concurrent-collision detector `spawn_managed_on_main` warns on (#3455)
/// fires ONLY for an already-`Active` session whose cwd is EXACTLY the same
/// main checkout — a session on a different path, or a non-Active one on the
/// same path, must not match. This is the pure core of the "two sessions on
/// one main checkout, no worktree isolating them" WARN path.
/// Test: itself.
#[test]
fn spawn_managed_on_main_warns_on_concurrent_main_checkout_session() {
    let checkout = std::path::Path::new("/Users/op/projects/writing");
    let other = std::path::Path::new("/Users/op/projects/other");

    // An Active session already rooted at the SAME checkout → detected.
    let mut same = stub_record(None, ManagedSessionState::Active, "tm-writing-01");
    same.cwd = checkout.to_path_buf();
    let found = has_concurrent_main_checkout_session(std::slice::from_ref(&same), checkout)
        .expect("an Active session sharing the exact cwd must be detected");
    assert_eq!(
        found.tmux_name, "tm-writing-01",
        "the detector must return the colliding record so the caller can name it"
    );

    // A DIFFERENT checkout path → no collision.
    assert!(
        has_concurrent_main_checkout_session(std::slice::from_ref(&same), other).is_none(),
        "a session on a different checkout must never collide"
    );

    // Same path but NOT Active (e.g. Stopped) → no collision.
    let mut stopped = stub_record(None, ManagedSessionState::Stopped, "tm-writing-02");
    stopped.cwd = checkout.to_path_buf();
    assert!(
        has_concurrent_main_checkout_session(std::slice::from_ref(&stopped), checkout).is_none(),
        "a non-Active session on the same checkout must not count as a live collision"
    );

    // Empty set → no collision.
    assert!(
        has_concurrent_main_checkout_session(&[], checkout).is_none(),
        "no sessions means no collision"
    );
}

// ── #10988: a new session reactivates its decommissioned project ────────────

/// Guards and directories one decommission-spawn test holds until it ends.
struct WidgetFixture {
    state: Arc<DaemonState>,
    checkout: std::path::PathBuf,
    _dirs: [tempfile::TempDir; 3],
    _home: HomeGuard,
    _root: crate::core::trusty_tools_config::WorkspaceRootEnv,
}

/// A GitHub checkout AT the managed path, so the launch-on-main route runs
/// there without cloning, and a daemon whose registry holds `widget`
/// (`acme/widget`) marked decommissioned.
async fn decommissioned_widget_on_main() -> WidgetFixture {
    let home = tempfile::TempDir::new().expect("tmp home");
    let home_guard = set_home(home.path());
    let root = tempfile::TempDir::new().expect("workspace root");
    let root_guard = crate::core::trusty_tools_config::WorkspaceRootEnv::pin(root.path());
    let checkout = crate::core::repo_paths::base_clone_path("acme", "widget");
    std::fs::create_dir_all(&checkout).expect("checkout dir");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", "https://github.com/acme/widget"][..],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(args)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?}");
    }
    let data = tempfile::TempDir::new().expect("data root");
    let state = Arc::new(DaemonState::with_root_isolated_managed(data.path().to_path_buf()).await);
    let registry = state.project_registry().await;
    registry
        .seed_from_config(&[crate::core::trusty_tools_config::ProjectConfig {
            name: "widget".into(),
            repo_url: "https://github.com/acme/widget".into(),
            ..Default::default()
        }])
        .await;
    registry
        .mark_decommissioned("widget", chrono::Utc::now())
        .await
        .expect("mark");
    WidgetFixture {
        state,
        checkout,
        _dirs: [home, root, data],
        _home: home_guard,
        _root: root_guard,
    }
}

fn on_main_params(checkout: &std::path::Path) -> SpawnParams {
    SpawnParams {
        repo_url: checkout.to_string_lossy().into_owned(),
        git_ref: "main".into(),
        task: String::new(),
        name_hint: None,
        runtime: None,
        ephemeral: Some(true),
        mcp_initiated: false,
        inject_task: None,
        deliverable_id: None,
        force_new: true,
        worktree: false,
        claude_sandbox: false,
    }
}

/// #10988 criterion 1: a new session on the default launch-on-main route
/// (#5274) clears the project's decommissioned state.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_launch_on_main_spawn_reactivates_a_decommissioned_project() {
    let fx = decommissioned_widget_on_main().await;
    let params = on_main_params(&fx.checkout);
    let record = spawn_managed(&fx.state, ManagedSessionId::new(), params)
        .await
        .expect("launch-on-main spawn");
    assert_eq!(record.cwd, fx.checkout, "the launch-on-main route ran");
    let widget = fx.state.project_registry().await.get("widget").await;
    assert!(
        !widget.expect("get").is_decommissioned(),
        "a new launch-on-main session left the project decommissioned"
    );
}

/// #10988: a registry the spawn cannot read when it clears the state is an
/// error the caller sees, not a `warn!` behind a successful spawn.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_reports_a_failed_reactivation() {
    let fx = decommissioned_widget_on_main().await;
    let dir = crate::project::registry_data_dir_under(fx.state.framework_root());
    std::fs::write(dir.join("projects.json"), "{ not json").expect("corrupt projects.json");
    let params = on_main_params(&fx.checkout);
    let err = spawn_managed(&fx.state, ManagedSessionId::new(), params)
        .await
        .expect_err("a failed reactivation must reach the caller");
    assert!(err.contains("still reads decommissioned"), "{err}");
}

/// #12077 AC3 Fail-Open Check: a spawn that opted in to the sandbox while the
/// daemon's env lacks `TM_WORKSPACE_TMUX=1` is refused naming the workspace
/// server, before any tmux session or record exists.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_opted_in_without_workspace_tmux_creates_no_session_12077() {
    use crate::secret_source::test_env::EnvVarGuard;
    let key = crate::session_manager::launch_server::WORKSPACE_TMUX_ENV;
    let _env = EnvVarGuard::unset(key);
    let fx = decommissioned_widget_on_main().await;
    let mut params = on_main_params(&fx.checkout);
    params.claude_sandbox = true;
    let err = spawn_managed(&fx.state, ManagedSessionId::new(), params)
        .await
        .expect_err("an opt-in off the workspace server is refused");
    let server = crate::session_manager::launch_server::server_name_for(&fx.checkout);
    assert!(err.contains("TM_WORKSPACE_TMUX"), "{err}");
    assert!(err.contains(&server), "{err}");
    let sessions = fx.state.session_manager().await.list().await;
    assert!(sessions.is_empty(), "a session was created: {sessions:?}");
}

/// #12077 AC3 Fail-Open Check: with `TM_WORKSPACE_TMUX=1` but a tmux driver
/// that has no socket directory (so cannot reach the workspace server), an
/// opted-in spawn is refused naming the workspace server and the reason,
/// before any tmux session, worktree or record exists.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_opted_in_off_a_reachable_workspace_server_creates_nothing_12077() {
    use crate::secret_source::test_env::EnvVarGuard;
    let _creds = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let key = crate::session_manager::launch_server::WORKSPACE_TMUX_ENV;
    let _env = EnvVarGuard::set(key, "1");
    let fx = decommissioned_widget_on_main().await;
    let mut params = on_main_params(&fx.checkout);
    params.claude_sandbox = true;
    let err = spawn_managed(&fx.state, ManagedSessionId::new(), params)
        .await
        .expect_err("an opt-in that cannot reach its workspace server is refused");
    let server = crate::session_manager::launch_server::server_name_for(&fx.checkout);
    assert!(err.contains(&server), "{err}");
    assert!(err.contains("no socket directory"), "{err}");
    let sessions = fx.state.session_manager().await.list().await;
    assert!(sessions.is_empty(), "a session was created: {sessions:?}");
    let worktrees = fx.checkout.join(".claude").join("worktrees");
    assert!(!worktrees.exists(), "a worktree was created");
}

/// Spawn against a trusty-search answering `search`, whose restore fails. The
/// one session runs; answers the route's error.
async fn spawn_with_failed_restore(
    search: crate::session_manager::index_shutdown::tests::Answer,
) -> String {
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    let _claude = crate::test_support::fake_claude_on_path(); // #7862
    let fx = decommissioned_widget_on_main().await;
    let search = rig(search, healthy_memory()).await;
    let mgr = fx.state.session_manager().await;
    let _ = mgr.index_restore_socket.set(search.search_socket());
    let err = spawn_managed(
        &fx.state,
        ManagedSessionId::new(),
        on_main_params(&fx.checkout),
    )
    .await
    .expect_err("a failed restore is the spawn's error");
    let left = mgr.list().await;
    assert!(
        left.len() == 1 && left[0].state == ManagedSessionState::Active,
        "{err}: {left:?}"
    );
    err
}

/// Why: #14185 — an unpark that queued no reindex was a silent success.
/// What: with no promise either, it is the spawn's error naming the index, and
/// the session keeps running.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_whose_unpark_queued_no_reindex_runs_and_answers_the_error_14185() {
    use crate::session_manager::index_restore::tests::unpark_without_reindex;
    let loading = serde_json::json!({ "error": "index_loading", "reindex_deferred": false });
    let err = spawn_with_failed_restore(unpark_without_reindex(503, loading)).await;
    assert!(err.contains("widget-idx"), "{err}");
}

/// Why: #14185 guard — a project map that cannot be read must not cost the
/// operator the session.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_with_an_unreadable_map_runs_and_answers_the_error_14185() {
    use crate::session_manager::index_restore::{METHOD_MAP, tests::unreadable_map};
    let err = spawn_with_failed_restore(unreadable_map()).await;
    assert!(err.contains(METHOD_MAP), "{err}");
}

/// Why: #14185 — `tm session new` shows the warning only if the route answers
/// it.
/// What: the field is set for a promised reindex and a serve-only index, and
/// absent for a running reindex.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_answers_why_the_index_is_not_refreshed_14185() {
    use crate::daemon::rpc::managed::outcome::RouteBody;
    use crate::session_manager::index_restore::tests::tolerated_unparks;
    use crate::session_manager::index_shutdown::tests::{healthy_memory, rig};
    for (arm, answer) in tolerated_unparks() {
        let fx = decommissioned_widget_on_main().await;
        let search = rig(answer, healthy_memory()).await;
        let mgr = fx.state.session_manager().await;
        let _ = mgr.index_restore_socket.set(search.search_socket());
        let request = serde_json::from_value(serde_json::json!({
            "repo_url": fx.checkout, "ref": "main", "task": "",
            "ephemeral": true, "force_new": true,
        }))
        .expect("SpawnRequest");

        let got = super::super::cores::spawn_core(&fx.state, request).await;

        assert_eq!(got.status, 201, "{arm}: {got:?}");
        let RouteBody::Json(body) = got.body else {
            panic!("{arm}: not a JSON answer");
        };
        let warned = body["search_index_warning"].is_string();
        assert_eq!(warned, arm != "running", "{arm}: {body}");
    }
}

/// #14699: an unknown `session_kind` (a typo) is refused with a typed error on
/// every spawn surface, and no session starts. Only a missing kind is `pm`.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_spawn_with_an_unknown_kind_is_refused_and_starts_nothing() {
    use crate::daemon::rpc::managed::outcome::RouteBody;
    let fx = decommissioned_widget_on_main().await;

    // The HTTP route and the socket's `mpm.managed.spawn` (one body).
    let request = serde_json::from_value(serde_json::json!({
        "repo_url": fx.checkout, "ref": "main", "task": "",
        "ephemeral": true, "force_new": true, "session_kind": "workr",
    }))
    .expect("SpawnRequest");
    let got = super::super::cores::spawn_core(&fx.state, request).await;
    assert_eq!(got.status, 400, "{got:?}");
    let RouteBody::Text(body) = got.body else {
        panic!("not a text answer");
    };
    assert!(body.contains("unknown session kind \"workr\""), "{body}");

    // The shared spawn and the MCP `session_new` body.
    let err = super::super::worker_spawn::spawn_managed_with_kind(
        &fx.state,
        ManagedSessionId::new(),
        on_main_params(&fx.checkout),
        Some("workr"),
    )
    .await
    .expect_err("an unknown kind is refused");
    assert!(err.contains("unknown session kind"), "{err}");
    let checkout = fx.checkout.to_string_lossy().into_owned();
    let err = crate::daemon::mcp_session::session_new_with_kind(
        &fx.state,
        &checkout,
        "main",
        "",
        None,
        None,
        Some(true),
        None,
        Some("workr"),
    )
    .await
    .expect_err("an unknown kind is refused on MCP too");
    assert!(err.contains("unknown session kind"), "{err}");

    let sessions = fx.state.session_manager().await.list().await;
    assert!(sessions.is_empty(), "a session was created: {sessions:?}");
}

/// #14843 fix b: a worker spawn on a runtime other than Claude Code is
/// refused with a message that names the runtime, and no session starts:
/// only Claude Code carries the worker sandbox.
/// Red at 86cf7922ad: the worker spawn went ahead on `tcode`.
#[tokio::test]
#[serial_test::serial]
async fn a_worker_on_another_runtime_is_refused_and_starts_nothing_14843() {
    let fx = decommissioned_widget_on_main().await;
    for runtime in ["tcode", "tcode-micro"] {
        let mut params = on_main_params(&fx.checkout);
        params.runtime = Some(runtime.to_owned());
        let id = ManagedSessionId::new();
        let got = super::super::worker_spawn::spawn_managed_with_kind(
            &fx.state,
            id,
            params,
            Some("worker"),
        )
        .await;
        let err = got.expect_err("a non-claude-code worker is refused");
        assert!(
            err.contains("only on the claude-code runtime") && err.contains(runtime),
            "{runtime}: {err}"
        );
        let mgr = fx.state.session_manager().await;
        assert!(
            !mgr.scope().is_worker(&id),
            "{runtime}: a reservation was left"
        );
    }
    let sessions = fx.state.session_manager().await.list().await;
    assert!(sessions.is_empty(), "a session was created: {sessions:?}");
}

/// #14843 (Architect ruling 05:03Z): a worker launch whose sandbox cannot
/// start is not silent: the note lands on the session record, in the
/// summary `tm session ls` renders and in the session JSON; a launch that
/// finds a backend clears it.
/// Red at a7fa726777: the record had no note and nothing was reported.
#[tokio::test]
#[serial_test::serial]
async fn a_worker_launch_with_no_sandbox_backend_is_reported_14843() {
    let fx = decommissioned_widget_on_main().await;
    let mgr = fx.state.session_manager().await;
    let record = crate::session_manager::tests::make_active_test_record("tm-w", "t", "/tmp");
    mgr.store
        .write()
        .await
        .upsert(record.clone())
        .await
        .expect("store");
    let why = "no /usr/bin/sandbox-exec on this host".to_owned();
    super::super::worker_spawn::note_sandbox_enforcement(&mgr, &record.id, Some(why.clone())).await;
    let stored = mgr.get(&record.id).await.expect("record");
    assert_eq!(stored.sandbox_not_enforcing.as_deref(), Some(why.as_str()));
    let summary = super::super::summary::record_to_summary(&stored);
    assert_eq!(summary.sandbox_not_enforcing.as_deref(), Some(why.as_str()));
    let json = super::super::summary::record_to_json(&stored);
    assert_eq!(json["sandbox_not_enforcing"], serde_json::json!(why));
    super::super::worker_spawn::note_sandbox_enforcement(&mgr, &record.id, None).await;
    let cleared = mgr.get(&record.id).await.expect("record");
    assert_eq!(cleared.sandbox_not_enforcing, None);
}
