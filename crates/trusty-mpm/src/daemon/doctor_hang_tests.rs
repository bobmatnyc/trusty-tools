//! A hermetic environment for `run_doctor` tests, and the #12689 regression:
//! `run_doctor` returns with timeout rows when `git`, `ps` and `tmux` hang.
//!
//! Why (#12689): `run_doctor_with_claims` ran synchronous subprocesses with no
//! bound, so a hung `git rev-parse`, `ps` or `tmux start-server` held the whole
//! battery and every `run_doctor` test with it. Those tests also read the
//! operator's `$HOME`, live sockets and real `gh`.
//! What: [`HermeticDoctorEnv`] points `$HOME` at a temp dir, both sidecar
//! sockets at dead paths, and puts a stub `gh` first on `PATH`. The test below
//! starts the test binary again as a child whose own `PATH` carries warm,
//! hanging `git`/`ps`/`tmux` stubs, and holds `run_doctor` there to 20 s.
//! Each stub records its pid, and a stub still running once the child exited
//! fails the test: a probe that returned on time but never killed its child.
//! The per-site tests below run one row the same way.
//! Test: `run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689`,
//! `run_doctor_in_a_rust_project_returns_timeout_rows_when_git_hangs_12689`,
//! `run_doctor_produces_eighty_five_checks`, `gh_account_row_kills_a_hung_gh_12689`,
//! `worktree_disk_row_kills_a_hung_git_12689`,
//! `effective_remote_urls_kills_a_hung_git_12689`,
//! `session_names_row_kills_a_hung_default_server_tmux_12689`,
//! `session_names_row_kills_a_hung_ps_12689`.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::core::doctor::CheckStatus;
use crate::secret_source::test_env::EnvVarGuard;
use crate::session_manager::ManagedError;

/// A `run_doctor` environment that reaches nothing on the host (#12689).
///
/// Why: a doctor test that reads the real `$HOME`, dials the live daemons or
/// runs the real `gh` depends on the host and can hang on it.
/// What: `$HOME` is a temp dir, `TRUSTY_SEARCH_SOCKET` and
/// `TRUSTY_MEMORY_SOCKET` name sockets nothing listens on, and a stub directory
/// is first on `PATH` holding a `gh` that fails at once. Every variable is restored on
/// drop. Callers are `#[serial]` and `#[serial(search_socket)]`, because this
/// writes `$HOME`, `PATH` and the search socket override.
/// Test: `run_doctor_produces_eighty_five_checks`,
/// `doctor_endpoint_returns_report`.
pub(crate) struct HermeticDoctorEnv {
    /// Restores the environment; dropped before the directory.
    _guards: Vec<EnvVarGuard>,
    /// Owns the temp home, stubs and dead socket paths.
    _dir: tempfile::TempDir,
}

impl HermeticDoctorEnv {
    /// Enter the hermetic environment.
    pub(crate) fn enter() -> Self {
        let dir = crate::test_support::hermetic_temp_dir();
        let (home, bin) = (dir.path().join("home"), dir.path().join("bin"));
        std::fs::create_dir_all(&home).expect("temp home");
        std::fs::create_dir_all(&bin).expect("stub bin dir");
        write_warm_stub(&bin.join("gh"), "#!/bin/sh\nexit 1\n");
        let path = match std::env::var_os("PATH") {
            Some(old) => {
                let mut dirs = vec![bin.clone()];
                dirs.extend(std::env::split_paths(&old));
                std::env::join_paths(dirs).expect("PATH")
            }
            None => bin.clone().into_os_string(),
        };
        let guards = vec![
            EnvVarGuard::set("HOME", &home),
            EnvVarGuard::set("PATH", path),
            EnvVarGuard::set(
                crate::daemon::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
                dir.path().join("no-search.sock"),
            ),
            EnvVarGuard::set(
                trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
                dir.path().join("no-memory.sock"),
            ),
        ];
        Self {
            _guards: guards,
            _dir: dir,
        }
    }
}

/// Write an executable stub and run it once with `TM_12689_WARM=1` set.
///
/// Why (#12689): the host can stall the FIRST exec of a freshly written script
/// for seconds; a warm stub keeps that stall out of what the test measures.
fn write_warm_stub(path: &Path, script: &str) {
    trusty_common::exec_stub::write_executable(path, script).expect("write stub");
    let warmed = std::process::Command::new(path)
        .env("TM_12689_WARM", "1")
        .status()
        .expect("warm the stub");
    let _ = warmed;
}

