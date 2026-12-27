//! Unit tests for `core::base_facet_index` (#5069).
//!
//! Why: split into a sibling file (declared `#[path = "base_facet_index_tests.rs"]
//! mod tests;`) so `base_facet_index.rs` stays under the 500-SLOC production cap,
//! mirroring `worktree_index_tests.rs`.
//!
//! What: drives [`super::base_checkout_of`] against REAL git worktrees
//! built in a hermetic temp dir, so the worktree→base-checkout resolution is
//! proven against git's actual on-disk `gitdir:` pointer rather than a
//! hand-written stand-in. The two tests that watch the wire stand up their own
//! mock daemon and point discovery at it.
//!
//! Test: `cargo test -p trusty-mpm -- core::base_facet_index`

use std::path::{Path, PathBuf};
use std::process::Command;

use super::base_checkout_of;

/// Set an env var for the duration of a `#[serial]` test, restoring it on drop.
///
/// Why: the fake-daemon tests redirect daemon discovery and opt out of the
/// #4255 write suppression, and a panic between set and restore would leak
/// process-global state into sibling serial tests.
/// What: snapshots the prior value, sets the new one, restores in `Drop`.
/// Test: used by [`point_discovery_at`].
struct EnvVarGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        // SAFETY: every test using this guard is tagged `#[serial]`, so no other
        // thread races the set/restore. Restore happens in `Drop`.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: see `set` — serialized by `#[serial]`.
        unsafe {
            match self.prev.take() {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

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
/// unavailable in this environment so the tests skip rather than fail.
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

fn fixture() -> Option<Fixture> {
    let dir = crate::test_support::hermetic_temp_dir();
    let base = dir.path().join("base-repo");
    init_repo(&base)?;
    let worktree = dir.path().join("feature-wt");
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
    // git records the CANONICAL repository path in the worktree's `gitdir:`
    // pointer, and on macOS the temp dir reaches it through the `/tmp` →
    // `/private/tmp` symlink. Canonicalising the fixture's own paths keeps the
    // assertions about which facet was chosen, not about which spelling of the
    // same directory each side happened to hold.
    Some(Fixture {
        base: base.canonicalize().ok()?,
        worktree: worktree.canonicalize().ok()?,
        _dir: dir,
    })
}

/// git's own `gitdir:` pointer resolves back to the primary checkout.
///
/// Why: everything else in this module is downstream of getting this path
/// right, and the pointer format is git's, not ours — asserting it against a
/// hand-written `.git` file would only prove our parser agrees with our fixture.
/// Test: this test.
#[test]
fn resolves_the_base_checkout_of_a_real_worktree() {
    let Some(fx) = fixture() else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    assert_eq!(
        base_checkout_of(&fx.worktree),
        Some(fx.base.clone()),
        "a worktree's gitdir pointer must lead back to the checkout it was cut from"
    );
}

/// A stale `gitdir:` pointer resolves to nothing.
///
/// Why: a wrong base checkout would keep another tree's index loaded.
/// What: a `.git` file whose pointer names a repository that does not exist. The
/// tail parses as a worktree pointer, so only the primary-checkout check can
/// reject it.
/// Test: this test.
#[test]
fn an_unresolvable_gitdir_pointer_resolves_to_nothing() {
    let dir = crate::test_support::hermetic_temp_dir();
    let wt = dir.path().join("orphan-wt");
    std::fs::create_dir_all(&wt).expect("mkdir");
    std::fs::write(
        wt.join(".git"),
        "gitdir: /nonexistent-5069/base/.git/worktrees/orphan-wt\n",
    )
    .expect("write gitlink");

    assert_eq!(base_checkout_of(&wt), None);
}

/// A `gitdir:` pointer outside a `worktrees/` directory resolves to nothing.
///
/// Why: a submodule's `.git` is also a FILE, and its pointer names
/// `<common>/modules/<name>`. Stripping two components blindly would hand back
/// the superproject. The `worktrees` tail check is
/// what separates the two shapes.
/// Test: this test.
#[test]
fn gitdir_outside_a_worktrees_directory_resolves_to_nothing() {
    let dir = crate::test_support::hermetic_temp_dir();
    let base = dir.path().join("super");
    std::fs::create_dir_all(base.join(".git")).expect("mkdir .git");
    let sub = base.join("vendor").join("dep");
    std::fs::create_dir_all(&sub).expect("mkdir sub");
    std::fs::write(
        sub.join(".git"),
        format!("gitdir: {}/.git/modules/dep\n", base.display()),
    )
    .expect("write gitlink");

    assert_eq!(base_checkout_of(&sub), None);
}

/// Each `(method, params)` a [`fake_daemon`] was asked.
type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>>;

/// A trusty-search stand-in on a Unix socket that records every call (#7237).
///
/// What: binds a mock daemon at `<socket_dir>/s.sock` and answers every method
/// `{}`. The daemon stops when the returned handle drops.
/// Test: used by `a_worktree_session_start_creates_and_reindexes_nothing`,
/// `worktree_creation_registers_no_index`.
fn fake_daemon(socket_dir: &Path) -> (PathBuf, Calls, crate::uds_mock::BlockingMockDaemon) {
    let socket = socket_dir.join("s.sock");
    let seen = Calls::default();
    let log = std::sync::Arc::clone(&seen);
    let daemon = crate::uds_mock::spawn_blocking_at(socket.clone(), move |method, params| {
        log.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((method.to_string(), params));
        Box::pin(async move { Ok(serde_json::json!({})) })
    });
    (socket, seen, daemon)
}

/// Watch `seen` for `watch` and fail on any call but an open, or on a call
/// naming a root outside `allowed`.
fn assert_only_opens(seen: &Calls, allowed: &Path, watch: std::time::Duration) {
    let deadline = std::time::Instant::now() + watch;
    while std::time::Instant::now() < deadline {
        for (method, params) in seen.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            assert_eq!(
                method,
                trusty_common::search_rpc::METHOD_PROJECT_OPEN,
                "only an open may be sent (#14528); got {params:?}"
            );
            let root = params["root"].as_str().unwrap_or_default();
            assert_eq!(Path::new(root), allowed, "another project's root was named");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Redirect daemon discovery at `socket` and opt out of the #4255 suppression.
///
/// Why: all three env vars are process-global, so every caller is `#[serial]`,
/// and returning the guards keeps them alive for the caller's whole body.
/// What: sets `TRUSTY_SEARCH_SOCKET` (the client's own override, so the socket
/// can live at a path short enough for `sun_path`), the data-dir override, and
/// the production opt-out. Opting out of the write suppression is safe here
/// precisely because discovery now points at the test's own socket, never the
/// operator's daemon.
/// Test: used by the fake-daemon tests.
fn point_discovery_at(data_dir: &Path, socket: &Path) -> (EnvVarGuard, EnvVarGuard, EnvVarGuard) {
    (
        EnvVarGuard::set(
            trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
            &socket.to_string_lossy(),
        ),
        EnvVarGuard::set(
            trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV,
            &data_dir.to_string_lossy(),
        ),
        EnvVarGuard::set(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1"),
    )
}

/// A session start in a worktree opens that worktree's index and nothing else
/// (#14528).
///
/// Why: launch used to create the worktree's index and, from a detached thread,
/// the base checkout's, and queue a reindex for both.
/// What: drives the real `session_launch::open_session_index`, then watches for
/// 1 s so a detached call is seen too.
/// Test: this test. On the old code the first call is `search.index.create`.
#[test]
#[serial_test::serial]
fn a_worktree_session_start_creates_and_reindexes_nothing() {
    let Some(fx) = fixture() else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    let data_dir = tempfile::tempdir().expect("data dir");
    let socket_dir = tempfile::tempdir().expect("socket dir");
    let (socket, seen, _daemon) = fake_daemon(socket_dir.path());
    let _guards = point_discovery_at(data_dir.path(), &socket);

    let id = crate::core::session_launch::open_session_index(&fx.worktree);

    assert_eq!(id, None, "`{{}}` names no index");
    assert!(!seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    let watch = std::time::Duration::from_secs(1);
    assert_only_opens(&seen, &fx.worktree, watch);
}

/// Creating a worktree registers no trusty-search index by itself (#10534).
///
/// Why (regression): the owner removed the creation-time index path. Before
/// #10534, `create_session_worktree_unchecked` posted two creates from detached
/// threads — the worktree's own BM25+KG index and its base facet. #14528 builds
/// a SESSION worktree's index one level up, in
/// `create_session_worktree_recorded`; see
/// `a_session_worktree_gets_one_first_build_14528`.
/// What: creates a real session worktree through the production function with
/// discovery pointed at the fake daemon and the #4255 suppression lifted, then
/// watches for 3 s — far longer than the detached posts took — and requires no
/// create naming any path under the fixture. Filtering by root keeps a create
/// from an unrelated concurrent test from failing this one.
/// Test: this test.
#[test]
#[serial_test::serial]
fn worktree_creation_registers_no_index() {
    let _env = crate::core::trusty_tools_config::env_test_lock();
    let Some(fx) = fixture() else {
        eprintln!("skipping: git unavailable in this environment");
        return;
    };
    let data_dir = tempfile::tempdir().expect("data dir");
    let socket_dir = tempfile::tempdir().expect("socket dir");
    let (socket, seen, _daemon) = fake_daemon(socket_dir.path());
    let _guards = point_discovery_at(data_dir.path(), &socket);

    let created = crate::daemon::managed_routes::inproject::create_session_worktree_unchecked(
        &fx.base,
        "tm-no-index-01",
        &crate::session_manager::ManagedSessionId::new(),
    )
    .expect("worktree creation must succeed on a real repo");
    assert!(
        created.is_dir(),
        "fixture precondition: the worktree exists"
    );

    let fixture_root = fx.base.parent().expect("base has a parent").to_path_buf();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        let ours: Vec<serde_json::Value> = seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, params)| params)
            .filter(|params| {
                params
                    .get("root_path")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|root| Path::new(root).starts_with(&fixture_root))
            })
            .cloned()
            .collect();
        assert!(
            ours.is_empty(),
            "creating the tree alone must register no index (#10534); got {ours:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
