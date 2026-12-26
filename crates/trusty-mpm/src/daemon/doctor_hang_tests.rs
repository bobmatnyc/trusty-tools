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
//! hanging `git`/`ps`/`tmux`/`sysctl`/`launchctl`/`security` stubs, and holds
//! `run_doctor` there to 20 s; one variant also requires every hung
//! `tmux show-options` to be dead within 2 s of `run_doctor` returning. A
//! source scan holds the raw, unkillable spawns a doctor row can reach to an
//! allowlist.
//! Test: `run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689`,
//! `run_doctor_in_a_rust_project_returns_timeout_rows_when_git_hangs_12689`,
//! `run_doctor_kills_a_hung_tmux_options_probe_12689`,
//! `doctor_spawn_sites_are_bounded_or_allowlisted_12689`,
//! `run_doctor_produces_eighty_eight_checks`.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::core::doctor::CheckStatus;
use crate::secret_source::test_env::EnvVarGuard;

/// A `run_doctor` environment that reaches nothing on the host (#12689).
///
/// Why: a doctor test that reads the real `$HOME`, dials the live daemons or
/// runs the real `gh` depends on the host and can hang on it.
/// What: `$HOME` is a temp dir, `TRUSTY_SEARCH_SOCKET` and
/// `TRUSTY_MEMORY_SOCKET` name sockets nothing listens on, and a stub directory
/// is first on `PATH` holding a `gh` that fails at once. Every variable is restored on
/// drop. Callers are `#[serial]` and `#[serial(search_socket)]`, because this
/// writes `$HOME`, `PATH` and the search socket override.
/// Test: `run_doctor_produces_eighty_eight_checks`,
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

/// The file each hung `tmux show-options` stub writes its pid to, when set.
const PIDS_ENV: &str = "TM_12689_DOCTOR_PIDS";

/// The commands the hung battery stubs with a warm, hanging script (#12689).
/// `sysctl`, `launchctl` and `security` are rows' own reads on macOS; off it
/// they are inert.
const HUNG_STUBS: [&str; 6] = ["git", "ps", "tmux", "sysctl", "launchctl", "security"];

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
        false,
    );
}

/// #12689 regression: with the host-state gate lifted, so the `tmux_options`
/// row spawns its `show-options` against the hanging `tmux` stub, every such
/// stub is dead within 2 s of `run_doctor` returning. Red on 787994de92: the
/// row spawned through `run_tmux_on` → `disclaimed_output`, which waits with
/// no kill, and `bounded_probe` abandoned its thread at the 2 s budget, so the
/// stub's `sleep 30` outlived `run_doctor` by about 20 s.
#[test]
fn run_doctor_kills_a_hung_tmux_options_probe_12689() {
    hung_battery_test(
        "daemon::doctor::hang_tests::run_doctor_kills_a_hung_tmux_options_probe_12689",
        false,
        false,
        true,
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
        false,
    );
}