/// Set in a child process a hung-battery test starts, which runs the battery
/// instead of starting another child.
const CHILD_ENV: &str = "TM_12689_DOCTOR_CHILD";

/// The project directory the child passes to `run_doctor`, when set.
const PROJECT_ENV: &str = "TM_12689_DOCTOR_PROJECT";

/// The repos root the child passes to `run_doctor`, when set.
const REPOS_ENV: &str = "TM_12689_DOCTOR_REPOS";

/// #12689 regression (Fail-Open Check): with warm `git`, `ps` and `tmux` that
/// hang first on `PATH`, `run_doctor` returns within 20 s, and the rows whose
/// probe hung read as not known, never `Ok`. Red on origin/main c6b22b6f02,
/// where the unbounded `git rev-parse` held the battery.
///
/// The test binary starts itself again as a child with its own `PATH` and
/// `$HOME`, so the hanging stubs never reach a sibling test in this process.
#[test]
fn run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689() {
    hung_battery_test(
        "daemon::doctor::hang_tests::run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689",
        false,
        false,
    );
}

/// #12689 regression (Fail-Open Check): the same, with a project directory
/// holding `.git` and a repos root holding a base clone past the worktree
/// threshold, so `git ls-files` and `git config` spawn under the hanging stubs
/// too and their rows read `Unknown`. The `push_guard` and `owner_config` rows
/// spawn `git` there too; red on 8651e6338f, where both ran it unbounded.
#[test]
fn run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689() {
    hung_battery_test(
        "daemon::doctor::hang_tests::run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689",
        true,
        false,
    );
}

/// #12689 regression (Fail-Open Check): the same in a Rust project (a
/// `Cargo.toml` beside `.git`), so `rust_build_env` reads `origin` under the
/// hanging `git` too. Its blocking task must end at the probe budget, so the
/// runtime's drop stays under 5 s, and the row reads `Unknown`.
#[test]
fn run_doctor_in_a_rust_project_returns_timeout_rows_when_git_hangs_12689() {
    hung_battery_test(
        "daemon::doctor::hang_tests::run_doctor_in_a_rust_project_returns_timeout_rows_when_git_hangs_12689",
        true,
        true,
    );
}

/// The parent's half: build the stubs and fixtures, then start the child.
///
/// What: in the child, run [`hung_battery_in_this_process`]. In the parent,
/// [`run_in_hung_child`] with a project directory and a repos root when
/// `in_project` is set.
fn hung_battery_test(test_name: &str, in_project: bool, rust: bool) {
    if in_hung_child() {
        return hung_battery_in_this_process(in_project, rust);
    }
    run_in_hung_child(test_name, &["git", "ps", "tmux"], |dir, child| {
        if in_project {
            write_project_fixture(dir, rust, child);
        }
    });
}

/// Whether this process is the child a hung-stub test started.
fn in_hung_child() -> bool {
    std::env::var_os(CHILD_ENV).is_some()
}

/// Write a project with `.git` (and a `Cargo.toml` when `rust`) and a repos
/// root holding a base clone with five worktree directories, and name both
/// to the child.
fn write_project_fixture(dir: &Path, rust: bool, child: &mut std::process::Command) {
    let project = dir.join("project");
    std::fs::create_dir_all(project.join(".git")).expect("project .git");
    if rust {
        let manifest = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";
        std::fs::write(project.join("Cargo.toml"), manifest).expect("Cargo.toml");
    }
    let base = dir.join("repos").join("owner").join("repo");
    std::fs::create_dir_all(base.join(".git")).expect("base clone .git");
    for n in 0..5 {
        std::fs::create_dir_all(base.join(".worktrees").join(format!("w{n}"))).expect("tree");
    }
    child
        .env(PROJECT_ENV, &project)
        .env(REPOS_ENV, dir.join("repos"));
}

