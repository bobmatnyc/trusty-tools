//! Unit tests for `core::worktree_index`.
//!
//! Why: split into a sibling file (declared `#[path = "worktree_index_tests.rs"]
//! mod tests;`), the crate's convention for production modules.
//!
//! What: pins the
//! worktree vs clone distinction of [`super::is_git_worktree`] against REAL git
//! repositories built in a hermetic temp dir, and the one first build a session
//! worktree gets (#14528). That no other worktree gets one (#10534) is
//! `worktree_creation_registers_no_index` in `base_facet_index_tests.rs`.
//!
//! Test: `cargo test -p trusty-mpm -- core::worktree_index`

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use trusty_common::search_rpc::{
    METHOD_INDEX_CREATE, METHOD_INDEX_REINDEX, METHOD_INDEX_STATUS, METHOD_INDEXES_LIST,
    METHOD_PROJECT_OPEN,
};

use crate::secret_source::test_env::EnvVarGuard;
use crate::uds_mock::{BlockingMockDaemon, MockFuture, RpcError};

/// Run `git <args>` inside `dir`, returning whether it succeeded.
fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Build a real git repository with one commit, or `None` when git is
/// unavailable / unusable in this environment (CI sandboxes without a git
/// identity), so the tests skip rather than fail spuriously.
fn init_repo(base: &Path) -> Option<()> {
    std::fs::create_dir_all(base).ok()?;
    if !git_ok(base, &["init", "--initial-branch=main"]) {
        return None;
    }
    let _ = git_ok(base, &["config", "user.email", "ci@test.invalid"]);
    let _ = git_ok(base, &["config", "user.name", "CI"]);
    std::fs::write(base.join("README.md"), "# fixture\n").ok()?;
    if !git_ok(base, &["add", "."]) {
        return None;
    }
    if !git_ok(base, &["commit", "-m", "seed"]) {
        return None;
    }
    Some(())
}

/// A base clone plus one worktree cut from it, both under a hermetic temp dir.
struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    worktree: PathBuf,
}

fn fixture(worktree_name: &str) -> Option<Fixture> {
    let dir = crate::test_support::hermetic_temp_dir();
    let base = dir.path().join("base-repo");
    init_repo(&base)?;
    let worktree = dir.path().join(worktree_name);
    if !git_ok(
        &base,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            worktree.to_str().expect("utf8 path"),
        ],
    ) {
        return None;
    }
    Some(Fixture {
        _dir: dir,
        base,
        worktree,
    })
}

/// `is_git_worktree` distinguishes the two on-disk shapes.
///
/// Why (regression): relaxing the check from "`.git` is a FILE" to "`.git`
/// EXISTS" would make every plain clone read as a worktree.
/// Test: this test.
#[test]
fn is_git_worktree_matches_git_on_disk_shapes() {
    let Some(fx) = fixture("feat-shapes") else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    assert!(
        super::is_git_worktree(&fx.worktree),
        "worktree: .git is a file"
    );
    assert!(
        !super::is_git_worktree(&fx.base),
        "clone: .git is a directory"
    );
}