/// The parent's half: build the stubs and fixtures, then start the child.
///
/// What: in the child, run [`hung_battery_in_this_process`]. In the parent,
/// write warm hanging [`HUNG_STUBS`] and a failing `gh`, start this test
/// binary on `test_name` with those stubs first on its `PATH`, a temp `$HOME`
/// and dead sidecar sockets, and wait at most 60 s for it to pass. With
/// `tmux_gate_open`, the host-state gate is lifted in the child and each
/// `tmux show-options` stub records its pid for the child to check.
fn hung_battery_test(test_name: &str, in_project: bool, rust: bool, tmux_gate_open: bool) {
    if std::env::var_os(CHILD_ENV).is_some() {
        return hung_battery_in_this_process(in_project, rust);
    }
    let dir = crate::test_support::hermetic_temp_dir();
    let (home, bin) = (dir.path().join("home"), dir.path().join("bin"));
    std::fs::create_dir_all(&home).expect("temp home");
    std::fs::create_dir_all(&bin).expect("stub bin dir");
    let log = dir.path().join("calls.log");
    let pids = dir.path().join("show-options.pids");
    write_warm_stub(&bin.join("gh"), "#!/bin/sh\nexit 1\n");
    for name in HUNG_STUBS {
        // `exec` keeps the recorded pid as the process that hangs.
        let script = format!(
            "#!/bin/sh\n[ -n \"$TM_12689_WARM\" ] && exit 0\n\
             echo \"{name} $*\" >> '{}'\n\
             case \"$*\" in *show-options*) echo $$ >> '{}' ;; esac\n\
             exec sleep 30\n",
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
    if in_project {
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join(".git")).expect("project .git");
        if rust {
            let manifest = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n";
            std::fs::write(project.join("Cargo.toml"), manifest).expect("Cargo.toml");
        }
        let base = dir.path().join("repos").join("owner").join("repo");
        std::fs::create_dir_all(base.join(".git")).expect("base clone .git");
        for n in 0..5 {
            std::fs::create_dir_all(base.join(".worktrees").join(format!("w{n}"))).expect("tree");
        }
        child
            .env(PROJECT_ENV, &project)
            .env(REPOS_ENV, dir.path().join("repos"));
    }
    if tmux_gate_open {
        // #12689: a temp `$HOME` refuses every tmux spawn; lifted, the
        // `tmux_options` row reaches the stub.
        child
            .env(crate::core::host_state_gate::ALLOW_HOST_STATE_ENV, "1")
            .env(PIDS_ENV, &pids);
    }
    let out = crate::core::bounded_proc::run_bounded(child, Duration::from_secs(60));
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    let out = out.unwrap_or_else(|e| panic!("the doctor child {e} (60 s); calls:\n{calls}"));
    assert!(
        out.status.success(),
        "the doctor child failed: {}\n{}\ncalls:\n{calls}",
        out.stdout,
        out.stderr
    );
    assert!(!calls.is_empty(), "no stub ran, so nothing hung");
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
    let pids = std::env::var_os(PIDS_ENV).map(std::path::PathBuf::from);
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
        // #12689: checked before the runtime drop, which is timed on its own.
        let probes = pids.map(|pids| show_options_left_alive(&pids));
        let dropping = Instant::now();
        drop(runtime);
        let _ = tx.send((report, took, dropping.elapsed(), probes));
    });
    let (report, took, shutdown, probes) = rx
        .recv_timeout(Duration::from_secs(50))
        .expect("run_doctor hung past 50 s");
    assert!(took < Duration::from_secs(20), "took {took:?}");
    assert!(shutdown < Duration::from_secs(5), "shutdown {shutdown:?}");
    let mut hung = vec!["maintenance_processes", "output_style"];
    if let Some((recorded, alive)) = probes {
        assert!(
            !recorded.is_empty(),
            "no `tmux show-options` ran, so nothing hung"
        );
        assert!(
            alive.is_empty(),
            "`tmux show-options` pids {alive:?} of {recorded:?} outlived run_doctor by 2 s"
        );
        hung.push("tmux_options");
    }
    if in_project {
        // #12689: `push_guard` (`git config`, `git rev-parse` in the push
        // guard) and `owner_config` (`harness_root`, then `git_origin`).
        hung.extend([
            "scaffold_tracking",
            "maintenance_config",
            "push_guard",
            "owner_config",
        ]);
    }
    if rust {
        hung.push("rust_build_env");
    }
    if cfg!(target_os = "macos") {
        // #12689: `pty_headroom` reads `sysctl kern.tty.ptmx_max`.
        hung.extend(["tmux_priority", "pty_headroom"]);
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

/// The pids the `show-options` stubs wrote to `pids`, and those of them still
/// alive 2 s from now (#12689).
///
/// What: polls every 25 ms, rereading `pids`, until none is alive or 2 s pass.
fn show_options_left_alive(pids: &Path) -> (Vec<u32>, Vec<u32>) {
    let read = || -> Vec<u32> {
        std::fs::read_to_string(pids)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    };
    let grace = Instant::now() + Duration::from_secs(2);
    loop {
        let recorded = read();
        let alive: Vec<u32> = recorded
            .iter()
            .copied()
            .filter(|&pid| crate::core::process::is_process_alive(pid))
            .collect();
        if alive.is_empty() || Instant::now() >= grace {
            return (recorded, alive);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Raw `.output()` / `.status()` sites the doctor may still reach, each with
/// why it stays raw: `(file under src/, enclosing fn, reason)` (#12689).
const RAW_SPAWN_ALLOWLIST: &[(&str, &str, &str)] = &[
    (
        "core/git_origin.rs",
        "effective_remote_urls",
        "gh pin path (session_ref_identity); doctor rows read origin through the bounded origin_github_path",
    ),
    (
        "core/spawn_disclaim/mod.rs",
        "disclaimed_output",
        "TCC-disclaimed capture fallback for the state-writing tmux path; no doctor row spawns through it",
    ),
    (
        "core/spawn_disclaim/mod.rs",
        "disclaimed_status",
        "stdio-inheriting `tm run`/`tm login` launch; no doctor row calls it",
    ),
    (
        "core/tmux_server.rs",
        "last_host_boot",
        "sysctl once per process, reached from the session manager's server observation, not a doctor row",
    ),
];

/// #12689 regression: every raw `.output()` / `.status()` call — a spawn that
/// waits with no kill — in a `daemon/doctor*.rs` file or a `core` module one
/// of them names is in [`RAW_SPAWN_ALLOWLIST`], and every entry still names a
/// site. Red on 787994de92, where `core/process.rs` ran `ps` raw in
/// `process_args` and `process_name_matches`.
///
/// What: a source scan, not a call graph. It reads each file up to its inline
/// `#[cfg(test)] mod`, skips `//` lines, keys a site on the last `fn` above
/// it, and reaches `core` one hop: a module named as `crate::core::<m>`.
#[test]
fn doctor_spawn_sites_are_bounded_or_allowlisted_12689() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<String> = std::fs::read_dir(src.join("daemon"))
        .expect("daemon dir")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("doctor") && n.ends_with(".rs"))
        .filter(|n| !n.ends_with("tests.rs") && !n.ends_with("_test.rs"))
        .map(|n| format!("daemon/{n}"))
        .collect();
    files.sort();
    let mut modules = std::collections::BTreeSet::new();
    for file in &files {
        for line in production_lines(&src.join(file)) {
            for (at, _) in line.match_indices("crate::core::") {
                let rest = &line[at + "crate::core::".len()..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                modules.insert(rest[..end].to_owned());
            }
        }
    }
    for module in modules {
        let found = [format!("core/{module}.rs"), format!("core/{module}/mod.rs")]
            .into_iter()
            .find(|rel| src.join(rel).is_file());
        files.extend(found);
    }

    let mut unlisted = Vec::new();
    let mut used = vec![false; RAW_SPAWN_ALLOWLIST.len()];
    for file in &files {
        let mut current_fn = String::from("<module>");
        for line in production_lines(&src.join(file)) {
            let code = line.trim();
            if code.starts_with("//") {
                continue;
            }
            if let Some(name) = fn_name(code) {
                current_fn = name.to_owned();
            }
            if !(code.contains(".output()") || code.contains(".status()")) {
                continue;
            }
            match RAW_SPAWN_ALLOWLIST
                .iter()
                .position(|(f, func, _)| *f == file.as_str() && *func == current_fn)
            {
                Some(i) => used[i] = true,
                None => unlisted.push(format!("{file}: fn {current_fn}: {code}")),
            }
        }
    }
    assert!(
        unlisted.is_empty(),
        "raw spawns a doctor row can reach; bound them (`run_bounded`) or allowlist \
         them with a reason:\n{}",
        unlisted.join("\n")
    );
    let stale: Vec<_> = RAW_SPAWN_ALLOWLIST
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|((f, func, _), _)| format!("{f}: fn {func}"))
        .collect();
    assert!(
        stale.is_empty(),
        "allowlist entries with no site: {stale:?}"
    );
}

/// The lines of `path` before its inline `#[cfg(test)] mod` (attributes such
/// as `#[path = …]` may sit between the two).
fn production_lines(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() == "#[cfg(test)]" {
            let next = lines[i + 1..]
                .iter()
                .map(|l| l.trim())
                .find(|l| !l.starts_with("#["))
                .unwrap_or_default();
            if ["mod ", "pub mod ", "pub(crate) mod "]
                .iter()
                .any(|p| next.starts_with(p))
            {
                break;
            }
        }
        out.push((*line).to_owned());
    }
    out
}

/// The name a line declares with `fn <name>`, if it declares one.
fn fn_name(code: &str) -> Option<&str> {
    code.match_indices("fn ").find_map(|(at, _)| {
        let starts_word = at == 0 || code[..at].ends_with([' ', ')']);
        let rest = &code[at + 3..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        (starts_word && end > 0).then(|| &rest[..end])
    })
}