/// Start this test binary on `test_name` as a child whose `PATH` begins with
/// warm stubs that hang, then require that it passed and left no stub running
/// (#12689).
///
/// What: each name in `hanging` gets a stub that logs its argv, records its
/// pid and `exec`s `sleep 30`; a `gh` not in `hanging` fails at once. The
/// child gets a temp `$HOME`, dead sidecar sockets and whatever `fixtures`
/// adds, and is waited on for at most 60 s. A stub pid still alive after the
/// child exited is a child some probe started and never killed.
fn run_in_hung_child(
    test_name: &str,
    hanging: &[&str],
    fixtures: impl FnOnce(&Path, &mut std::process::Command),
) {
    let dir = crate::test_support::hermetic_temp_dir();
    let (home, bin) = (dir.path().join("home"), dir.path().join("bin"));
    std::fs::create_dir_all(&home).expect("temp home");
    std::fs::create_dir_all(&bin).expect("stub bin dir");
    let (log, pids) = (dir.path().join("calls.log"), dir.path().join("pids"));
    if !hanging.contains(&"gh") {
        write_warm_stub(&bin.join("gh"), "#!/bin/sh\nexit 1\n");
    }
    for name in hanging {
        let script = format!(
            "#!/bin/sh\n[ -n \"$TM_12689_WARM\" ] && exit 0\n\
             echo \"{name} $*\" >> '{}'\necho $$ >> '{}'\nexec sleep 30\n",
            log.display(),
            pids.display()
        );
        write_warm_stub(&bin.join(name), &script);
    }
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));

    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env("HOME", &home)
        .env("PATH", std::env::join_paths(path).expect("PATH"))
        .env(
            crate::daemon::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
            dir.path().join("no-search.sock"),
        )
        .env(
            trusty_common::memory_rpc::TRUSTY_MEMORY_SOCKET_ENV,
            dir.path().join("no-memory.sock"),
        );
    fixtures(dir.path(), &mut child);
    let out = crate::core::bounded_proc::run_bounded(child, Duration::from_secs(60));
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    let left = surviving_pids(&pids);
    let out = out.unwrap_or_else(|e| panic!("the doctor child {e} (60 s); calls:\n{calls}"));
    assert!(
        out.status.success(),
        "the doctor child failed: {}\n{}\ncalls:\n{calls}",
        out.stdout,
        out.stderr
    );
    assert!(!calls.is_empty(), "no stub ran, so nothing hung");
    assert!(
        left.is_empty(),
        "stub children still running after the child exited (never killed): {left:?}\n\
         calls:\n{calls}"
    );
}

/// The pids recorded one per line in `file` that are still alive (#12689).
///
/// What: polls for up to 2 s, since a killed stub reparented to `launchd` or
/// `init` is reaped there a moment later; every survivor is then SIGKILLed so
/// no `sleep` outlives the test, and returned.
pub(crate) fn surviving_pids(file: &Path) -> Vec<i32> {
    let recorded: Vec<i32> = std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    // SAFETY: `kill(pid, 0)` sends no signal; it only asks whether the pid exists.
    let alive = |pid: &i32| unsafe { libc::kill(*pid, 0) == 0 };
    let deadline = Instant::now() + Duration::from_secs(2);
    while recorded.iter().any(alive) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let left: Vec<i32> = recorded.into_iter().filter(alive).collect();
    for pid in &left {
        // SAFETY: `pid` was written by a stub this test started.
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
    left
}

/// The child's half: run the battery with the hanging stubs on `PATH`.
///
/// What: `run_doctor` on its own runtime, on its own thread, so the guard
/// here can fire even when the battery blocks its runtime thread. The runtime
/// drop is timed too: a hung child no one killed would hold it. Every row
/// whose subprocess hung must read `Unknown`.
fn hung_battery_in_this_process(in_project: bool, rust: bool) {
    let project = std::env::var_os(PROJECT_ENV).map(std::path::PathBuf::from);
    let repos = std::env::var_os(REPOS_ENV).map(std::path::PathBuf::from);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let started = Instant::now();
        let report = runtime.block_on(super::run_doctor(
            project.as_deref(),
            repos.as_deref(),
            &[],
            None,
        ));
        let took = started.elapsed();
        drop(runtime);
        let _ = tx.send((report, took, started.elapsed() - took));
    });
    let (report, took, shutdown) = rx
        .recv_timeout(Duration::from_secs(50))
        .expect("run_doctor hung past 50 s");
    assert!(took < Duration::from_secs(20), "took {took:?}");
    assert!(shutdown < Duration::from_secs(5), "shutdown {shutdown:?}");
    let mut hung = vec!["maintenance_processes", "output_style"];
    if in_project {
        // #12689: `push_guard` (`git config`, `git rev-parse` in the push
        // guard) and `owner_config` (`harness_root`, then `git_origin`).
        hung.extend([
            "scaffold_tracking",
            "maintenance_config",
            "push_guard",
            "owner_config",
            // #12689: its survey thread is a doctor row; the hung registry
            // scan is `Unknown`, not "no worktrees".
            "worktree_disk",
        ]);
    }
    if rust {
        hung.push("rust_build_env");
    }
    if cfg!(target_os = "macos") {
        hung.push("tmux_priority");
    }
    for name in hung {
        let row = report
            .checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no `{name}` row"));
        assert_eq!(row.status, CheckStatus::Unknown, "{name}: {}", row.message);
    }
}