/// Every `(method, params)` a [`fake_search`] was asked.
type Calls = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// A trusty-search stand-in: `indexed` says whether it has an index at every
/// root; a create gives it an empty one. Points this process at itself; the
/// caller is `#[serial]`.
fn fake_search(dir: &Path, indexed: bool) -> (Calls, BlockingMockDaemon, [EnvVarGuard; 2]) {
    let socket = dir.join("s.sock");
    let calls = Calls::default();
    let log = Arc::clone(&calls);
    let has_index = Arc::new(Mutex::new(indexed));
    let daemon =
        crate::uds_mock::spawn_blocking_at(socket.clone(), move |method, params| -> MockFuture {
            let mut has = has_index.lock().expect("lock");
            let answer = match method {
                METHOD_PROJECT_OPEN if *has => Ok(serde_json::json!({
                    "index_id": "wt", "root_path": params["root"],
                    "status": {
                        "status": "ready", "chunk_count": 9,
                        "last_indexed": chrono::Utc::now().to_rfc3339(),
                    },
                })),
                METHOD_PROJECT_OPEN => Err(RpcError::new(-32004, "no index at this root")
                    .with_data(serde_json::json!({ "error": "project_not_indexed" }))),
                METHOD_INDEX_CREATE => {
                    *has = true;
                    Ok(serde_json::json!({ "id": params["id"], "created": true }))
                }
                METHOD_INDEX_STATUS => {
                    Ok(serde_json::json!({ "status": "ready", "chunk_count": 0 }))
                }
                _ => Ok(serde_json::json!({ "queued": true })),
            };
            log.lock().expect("lock").push((method.to_string(), params));
            Box::pin(async move { answer })
        });
    let env = [
        EnvVarGuard::set(trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV, &socket),
        EnvVarGuard::set(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
    ];
    (calls, daemon, env)
}

/// How often `method` was asked.
fn asked(calls: &Calls, method: &str) -> usize {
    let calls = calls.lock().expect("lock");
    calls.iter().filter(|(m, _)| m == method).count()
}

/// Why: #14528 — a session start builds nothing, so tm builds the index of a
/// worktree it makes for a session, once.
/// What: drives `create_session_worktree_recorded`, the one seam of the daemon
/// and `tm launch`, then starts a session in the tree.
/// Test: this test. On the old code the creation sends nothing.
#[test]
#[serial_test::serial]
fn a_session_worktree_gets_one_first_build_14528() {
    use crate::core::disk_usage_guard::{DiskGate, MeasuredMount};
    use crate::core::worktree_ledger::{Origin, WorktreeLedger};
    use crate::daemon::managed_routes::inproject::create_session_worktree_recorded;
    let _env = crate::core::trusty_tools_config::env_test_lock();
    let Some(fx) = fixture("feat-first-build") else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    let dir = tempfile::tempdir().expect("socket dir");
    let (calls, _daemon, _guards) = fake_search(dir.path(), false);

    // An empty disk: a pinned `None` is the refused, unmeasurable case.
    let disk = DiskGate::Pinned(Some(MeasuredMount {
        mount_point: "/fixture-mount".to_string(),
        usage_pct: 0.0,
        bytes: None,
    }));
    let made = create_session_worktree_recorded(
        &fx.base,
        "tm-first-build-01",
        &crate::session_manager::ManagedSessionId::new(),
        &disk,
        &WorktreeLedger::under_home(dir.path()),
        Origin::TmDaemon,
    )
    .expect("the worktree is made");
    let _ = crate::core::session_launch::open_session_index(&made);

    assert_eq!(asked(&calls, METHOD_INDEX_CREATE), 1, "{calls:?}");
    assert_eq!(asked(&calls, METHOD_INDEX_REINDEX), 1, "{calls:?}");
    let calls = calls.lock().expect("lock");
    let create = calls.iter().find(|(m, _)| m == METHOD_INDEX_CREATE);
    let params = &create.expect("one create").1;
    let root = params["root_path"].as_str().unwrap_or_default();
    assert!(
        trusty_common::identifies_same_path(Path::new(root), &made),
        "{params}"
    );
    assert_eq!(params["skip_vector"], true, "{params}");
}

/// Why: #14528 — an index that exists is never built again, and a daemon that
/// is down is reported with the command.
/// Test: this test.
#[test]
#[serial_test::serial]
fn a_worktree_whose_index_exists_is_not_built_again_14528() {
    let Some(fx) = fixture("feat-has-index") else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    let dir = tempfile::tempdir().expect("socket dir");
    let (calls, _daemon, _guards) = fake_search(dir.path(), true);
    let told = super::build_session_worktree_index(&fx.worktree);
    assert_eq!(told, None);
    assert_eq!(calls.lock().expect("lock").len(), 1, "one open: {calls:?}");

    let _down = EnvVarGuard::set(
        trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
        dir.path().join("none.sock"),
    );
    let told = super::build_session_worktree_index(&fx.worktree);
    assert!(
        told.as_deref()
            .is_some_and(|t| t.contains("not running") && t.contains("`trusty-search index ")),
        "{told:?}"
    );
}

/// Why: #14528 — with a daemon that has no open call, a worktree session whose
/// index is not loaded stayed unpinned, and `serve` then took the index of the
/// base checkout.
/// What: the list shape of trusty-search 1.2.3: the base checkout loaded, the
/// worktree under `parked` with no reason. The session's environment names the
/// worktree's own index, and neither the start nor the worktree step asks for
/// anything but the list.
/// Test: this test.
#[test]
#[serial_test::serial]
fn a_worktree_session_is_pinned_to_its_own_unloaded_index_14528() {
    let fx = fixture("feat-unloaded").expect("a git repository with a worktree");
    let dir = tempfile::tempdir().expect("socket dir");
    let socket = dir.path().join("s.sock");
    let list = serde_json::json!({
        "indexes": [{ "id": "base", "root_path": fx.base }],
        "parked": [
            { "id": "another", "root_path": "/nonexistent/other", "root_state": "orphaned" },
            { "id": "own", "root_path": fx.worktree, "root_state": "present" },
        ],
    });
    let calls = Calls::default();
    let log = Arc::clone(&calls);
    let _daemon =
        crate::uds_mock::spawn_blocking_at(socket.clone(), move |method, params| -> MockFuture {
            log.lock().expect("lock").push((method.to_string(), params));
            let answer = match method {
                METHOD_INDEXES_LIST => Ok(list.clone()),
                _ => Err(RpcError::new(-32601, "method not found")),
            };
            Box::pin(async move { answer })
        });
    let _env = [
        EnvVarGuard::set(trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV, &socket),
        EnvVarGuard::set(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
    ];
    let manifest = fx.worktree.join(".trusty-mpm/framework");
    std::fs::create_dir_all(&manifest).expect("manifest dir");
    std::fs::write(
        manifest.join("manifest.toml"),
        "[mcp]\ntrusty_memory = false\n",
    )
    .expect("manifest");

    let fw = crate::core::paths::FrameworkPaths::under(dir.path());
    let env = crate::core::mcp_session_env::session_mcp_env_with(&fw, &fx.worktree, None);
    let pinned = env
        .iter()
        .find(|(name, _)| name == crate::core::mcp_session_env::SEARCH_INDEX_ENV)
        .map(|(_, id)| id.as_str());
    assert_eq!(pinned, Some("own"), "{env:?}");

    let told = super::build_session_worktree_index(&fx.worktree);
    assert_eq!(told, None, "an unloaded index is no problem to repair");
    let calls = calls.lock().expect("lock");
    let methods: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
    let read = [METHOD_PROJECT_OPEN, METHOD_INDEXES_LIST];
    assert_eq!(methods, [read, read].concat(), "nothing loads or builds");
}