/// #12689 regression (Fail-Open Check): with a hanging `gh` first on `PATH`,
/// the `gh_account` row is `Unknown` within its `gh` bound and the `gh` it
/// started is killed. Red on 2b35f89176, where the probe's thread abandoned
/// the child: the row read `Warn` and the `gh` kept running.
#[test]
fn gh_account_row_kills_a_hung_gh_12689() {
    if in_hung_child() {
        let started = Instant::now();
        let row = block_on(super::doctor_gh_account::check_gh_account());
        let took = started.elapsed();
        let bound = crate::core::gh_account::GH_DOCTOR_TIMEOUT + Duration::from_secs(2);
        assert!(took < bound, "took {took:?}");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        return;
    }
    run_in_hung_child(
        "daemon::doctor::hang_tests::gh_account_row_kills_a_hung_gh_12689",
        &["gh"],
        |_, _| {},
    );
}

/// #12689 regression (Fail-Open Check): with a hanging `git` first on `PATH`,
/// the `worktree_disk` row is `Unknown` before the row timer fires, and every
/// `git` its survey started is killed. Red on 2b35f89176, where the survey
/// thread was no doctor row: a hung registry scan read as "no worktrees".
#[test]
fn worktree_disk_row_kills_a_hung_git_12689() {
    if in_hung_child() {
        let repos = std::env::var_os(REPOS_ENV).map(std::path::PathBuf::from);
        let active = crate::session_manager::worktree_reclaim::LiveClaims::default();
        let started = Instant::now();
        let row = block_on(super::doctor_worktree_disk::check_worktree_disk(
            repos.as_deref(),
            &active,
        ));
        let took = started.elapsed();
        let row_budget = crate::core::doctor_bounded::ROW_BUDGET;
        assert!(took < row_budget, "took {took:?}");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        return;
    }
    run_in_hung_child(
        "daemon::doctor::hang_tests::worktree_disk_row_kills_a_hung_git_12689",
        &["git", "gh"],
        |dir, child| write_project_fixture(dir, false, child),
    );
}

/// #12689 regression: with a hanging `git` first on `PATH`,
/// `git_origin::effective_remote_urls` run as a doctor row answers `Err`
/// within the probe budget, the row is `Unknown`, and the `git` is killed.
/// Red on 2b35f89176, where `git remote get-url` ran with `.output()`.
#[test]
fn effective_remote_urls_kills_a_hung_git_12689() {
    if in_hung_child() {
        let project = std::env::var_os(PROJECT_ENV).map(std::path::PathBuf::from);
        let project = project.expect("project fixture");
        let started = Instant::now();
        let row = crate::core::doctor_bounded::unknown_on_timeout("session_ref", || {
            let urls = crate::core::git_origin::effective_remote_urls(&project, false);
            assert!(urls.is_err(), "{urls:?}");
            crate::core::doctor::DoctorCheck::new("session_ref", CheckStatus::Ok, "read")
        });
        let took = started.elapsed();
        let bound = crate::core::doctor_bounded::GIT_PROBE_BUDGET + Duration::from_secs(2);
        assert!(took < bound, "took {took:?}");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        return;
    }
    run_in_hung_child(
        "daemon::doctor::hang_tests::effective_remote_urls_kills_a_hung_git_12689",
        &["git"],
        |dir, child| write_project_fixture(dir, false, child),
    );
}

/// The file the child's hanging stubs record their pids in.
const PIDS_ENV: &str = "TM_12689_DOCTOR_PIDS";

/// The managed record the `session_names` hang tests seed.
const SESSION: &str = "tm-12689-default";

/// #12689 regression (Fail-Open Check): one managed record on the DEFAULT
/// tmux server, with a hanging `tmux` first on `PATH`. The `session_names`
/// row reaches `claude_pid_on_own_server`'s no-socket arm, reads `Unknown`
/// within the child budget, and the `tmux display-message` it started is
/// killed before the row returns. Red on b7784a682e, where
/// `process::tmux_target_pid_on` waited on that `tmux` through the unbounded
/// `disclaimed_output`: the row ended only at its 8 s timer with the stub
/// still running, and the runtime's drop waited for it.
#[test]
fn session_names_row_kills_a_hung_default_server_tmux_12689() {
    if in_hung_child() {
        return session_names_row_in_this_process();
    }
    run_in_hung_child(
        "daemon::doctor::hang_tests::session_names_row_kills_a_hung_default_server_tmux_12689",
        &["tmux"],
        session_names_fixture,
    );
}

/// #12689 regression (Fail-Open Check): the same with a `tmux` that answers
/// a pane pid no process holds, so the tree walk falls back to `ps` (on Linux
/// too, as `/proc/<pid>` is missing), and a hanging `ps`. Red on b7784a682e,
/// where `process_name_matches` ran `ps` with `.output()` and no bound.
#[test]
fn session_names_row_kills_a_hung_ps_12689() {
    if in_hung_child() {
        return session_names_row_in_this_process();
    }
    run_in_hung_child(
        "daemon::doctor::hang_tests::session_names_row_kills_a_hung_ps_12689",
        &["ps"],
        |dir, child| {
            let tmux = "#!/bin/sh\necho 2147483646\n";
            write_warm_stub(&dir.join("bin").join("tmux"), tmux);
            session_names_fixture(dir, child);
        },
    );
}

/// Name the pid file to the child, and lift the host-state gate so its tmux
/// probe spawns: the child's `$HOME` is a temp dir, and every `tmux` it can
/// reach is a stub on `PATH`.
fn session_names_fixture(dir: &Path, child: &mut std::process::Command) {
    child
        .env(PIDS_ENV, dir.join("pids"))
        .env(crate::core::host_state_gate::ALLOW_HOST_STATE_ENV, "1");
}

/// The default-server half of `RealTmuxDriver`: `pane_claude` is the core
/// probe, which reads the default server through the `tmux` on `PATH`.
struct DefaultServerTmux;

impl crate::session_manager::ManagedTmuxDriver for DefaultServerTmux {
    fn create_session(&self, _n: &str, _w: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn kill_session(&self, _n: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn send_line(&self, _n: &str, _t: &str) -> Result<(), ManagedError> {
        Ok(())
    }
    fn capture(&self, _n: &str, _l: usize) -> Result<String, ManagedError> {
        Ok(String::new())
    }
    fn list_sessions(&self) -> Result<Vec<String>, ManagedError> {
        Ok(vec![SESSION.to_owned()])
    }
    fn pane_claude(&self, name: &str) -> crate::core::process::PaneClaude {
        crate::core::process::pane_claude(name)
    }
}

/// The child's half: run the `session_names` row as `run_doctor` does, over
/// one managed default-server record, and require that it is `Unknown`
/// within [`crate::core::doctor_bounded::CHILD_BUDGET`], that no stub it
/// started is still running when it returns, and that the runtime drops
/// at once.
fn session_names_row_in_this_process() {
    use crate::core::doctor_bounded::{CHILD_BUDGET, bounded};
    let pids = std::env::var_os(PIDS_ENV).map(std::path::PathBuf::from);
    let pids = pids.expect("pid file");
    // #6542: the first resolution starts this process's private default
    // server (through the stub); its cost stays out of what is timed.
    let _ = crate::core::tmux::resolve_tmux_binary();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (row, took) = runtime.block_on(async {
        let dir = crate::test_support::hermetic_temp_dir();
        let tmux = std::sync::Arc::new(DefaultServerTmux);
        let mgr = crate::session_manager::SessionManager::new(dir.path(), tmux)
            .await
            .expect("manager");
        let record = crate::session_manager::tests::make_active_test_record(SESSION, "t", "/tmp");
        assert!(
            record.tmux_socket.is_none(),
            "the record must be on the default server"
        );
        mgr.store.write().await.upsert(record).await.expect("seed");
        let started = Instant::now();
        let check = super::doctor_session_names::check_session_names(&mgr);
        let row = bounded("session_names", check).await;
        (row, started.elapsed())
    });
    // Read before the drop: a task still waiting on its child would hold it.
    let left = surviving_pids(&pids);
    let dropping = Instant::now();
    drop(runtime);
    let shutdown = dropping.elapsed();
    assert!(took < CHILD_BUDGET, "took {took:?}: {}", row.message);
    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
    assert!(
        left.is_empty(),
        "the row returned with its stub running: {left:?}"
    );
    assert!(shutdown < Duration::from_secs(2), "shutdown {shutdown:?}");
}

/// Drive `row` to completion on a fresh multi-thread runtime.
fn block_on(
    row: impl std::future::Future<Output = crate::core::doctor::DoctorCheck>,
) -> crate::core::doctor::DoctorCheck {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(row)
}
