//! `tm build-lease` end to end, with real processes and real flocks (#8261).
//!
//! Every case runs the real `tm` binary under its own scratch `$HOME`, so each
//! has its own `~/.trusty-mpm/build-slots/` and its own `[builders]` config.
//! The config turns the pressure, load and census gates off (their decisions
//! are unit-tested with scripted readings in `core::build_lease`), so these
//! cases measure the lease mechanics alone and do not depend on how busy the
//! machine running them is. No daemon listens at the configured URL, except
//! in `a_held_slot_survives_a_daemon_restart_8819`, which restarts one. The
//! heavy-build table is `sleep`, `true`, `sh` and `touch`, so the real binary
//! leases these stand-in builds (it refuses anything the table does not match),
//! and the debug-only fallback-store override keeps every case off the
//! machine's real `/tmp` store.

use crate::common;
use trusty_common::install_paths::{MPM_DIR_NAME, TOOLS_DIR_NAME};
use trusty_common::workspace_layout::DEFAULT_WORKSPACE_DIR;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A `[builders]` section with only the ceiling and the lease mechanics live.
fn home_with_ceiling(ceiling: u32, extra: &str) -> tempfile::TempDir {
    let home = tempfile::Builder::new()
        .prefix("tm-test-build-lease-")
        .tempdir_in("/tmp")
        .expect("scratch home");
    let dir = home.path().join(MPM_DIR_NAME);
    std::fs::create_dir_all(&dir).expect("config dir");
    std::fs::write(
        dir.join("config.toml"),
        format!(
            "[builders]\nmax_concurrent = {ceiling}\ncount_foreign_builds = false\n\
             memory_pressure_max = \"critical\"\nmin_available_pct = 0\nload_factor = 64\n\
             heavy_build_commands = [\"sleep\", \"true\", \"sh\", \"touch\"]\n{extra}"
        ),
    )
    .expect("config");
    home
}

fn build_lease(home: &Path) -> Command {
    let mut cmd = common::tm_command_in(home);
    cmd.current_dir(home)
        .env("TRUSTY_MPM_URL", "http://127.0.0.1:1")
        .env(
            "TRUSTY_MPM_TEST_BUILD_SLOT_FALLBACK",
            home.join("fallback-store"),
        )
        .env_remove("CARGO_TARGET_DIR")
        .arg("build-lease");
    cmd
}

/// `git init` `dir`, with `origin` as its remote when given.
fn git_repo(dir: &Path, origin: Option<&str>) {
    std::fs::create_dir_all(dir).expect("repo dir");
    let mut steps = vec![vec!["init", "-q"]];
    if let Some(url) = origin {
        steps.push(vec!["remote", "add", "origin", url]);
    }
    for args in steps {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(&args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }
}

/// Append `line` to the scratch home's `config.toml`.
fn append_config(home: &Path, line: &str) {
    let config = home.join(MPM_DIR_NAME).join("config.toml");
    let body = std::fs::read_to_string(&config).expect("config");
    std::fs::write(&config, format!("{body}{line}\n")).expect("config");
}

fn spawn_holder(home: &Path, secs: &str) -> Child {
    build_lease(home)
        .args(["--", "sleep", secs])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn a holder")
}

/// The slot files' holder records, once `n` holders have written a child pid.
fn wait_for_holders(home: &Path, n: usize) -> Vec<serde_json::Value> {
    wait_for_holders_in(&home.join(MPM_DIR_NAME).join("build-slots"), n)
}

/// How many `slot-K.lock` files `dir` holds.
fn count_lock_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|e| {
            e.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("slot-"))
                .count()
        })
        .unwrap_or(0)
}

/// [`wait_for_holders`] for the store at `dir`.
fn wait_for_holders_in(dir: &Path, n: usize) -> Vec<serde_json::Value> {
    let dir: PathBuf = dir.to_path_buf();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let records: Vec<serde_json::Value> = std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().ends_with(".lock"))
                    .filter(|e| e.file_name().to_string_lossy().starts_with("slot-"))
                    .filter_map(|e| std::fs::read_to_string(e.path()).ok())
                    .filter_map(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
                    .filter(|r| r["child_pid"].is_u64())
                    .collect()
            })
            .unwrap_or_default();
        if records.len() >= n {
            return records;
        }
        assert!(
            Instant::now() < deadline,
            "only {} of {n} holders came up",
            records.len()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// End a holder the way an interrupted build ends: SIGTERM, which `tm
/// build-lease` forwards to its build, then reap it.
///
/// Why: a SIGKILLed holder leaves its build running, and that orphaned build
/// keeps its slot until it exits (#8261), so a later lease in the
/// same home would wait on it.
fn stop(mut child: Child) {
    let pid = i32::try_from(child.id()).expect("pid");
    // SAFETY: kill(2) on a process this test started.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn cli_parses_build_lease_and_passes_the_exit_code_through() {
    let home = home_with_ceiling(2, "");
    let out = build_lease(home.path())
        .args(["--", "sh", "-c", "echo out; exit 3"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out\n",
        "stdout is the build's alone"
    );
}

/// The brief's case (b): with two holders on a ceiling of two, the third waits
/// its bound and exits 75 naming the holders, the readings and the ceiling.
#[test]
fn the_n_plus_first_waits_then_times_out_with_the_named_code() {
    let home = home_with_ceiling(2, "");
    let a = spawn_holder(home.path(), "30");
    let b = spawn_holder(home.path(), "30");
    wait_for_holders(home.path(), 2);
    let started = Instant::now();
    let out = build_lease(home.path())
        .args(["--wait-secs", "3", "--", "true"])
        .output()
        .expect("run the third");
    let waited = started.elapsed();
    stop(a);
    stop(b);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(waited >= Duration::from_secs(2), "it waited ({waited:?})");
    for needle in [
        "waiting for a build slot",
        "no build slot freed within 3s",
        "2 of 2 slot(s) held",
        "slot 0: sleep 30",
        "slot 1: sleep 30",
        "ceiling 2",
        "host ",
        "memory pressure",
    ] {
        assert!(err.contains(needle), "missing {needle:?} in: {err}");
    }
}

/// A build killed with SIGKILL frees its slot at once — the holder exits with
/// the build's signal status and the kernel drops the flock. Killing the
/// `tm build-lease` process itself drops the flock too, but the build it
/// orphaned keeps the slot until that build exits (#8261).
#[test]
fn a_sigkilled_build_or_holder_releases_the_slot() {
    let home = home_with_ceiling(1, "");
    let holder = spawn_holder(home.path(), "30");
    let records = wait_for_holders(home.path(), 1);
    let child_pid = i32::try_from(records[0]["child_pid"].as_u64().expect("pid")).expect("pid");
    // SAFETY: kill(2) on the build process this test started.
    assert_eq!(unsafe { libc::kill(child_pid, libc::SIGKILL) }, 0);
    let out = holder.wait_with_output().expect("holder exits");
    assert_eq!(out.status.code(), Some(128 + 9), "{}", stderr(&out));
    let next = build_lease(home.path())
        .args(["--wait-secs", "5", "--", "true"])
        .output()
        .expect("next");
    assert_eq!(
        next.status.code(),
        Some(0),
        "the slot was released: {}",
        stderr(&next)
    );

    // Now the lease holder itself dies. The kernel releases its flock, but
    // its orphaned build still runs, so the slot stays taken until that build
    // exits (#8261).
    let mut holder = spawn_holder(home.path(), "30");
    let records = wait_for_holders(home.path(), 1);
    let orphan = u32::try_from(records[0]["child_pid"].as_u64().expect("pid")).expect("pid");
    holder.kill().expect("SIGKILL the holder");
    let _ = holder.wait();
    let refused = build_lease(home.path())
        .args(["--wait-secs", "2", "--", "true"])
        .output()
        .expect("next");
    // SAFETY: kill(2) on the orphaned build this test started.
    unsafe { libc::kill(i32::try_from(orphan).expect("pid"), libc::SIGKILL) };
    wait_until_dead(orphan);
    let next = build_lease(home.path())
        .args(["--wait-secs", "5", "--", "true"])
        .output()
        .expect("next");
    assert_eq!(
        refused.status.code(),
        Some(75),
        "the orphaned build keeps its slot: {}",
        stderr(&refused)
    );
    assert_eq!(
        next.status.code(),
        Some(0),
        "the slot is free once the orphan exits: {}",
        stderr(&next)
    );
}

/// Wait (bounded) until `pid` is gone; an orphan is reaped by init.
fn wait_until_dead(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "pid {pid} never exited");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Fail-open arm "daemon down", plus old-config compatibility: a config still
/// carrying `free_memory_floor_mb` loads, warns, and the build runs.
#[test]
fn a_lease_runs_when_the_daemon_is_down() {
    let home = home_with_ceiling(1, "free_memory_floor_mb = 8192\n");
    let out = build_lease(home.path())
        .args(["--", "true"])
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("did not log this admitted decision"), "{err}");
    assert!(err.contains("free_memory_floor_mb = 8192"), "{err}");
    assert!(err.contains("is ignored"), "{err}");
}

/// Assert a degraded UNLEASED run: the command ran (exit 0), and stderr names
/// the lease store, the error and the repair (owner ruling "allow up to the
/// cap", #8261 round 3).
fn assert_degraded_unleased_run(out: &Output, ran: &Path, store: &str) {
    let err = stderr(out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(ran.exists(), "the census had room, so the build ran: {err}");
    for needle in [
        "DEGRADED",
        "running UNLEASED",
        store,
        "Repair:",
        "The census admitted it",
    ] {
        assert!(err.contains(needle), "missing {needle:?}: {err}");
    }
}

/// A `sh -c` build (heavy under the DEFAULT table too, since it wraps
/// `cargo build`, which fails fast here) that touches `ran`.
fn touching_build(ran: &Path) -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        format!(
            "cargo build --offline >/dev/null 2>&1; touch '{}'",
            ran.display()
        ),
    ]
}

/// Neither `~/.trusty-mpm/build-slots` nor the fixed fallback can hold a store,
/// and `TMPDIR` is unusable too: the build runs UNLEASED within the cap (64),
/// and says so, naming the store, the error and the repair. Round 2's version
/// of this test accepted either 4 or 75 and so could not fail.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn an_unusable_store_runs_unleased_up_to_the_cap() {
    let home = home_with_ceiling(64, "");
    std::fs::write(home.path().join(MPM_DIR_NAME).join("build-slots"), "a file").expect("file");
    let blocker = home.path().join("tmp-is-a-file");
    std::fs::write(&blocker, "x").expect("file");
    let ran = home.path().join("the-build-ran");
    let out = build_lease(home.path())
        .env("TMPDIR", blocker.join("sub"))
        .env("TRUSTY_MPM_TEST_BUILD_SLOT_FALLBACK", blocker.join("store"))
        .args(["--wait-secs", "3", "--"])
        .args(touching_build(&ran))
        .output()
        .expect("run");
    assert_degraded_unleased_run(&out, &ran, ".trusty-mpm/build-slots");
}

/// An `admission.lock` that is a directory: unleased within the cap (64), with
/// the degraded status naming it.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn an_admission_lock_directory_runs_unleased_up_to_the_cap() {
    let home = home_with_ceiling(64, "");
    let store = home.path().join(MPM_DIR_NAME).join("build-slots");
    std::fs::create_dir_all(store.join("admission.lock")).expect("mkdir");
    let ran = home.path().join("the-build-ran");
    let out = build_lease(home.path())
        .args(["--wait-secs", "3", "--"])
        .args(touching_build(&ran))
        .output()
        .expect("run");
    assert_degraded_unleased_run(
        &out,
        &ran,
        &store.join("admission.lock").display().to_string(),
    );
}

/// No slot file can be locked — slot-0 is a directory and the store is
/// read-only: unleased within the cap (64), degraded status named.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn every_unlockable_slot_file_runs_unleased_up_to_the_cap() {
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_ceiling(64, "");
    let store = home.path().join(MPM_DIR_NAME).join("build-slots");
    std::fs::create_dir_all(store.join("slot-0.lock")).expect("mkdir");
    std::fs::write(store.join("admission.lock"), "").expect("admission");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let ran = home.path().join("the-build-ran");
    let out = build_lease(home.path())
        .args(["--wait-secs", "3", "--"])
        .args(touching_build(&ran))
        .output()
        .expect("run");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o755)).expect("restore");
    assert_degraded_unleased_run(&out, &ran, &store.display().to_string());
}

/// "Allow up to the cap": one unleased build already runs (started under a
/// home whose cap is 64), and a second one under a cap of 1 is refused — the
/// census counts the earlier unleased `tm build-lease` whatever else runs.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn unleased_is_refused_once_the_census_reaches_the_cap() {
    let roomy = home_with_ceiling(64, "");
    let tight = home_with_ceiling(1, "");
    for home in [&roomy, &tight] {
        std::fs::create_dir_all(
            home.path()
                .join(MPM_DIR_NAME)
                .join("build-slots/admission.lock"),
        )
        .expect("mkdir");
    }
    let first = build_lease(roomy.path())
        .args(["--", "sleep", "30"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the first unleased build");
    // Its degraded warning is printed once it is admitted.
    std::thread::sleep(Duration::from_millis(1500));
    let ran = tight.path().join("the-build-ran");
    let out = build_lease(tight.path())
        .args(["--wait-secs", "3", "--", "touch"])
        .arg(&ran)
        .output()
        .expect("the second");
    stop(first);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(!ran.exists(), "{err}");
    assert!(err.contains("fill the ceiling 1"), "{err}");
    assert!(
        err.contains("UNKNOWN lease state"),
        "the degraded state is named: {err}"
    );
}

/// #8261 round 3 (critic finding 2): the fallback store is fixed, never
/// `$TMPDIR`, so two sessions with different `TMPDIR`s still share one cap.
/// The canonical store is unusable because `build-slots` is a FILE (so the
/// config, and its ceiling of 1, still load).
#[test]
fn two_sessions_with_different_tmpdirs_share_one_store() {
    let home = home_with_ceiling(1, "");
    std::fs::write(home.path().join(MPM_DIR_NAME).join("build-slots"), "a file").expect("file");
    let (tmp_a, tmp_b) = (home.path().join("a"), home.path().join("b"));
    std::fs::create_dir_all(&tmp_a).expect("a");
    std::fs::create_dir_all(&tmp_b).expect("b");
    let holder = build_lease(home.path())
        .env("TMPDIR", &tmp_a)
        .args(["--", "sleep", "30"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("holder A");
    // A's lease is visible in whichever store A resolved.
    let deadline = Instant::now() + Duration::from_secs(20);
    while count_lock_files(&home.path().join("fallback-store")) == 0
        && std::fs::read_dir(&tmp_a).map_or(0, Iterator::count) == 0
    {
        assert!(Instant::now() < deadline, "holder A never took a lease");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let out = build_lease(home.path())
        .env("TMPDIR", &tmp_b)
        .args(["--wait-secs", "5", "--", "true"])
        .output()
        .expect("B");
    let waited = started.elapsed();
    stop(holder);
    let err = stderr(&out);
    assert_eq!(
        out.status.code(),
        Some(75),
        "B shares A's store and waits: {err}"
    );
    assert!(
        waited >= Duration::from_secs(2),
        "it waited ({waited:?}): {err}"
    );
    assert!(err.contains("fallback-store"), "{err}");
}

/// Owner ruling 2026-09-21 on #8261: an unsafe target never admits. The build
/// inherits the machine's SHARED `CARGO_TARGET_DIR` and its slot directory
/// cannot be made; before this it ran in the shared directory anyway — the
/// cross-worktree clobbering the lease exists to stop. Now it does not run.
#[test]
fn an_unusable_slot_directory_refuses_instead_of_sharing() {
    let home = home_with_ceiling(1, "");
    let pool_blocker = home.path().join("pool-is-a-file");
    std::fs::write(&pool_blocker, "x").expect("file");
    let config = home.path().join(MPM_DIR_NAME).join("config.toml");
    let body = std::fs::read_to_string(&config).expect("config");
    std::fs::write(
        &config,
        format!("{body}slot_pool_root = \"{}\"\n", pool_blocker.display()),
    )
    .expect("config");
    let repo = home.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ][..],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }
    let shared = home
        .path()
        .join(TOOLS_DIR_NAME)
        .join("cargo-target/acme/widget");
    let ran = home.path().join("the-build-ran");
    let out = build_lease(home.path())
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &shared)
        .args(["--wait-secs", "3", "--", "touch"])
        .arg(&ran)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(
        !ran.exists(),
        "the build must not run in the shared dir: {err}"
    );
    assert!(err.contains("is unusable"), "{err}");
    assert!(err.contains("shared target directory"), "{err}");
}

/// #8261 round 3 (critic finding 4): the lease program is not a way to run an
/// arbitrary command — anything the heavy-build classifier does not match is
/// refused and never runs.
#[test]
fn a_command_that_is_not_a_heavy_build_is_refused() {
    let home = home_with_ceiling(2, "");
    let victim = home.path().join("keep-me");
    std::fs::write(&victim, "x").expect("file");
    let out = build_lease(home.path())
        .args(["--", "rm", "-f"])
        .arg(&victim)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(victim.exists(), "the command must not run: {err}");
    assert!(err.contains("not a heavy build"), "{err}");
}

/// #14268: `tm build-lease` runs an install that names its crate version, and
/// still refuses the install forms that only print.
///
/// What: the stand-in `cargo` is a symlink to `/bin/sh`, so `cargo install …`
/// runs the script `install` in the build's directory, which records its
/// arguments. No written file is executed, so no `ETXTBSY` race.
#[test]
fn a_versioned_install_runs_under_the_lease_14268() {
    let home = home_with_ceiling(2, "");
    let config = home.path().join(MPM_DIR_NAME).join("config.toml");
    let body = std::fs::read_to_string(&config).expect("config");
    let body = body.replace("[\"sleep\"", "[\"cargo install\", \"sleep\"");
    assert!(body.contains("cargo install"), "{body}");
    std::fs::write(&config, body).expect("config");
    let cargo = home.path().join("cargo");
    std::os::unix::fs::symlink("/bin/sh", &cargo).expect("stand-in cargo");
    std::fs::write(home.path().join("install"), "echo \"$*\" > ran\n").expect("script");
    let ran = home.path().join("ran");
    let run = |args: &[&str]| {
        build_lease(home.path())
            .args(["--wait-secs", "5", "--"])
            .arg(&cargo)
            .args(args)
            .output()
            .expect("run")
    };
    for args in [
        &["install", "x", "--version", "1.2.3", "--locked"][..],
        &["install", "--version", "1.2.3", "x"][..],
        &["install", "x", "--version=1.2.3"][..],
        &["install", "x", "--vers", "1.2.3"][..],
        &["install", "x", "--vers=1.2.3"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
        let got = std::fs::read_to_string(&ran).expect("the install ran");
        assert_eq!(got.trim(), args[1..].join(" "));
        std::fs::remove_file(&ran).expect("reset");
    }
    for args in [
        &["--version"][..],
        &["install", "--help"][..],
        &["install", "--list"][..],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(64), "{args:?}: {}", stderr(&out));
        assert!(!ran.exists(), "{args:?} must not run");
    }
}

/// #8969, the Fail-Open Check's error arm at run time: a lease standing in a
/// directory other than the one the hook resolved for the command's `cd`
/// refuses with exit 78 and never starts the build — it never builds another
/// checkout. The matching directory runs it.
#[test]
fn a_build_outside_its_expected_directory_is_refused_8969() {
    let home = home_with_ceiling(2, "");
    let (ours, theirs) = (home.path().join("ours"), home.path().join("theirs"));
    for dir in [&ours, &theirs] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    let ran = home.path().join("ran");
    let run_from = |cwd: &Path| {
        build_lease(home.path())
            .current_dir(cwd)
            .arg("--expect-cwd")
            .arg(&ours)
            .args(["--wait-secs", "3", "--", "touch"])
            .arg(&ran)
            .output()
            .expect("run")
    };
    let out = run_from(&theirs);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(78), "{err}");
    assert!(!ran.exists(), "the build must not run elsewhere: {err}");
    assert!(err.contains("#8969"), "{err}");
    let out = run_from(&ours);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(ran.exists(), "the build runs in its own directory");
}

/// #8969: a `--chdir` directory that does not exist refuses with exit 78 and
/// never starts the build — never a fallback to where the shell stands.
#[test]
fn a_chdir_to_a_missing_directory_is_refused_8969() {
    let home = home_with_ceiling(2, "");
    let ran = home.path().join("ran");
    let out = build_lease(home.path())
        .arg("--chdir")
        .arg(home.path().join("gone"))
        .args(["--wait-secs", "3", "--", "touch"])
        .arg(&ran)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(78), "{err}");
    assert!(!ran.exists(), "the build must not run: {err}");
    assert!(err.contains("#8969"), "{err}");
}

/// #8261 round 3 (critic finding 8): a waiter's refusal names the holder by
/// program and subcommand only, never an argument value; slot files are 0600.
#[test]
fn a_waiter_never_sees_a_holders_argument_values() {
    use std::os::unix::fs::PermissionsExt;
    let home = home_with_ceiling(1, "");
    let holder = build_lease(home.path())
        .args([
            "--",
            "sh",
            "-c",
            "sleep 30",
            "sh",
            "--token",
            "s3cr3t-token-value",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("holder");
    wait_for_holders(home.path(), 1);
    let slot = home
        .path()
        .join(MPM_DIR_NAME)
        .join("build-slots/slot-0.lock");
    let mode = std::fs::metadata(&slot)
        .expect("slot file")
        .permissions()
        .mode();
    let out = build_lease(home.path())
        .args(["--wait-secs", "2", "--", "true"])
        .output()
        .expect("waiter");
    stop(holder);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(
        err.contains("slot 0: sh (pid "),
        "the holder is named: {err}"
    );
    assert!(!err.contains("s3cr3t-token-value"), "{err}");
    assert_eq!(mode & 0o777, 0o600, "slot file mode {mode:o}");
}

/// #8261 round 4: `--census` runs no build, lists each holder by program and
/// subcommand only, and prints the census header with the ceiling.
#[test]
fn the_census_view_lists_holders_without_argument_values() {
    let home = home_with_ceiling(3, "");
    let holder = build_lease(home.path())
        .args([
            "--",
            "sh",
            "-c",
            "sleep 30",
            "sh",
            "--token",
            "s3cr3t-census",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("holder");
    wait_for_holders(home.path(), 1);
    let out = build_lease(home.path())
        .arg("--census")
        .output()
        .expect("census");
    stop(holder);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(text.starts_with("tm build-lease census on "), "{text}");
    assert!(text.contains("1 lease(s) held, ceiling 3"), "{text}");
    assert!(text.contains("  lease slot 0: sh (pid "), "{text}");
    assert!(!text.contains("s3cr3t-census"), "{text}");
    // #8261 round 5: a marker proves the refused command never ran. #8261
    // round 6 (critic LOW): a stand-in `cargo` on `PATH`, not `touch` — this
    // test's own config lists `touch` as heavy only for its own convenience,
    // so a `cargo` marker proves the same thing without depending on that.
    use std::os::unix::fs::PermissionsExt;
    let ran = home.path().join("census-ran-the-command");
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    std::fs::write(
        bin.join("cargo"),
        format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
    )
    .expect("stand-in cargo");
    std::fs::set_permissions(bin.join("cargo"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let both = build_lease(home.path())
        .env("PATH", path)
        .args(["--census", "--", "cargo", "build"])
        .output()
        .expect("both");
    assert_ne!(
        both.status.code(),
        Some(0),
        "--census with a command is refused"
    );
    assert!(!ran.exists(), "--census runs no command: {}", stderr(&both));
}

/// A repo `acme/widget` under the scratch home, with the pool root configured
/// under it, and the repo's shared target directory.
fn widget_repo(home: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let pool = home.join("pool");
    append_config(home, &format!("slot_pool_root = \"{}\"", pool.display()));
    let repo = home.join("repo");
    git_repo(&repo, Some("https://github.com/acme/widget.git"));
    let shared = home.join(TOOLS_DIR_NAME).join("cargo-target/acme/widget");
    (repo, pool, shared)
}

/// `sh -c` that records the `CARGO_TARGET_DIR` the build was given in `out`.
fn record_target_dir(out: &Path) -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        format!("printf %s \"$CARGO_TARGET_DIR\" > '{}'", out.display()),
    ]
}

/// #8261 round 3 (critic finding 5): a SIGKILLed holder's build still holds
/// cargo's `debug/.cargo-lock` in slot 0. A lease from another checkout must
/// not be handed slot 0's directory, and slot 0's fingerprints must survive.
#[test]
fn a_busy_orphan_slot_is_not_reused() {
    use std::os::fd::AsRawFd;
    let home = home_with_ceiling(2, "");
    let (repo, pool, shared) = widget_repo(home.path());
    let slot0 = pool.join("acme/widget/slot-0");
    let fingerprint = slot0.join("debug/.fingerprint/widget-0123456789abcdef");
    std::fs::create_dir_all(&fingerprint).expect("fingerprint");
    std::fs::write(slot0.join(".trusty-slot-seeded"), "seeded").expect("marker");
    std::fs::write(slot0.join(".trusty-slot-last-checkout"), "/elsewhere/wt").expect("last");
    let lock = slot0.join("debug/.cargo-lock");
    std::fs::write(&lock, "").expect("cargo lock");
    let orphan = std::fs::File::open(&lock).expect("open");
    // SAFETY: `orphan` owns a valid descriptor; this stands in for the build.
    assert_eq!(unsafe { libc::flock(orphan.as_raw_fd(), libc::LOCK_EX) }, 0);
    let got = home.path().join("target-dir");
    let out = build_lease(home.path())
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &shared)
        .arg("--wait-secs")
        .arg("3")
        .arg("--")
        .args(record_target_dir(&got))
        .output()
        .expect("run");
    drop(orphan);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let target = std::fs::read_to_string(&got).expect("the build recorded its target");
    assert_ne!(Path::new(&target), slot0, "slot 0 is busy: {err}");
    assert!(target.ends_with("slot-1"), "{target}");
    assert!(fingerprint.exists(), "slot 0's fingerprints survive: {err}");
}

/// #8261 round 3 (critic finding 6): a checkout with no git origin and the
/// shared directory inherited has no pool to replace it with — refused.
#[test]
fn a_shared_target_without_a_repo_identity_refuses() {
    let home = home_with_ceiling(2, "");
    let repo = home.path().join("no-origin");
    git_repo(&repo, None);
    let shared = home
        .path()
        .join(TOOLS_DIR_NAME)
        .join("cargo-target/acme/widget");
    let ran = home.path().join("the-build-ran");
    let out = build_lease(home.path())
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &shared)
        .args(["--wait-secs", "3", "--", "touch"])
        .arg(&ran)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(
        !ran.exists(),
        "the build must not run in the shared dir: {err}"
    );
    assert!(err.contains("shared target directory"), "{err}");
}

/// #8261 round 3 (critic finding 6): an ambient `<pool>/acme/widget/slot-0`
/// while another lease holds slot 0 is shared, not pinned — the build runs in
/// its own slot's directory.
#[test]
fn an_ambient_pool_slot_held_by_another_lease_is_not_used() {
    let home = home_with_ceiling(2, "");
    let (repo, pool, _) = widget_repo(home.path());
    let holder = build_lease(home.path())
        .current_dir(&repo)
        .args(["--", "sleep", "30"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("holder of slot 0");
    let records = wait_for_holders(home.path(), 1);
    assert_eq!(records[0]["slot"], 0);
    let slot0 = pool.join("acme/widget/slot-0");
    let got = home.path().join("target-dir");
    let out = build_lease(home.path())
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &slot0)
        .arg("--wait-secs")
        .arg("3")
        .arg("--")
        .args(record_target_dir(&got))
        .output()
        .expect("run");
    stop(holder);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let target = std::fs::read_to_string(&got).expect("the build recorded its target");
    assert_ne!(Path::new(&target), slot0, "{err}");
    assert!(target.ends_with("slot-1"), "{target}");
}

/// #10215: with `CARGO_TARGET_DIR` unset, a build in a LINKED worktree runs in
/// a pool slot, never the worktree's own `./target`; the main checkout keeps
/// cargo's own directory.
#[test]
fn an_unset_target_dir_in_a_linked_worktree_builds_in_a_slot_10215() {
    let home = home_with_ceiling(2, "");
    let (repo, pool, _) = widget_repo(home.path());
    let worktree = home.path().join("wt");
    for args in [
        vec![
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
        vec!["worktree", "add", "-q", "-b", "task"],
    ] {
        let mut git = Command::new("git");
        git.arg("-C").arg(&repo).args(&args);
        if args[0] == "worktree" {
            git.arg(&worktree);
        }
        assert!(git.status().expect("git").success(), "git {args:?}");
    }
    let got = home.path().join("target-dir");
    let run = |dir: &Path| {
        let _ = std::fs::remove_file(&got);
        let out = build_lease(home.path())
            .current_dir(dir)
            .args(["--wait-secs", "3", "--"])
            .args(record_target_dir(&got))
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        (
            std::fs::read_to_string(&got).expect("the build recorded its target"),
            stderr(&out),
        )
    };
    let (target, err) = run(&worktree);
    assert!(
        Path::new(&target).starts_with(&pool) && target.ends_with("slot-0"),
        "a linked worktree builds in a slot, not ./target: {target:?} {err}"
    );
    assert!(
        err.contains("CARGO_TARGET_DIR="),
        "the slot is named: {err}"
    );
    let (target, err) = run(&repo);
    assert_eq!(target, "", "the main checkout keeps cargo's own: {err}");
}

/// Like [`home_with_ceiling`], but the heavy-build table also matches a real
/// `cargo test` invocation (#8261 round 7, supervisor acceptance criterion 2:
/// the driven test needs the run path's own classifier to admit `cargo`, not
/// the `sleep`/`true`/`sh`/`touch` stand-ins the other cases use).
fn home_with_ceiling_and_cargo(ceiling: u32) -> tempfile::TempDir {
    let home = tempfile::Builder::new()
        .prefix("tm-test-build-lease-")
        .tempdir_in("/tmp")
        .expect("scratch home");
    let dir = home.path().join(MPM_DIR_NAME);
    std::fs::create_dir_all(&dir).expect("config dir");
    std::fs::write(
        dir.join("config.toml"),
        format!(
            "[builders]\nmax_concurrent = {ceiling}\ncount_foreign_builds = false\n\
             memory_pressure_max = \"critical\"\nmin_available_pct = 0\nload_factor = 64\n\
             heavy_build_commands = [\"sleep\", \"true\", \"sh\", \"touch\", \"cargo test\", \
             \"cargo run\", \"cargo install\"]\n"
        ),
    )
    .expect("config");
    home
}

/// A fake `cargo` on `PATH` recording `$CARGO_TARGET_DIR` and its own
/// arguments (excluding argv[0], which the exec path resolves to an absolute
/// program path, not the literal `cargo` word), byte for byte, to the files
/// named by `FAKE_CARGO_TARGET_OUT` and `FAKE_CARGO_ARGV_OUT` (#8261 round 7,
/// supervisor acceptance criterion 2).
fn fake_cargo_bin(dir: &Path) {
    fake_cargo_bin_then(dir, "");
}

/// [`fake_cargo_bin`], with `then` appended as the script's last lines, for
/// a fake build that exits non-zero or leaves files behind (#12656).
fn fake_cargo_bin_then(dir: &Path, then: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).expect("fake bin dir");
    let script = dir.join("cargo");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             printf '%s' \"$CARGO_TARGET_DIR\" > \"$FAKE_CARGO_TARGET_OUT\"\n\
             : > \"$FAKE_CARGO_ARGV_OUT\"\n\
             for a in \"$@\"; do\n\
             printf '%s\\n' \"$a\" >> \"$FAKE_CARGO_ARGV_OUT\"\n\
             done\n{then}"
        ),
    )
    .expect("write fake cargo");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");
}

/// #8261 round 7 (supervisor acceptance criterion 2, 2026-09-27): before the
/// fix, `explicit_target_dir_arg` read a `--target-dir` value AFTER a literal
/// `--` as cargo's OWN flag, so a real `cargo test -- --target-dir <value>`
/// invocation used the forwarded test-binary argument as `ambient` instead of
/// `CARGO_TARGET_DIR`, and the rewrite then overwrote that forwarded argument
/// with the resolved slot directory. This drives the real run path — not
/// `plan`/`explicit_target_dir_arg`/`rewrite_target_dir_arg` directly — with a
/// private `CARGO_TARGET_DIR` and an `X` that is itself a directory this
/// repo's slot pool would replace, so a wrong `ambient` takes a visibly
/// different, observable route from a correct one.
/// Test: this function.
#[test]
fn a_target_dir_after_the_double_dash_is_never_read_as_cargos_own_flag() {
    let home = home_with_ceiling_and_cargo(2);
    let (repo, _pool, shared) = widget_repo(home.path());
    let fakebin = home.path().join("fakebin");
    fake_cargo_bin(&fakebin);
    let target_out = home.path().join("target-out");
    let argv_out = home.path().join("argv-out");
    let private_target = home.path().join("private-target");
    let path = format!(
        "{}:{}",
        fakebin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = build_lease(home.path())
        .current_dir(&repo)
        .env("PATH", path)
        .env("CARGO_TARGET_DIR", &private_target)
        .env("FAKE_CARGO_TARGET_OUT", &target_out)
        .env("FAKE_CARGO_ARGV_OUT", &argv_out)
        .args(["--wait-secs", "3", "--"])
        .args(["cargo", "test", "--", "--target-dir"])
        .arg(&shared)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");

    // Criterion (a): the lease admits CARGO_TARGET_DIR, never the forwarded
    // `--target-dir` value after the double dash.
    let target =
        std::fs::read_to_string(&target_out).expect("the build recorded its CARGO_TARGET_DIR");
    assert_eq!(
        Path::new(&target),
        private_target,
        "the lease must admit CARGO_TARGET_DIR, not the forwarded --target-dir value: {err}"
    );

    // Criterion (b): the arguments handed to the child are byte-identical to
    // the input argv (excluding argv[0], the program name) — the forwarded
    // `--target-dir <shared>` is never rewritten.
    let want_argv: Vec<String> = ["test", "--", "--target-dir"]
        .into_iter()
        .map(String::from)
        .chain(std::iter::once(shared.display().to_string()))
        .collect();
    let got_argv: Vec<String> = std::fs::read_to_string(&argv_out)
        .expect("the build recorded its argv")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        got_argv, want_argv,
        "the argv handed to the child must be byte-identical to the input argv: {err}"
    );
}

/// The ADR-0043 install command the #12656 cases run.
const GIT_INSTALL: [&str; 8] = [
    "cargo",
    "install",
    "--git",
    "https://github.com/acme/widget",
    "--rev",
    "0123456789abcdef",
    "widget",
    "--locked",
];

/// What one outside-workspace install run under the lease left behind.
struct InstallRun {
    out: Output,
    err: String,
    /// The `CARGO_TARGET_DIR` the fake cargo was given.
    target: String,
    /// The fake cargo's argv, one argument per line.
    argv: Vec<String>,
    /// The machine's shared target root under the scratch home.
    shared_root: PathBuf,
}

/// Run [`GIT_INSTALL`] under `tm build-lease --expect-cwd <dir>` from a
/// directory with no git origin and no `Cargo.toml`, the shared
/// `CARGO_TARGET_DIR` inherited, and a fake cargo whose script ends `then`
/// (#12656).
fn install_outside_a_workspace(home: &Path, then: &str) -> InstallRun {
    let outside = home.join("outside");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let shared_root = home.join(TOOLS_DIR_NAME).join("cargo-target");
    let fakebin = home.join("fakebin");
    fake_cargo_bin_then(&fakebin, then);
    let target_out = home.join("target-out");
    let argv_out = home.join("argv-out");
    let path = format!(
        "{}:{}",
        fakebin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = build_lease(home)
        .current_dir(&outside)
        .env("PATH", path)
        .env("CARGO_TARGET_DIR", shared_root.join("acme/widget"))
        .env("FAKE_CARGO_TARGET_OUT", &target_out)
        .env("FAKE_CARGO_ARGV_OUT", &argv_out)
        .args(["--wait-secs", "3", "--expect-cwd"])
        .arg(&outside)
        .arg("--")
        .args(GIT_INSTALL)
        .output()
        .expect("run");
    let err = stderr(&out);
    let target = std::fs::read_to_string(&target_out)
        .unwrap_or_else(|e| panic!("the build recorded its CARGO_TARGET_DIR ({e}): {err}"));
    let argv = std::fs::read_to_string(&argv_out)
        .expect("the build recorded its argv")
        .lines()
        .map(str::to_string)
        .collect();
    InstallRun {
        out,
        err,
        target,
        argv,
        shared_root,
    }
}

/// The install ran in a private directory, never the shared one, and the
/// lease removed that directory afterwards (#12656).
fn assert_private_and_removed(run: &InstallRun) {
    let (target, err) = (&run.target, &run.err);
    assert!(!target.is_empty(), "the install gets a directory: {err}");
    assert!(
        !Path::new(target).starts_with(&run.shared_root),
        "never the shared directory: {target:?} {err}"
    );
    assert!(
        !Path::new(target).exists(),
        "the lease removes its install directory: {target:?} {err}"
    );
}

/// #12656: `tm build-lease --expect-cwd <dir> -- cargo install --git <url>
/// --rev <sha> <crate> --locked`, run outside any workspace (no git origin, no
/// `Cargo.toml`) with the shared `CARGO_TARGET_DIR` inherited, was refused
/// with exit 75. It now builds in a private directory the lease makes and
/// removes, never the shared one, with argv untouched.
#[test]
fn a_cargo_install_git_outside_a_workspace_takes_the_install_lane_12656() {
    let home = home_with_ceiling_and_cargo(2);
    let run = install_outside_a_workspace(home.path(), "");
    let err = &run.err;
    assert_eq!(
        run.out.status.code(),
        Some(0),
        "the install is admitted: {err}"
    );
    assert_private_and_removed(&run);
    assert!(err.contains("#12656"), "the lane is named: {err}");
    assert_eq!(run.argv, GIT_INSTALL[1..], "argv is untouched: {err}");
}

/// #12656 (fail-open check): a failed install still has its private
/// directory removed, and the build's own non-zero status is the lease's.
#[test]
fn a_failed_install_still_removes_its_install_dir_12656() {
    let home = home_with_ceiling_and_cargo(2);
    let run = install_outside_a_workspace(home.path(), "exit 3\n");
    assert_eq!(run.out.status.code(), Some(3), "{}", run.err);
    assert_private_and_removed(&run);
}

/// #12656 (fail-open check): an install directory the lease cannot remove
/// costs a WARNING line, never the build's own status.
#[test]
fn an_unremovable_install_dir_warns_and_keeps_the_build_status_12656() {
    let home = home_with_ceiling_and_cargo(2);
    let run = install_outside_a_workspace(
        home.path(),
        "mkdir \"$CARGO_TARGET_DIR/locked\"\n\
         : > \"$CARGO_TARGET_DIR/locked/artifact\"\n\
         chmod 500 \"$CARGO_TARGET_DIR/locked\"\n\
         exit 4\n",
    );
    let locked = Path::new(&run.target).join("locked");
    let survived = locked.join("artifact").exists();
    // Restore write access so the directory can be cleaned up.
    if locked.exists() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).expect("restore");
        std::fs::remove_dir_all(&run.target).expect("clean up");
    }
    let err = &run.err;
    assert_eq!(
        run.out.status.code(),
        Some(4),
        "the build's status stands: {err}"
    );
    assert!(survived, "the removal failed, as staged: {err}");
    assert!(
        err.contains("WARNING could not remove the install directory"),
        "the failed removal is named: {err}"
    );
}

/// #12656: unleased (the lease store is unusable), the install lane still
/// builds in its own private directory, removes it, and keeps the status.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn an_unleased_install_still_takes_the_install_lane_12656() {
    let home = home_with_ceiling_and_cargo(64);
    let store = home.path().join(MPM_DIR_NAME).join("build-slots");
    std::fs::create_dir_all(store.join("admission.lock")).expect("mkdir");
    let run = install_outside_a_workspace(home.path(), "exit 5\n");
    let err = &run.err;
    assert!(err.contains("running UNLEASED"), "unleased: {err}");
    assert_eq!(run.out.status.code(), Some(5), "{err}");
    assert_private_and_removed(&run);
}

/// The socket a test daemon under `home` serves: its data-dir override is
/// `<home>/data` (#6288 S3a: the daemon has no TCP port to find it by).
fn daemon_socket(home: &Path) -> PathBuf {
    home.join("data").join("trusty-mpm").join("trusty-mpm.sock")
}

/// A real `tm daemon` confined to `home`, serving [`daemon_socket`] (#8819).
///
/// What: `common::daemon_command` — a cleared environment with the scratch
/// `$HOME`, so it touches nothing outside `home` and inherits no operator
/// secret (#9121) — plus the data-dir override [`daemon_socket`] names.
fn spawn_daemon(home: &Path) -> Child {
    let socket = daemon_socket(home);
    let child = common::daemon_command(home, &home.join(DEFAULT_WORKSPACE_DIR))
        .env("TRUSTY_DATA_DIR_OVERRIDE", home.join("data"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a daemon");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !daemon_healthy(&socket) {
        assert!(
            Instant::now() < deadline,
            "no daemon answered on {}",
            socket.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    child
}

/// Whether `mpm.health` on `socket` answers with a result.
fn daemon_healthy(socket: &Path) -> bool {
    use std::io::{BufRead, Write};
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let frame = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"mpm.health\",\"params\":{}}\n";
    let mut reply = String::new();
    stream.write_all(frame.as_bytes()).is_ok()
        && std::io::BufReader::new(stream)
            .read_line(&mut reply)
            .is_ok()
        && reply.contains("\"result\"")
}

/// Whether `pid` is a live process.
fn pid_alive(pid: u32) -> bool {
    let pid = i32::try_from(pid).expect("pid");
    // SAFETY: kill(2) with signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// #8819 under the build lease: a daemon restart forgets no held slot, because
/// the daemon holds none — the slot is the build's own kernel flock.
///
/// A holder leases the only slot and logs its decision in a real daemon. That
/// daemon is SIGKILLed (the `launchctl kickstart -k` case) and a new one is
/// started on the same socket. While the holder runs, a second lease is refused
/// naming the holder's pid, and the restarted daemon logs the refusal. Once the
/// holding process exits, the slot is granted — so the refused lease also left
/// nothing held behind it (#8816).
#[test]
fn a_held_slot_survives_a_daemon_restart_8819() {
    let home = home_with_ceiling(1, "");
    // #6288 S3a: the leases reach the daemon on its socket; it has no port.
    let socket = daemon_socket(home.path());
    let mut daemon = spawn_daemon(home.path());
    let holder = build_lease(home.path())
        .env("TRUSTY_MPM_SOCKET", &socket)
        .args(["--", "sleep", "30"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn a holder");
    let holder_pid = holder.id();
    wait_for_holders(home.path(), 1);

    daemon.kill().expect("SIGKILL the daemon");
    let _ = daemon.wait();
    let restarted = spawn_daemon(home.path());

    let refused = build_lease(home.path())
        .env("TRUSTY_MPM_SOCKET", &socket)
        .args(["--wait-secs", "2", "--", "true"])
        .output()
        .expect("a second lease");
    let err = stderr(&refused);
    let holder_ran = pid_alive(holder_pid);
    stop(holder);
    let next = build_lease(home.path())
        .env("TRUSTY_MPM_SOCKET", &socket)
        .args(["--wait-secs", "5", "--", "true"])
        .output()
        .expect("a lease after the holder exits");
    stop(restarted);

    assert!(holder_ran, "the holder was alive during the refusal");
    assert_eq!(refused.status.code(), Some(75), "{err}");
    let holder_line = format!("slot 0: sleep 30 (pid {holder_pid},");
    assert!(err.contains(&holder_line), "missing {holder_line:?}: {err}");
    assert!(
        !err.contains("did not log"),
        "the restarted daemon logged the refusal: {err}"
    );
    assert_eq!(
        next.status.code(),
        Some(0),
        "the slot is released when its holder exits: {}",
        stderr(&next)
    );
}

/// Wait (bounded) for `path` to exist; `false` at the bound.
fn wait_for_file(path: &Path, secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// A one-test crate at `dir` whose test writes `$PROBE_DIR/running` and then
/// waits (at most 60 s) for `$PROBE_DIR/release`.
fn waiting_test_crate(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).expect("crate dir");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"leaseprobe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("src/lib.rs"),
        "#[test]\nfn waits() {\n    let dir = std::path::PathBuf::from(std::env::var(\"PROBE_DIR\").unwrap());\n    \
         std::fs::write(dir.join(\"running\"), \"\").unwrap();\n    for _ in 0..600 {\n        \
         if dir.join(\"release\").exists() {\n            return;\n        }\n        \
         std::thread::sleep(std::time::Duration::from_millis(100));\n    }\n}\n",
    )
    .expect("lib");
}

/// The cargo that runs this suite, else the one on `PATH`.
fn real_cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

/// #8261: cargo releases its build-directory lock
/// (`.cargo-lock`) before it runs the test binaries. So `.cargo-lock` alone
/// cannot tell a slot's live `cargo test` run from an idle directory — the
/// reason a dead holder's record keeps its slot (see `core::build_lease::orphan`).
/// If a future cargo holds the lock through the run, this fails and the
/// record check becomes a second guard rather than the only one.
#[test]
fn cargo_releases_its_build_lock_while_test_binaries_run() {
    use trusty_mpm::core::build_lease::stale_guard::cargo_lock_held;
    let tmp = tempfile::tempdir().expect("tmp");
    let krate = tmp.path().join("probe");
    waiting_test_crate(&krate);
    let target = tmp.path().join("target");
    let run = Command::new(real_cargo())
        .args(["test", "--offline", "--quiet", "--manifest-path"])
        .arg(krate.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .env("PROBE_DIR", tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cargo test");
    let running = wait_for_file(&tmp.path().join("running"), 180);
    let held = cargo_lock_held(&target);
    let lock_exists = target.join("debug/.cargo-lock").is_file();
    std::fs::write(tmp.path().join("release"), "").expect("release");
    let out = run.wait_with_output().expect("cargo test exits");
    assert!(running, "the test never ran: {}", stderr(&out));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(lock_exists, "cargo created its build lock");
    assert!(
        !held,
        "cargo held .cargo-lock while the test binary ran — the orphan record is \
         now a second guard, not the only one"
    );
}

/// #9045: the production guard against a real cargo, beside a 20,000-entry
/// `debug/deps`. A compile in progress reads held, the finished build free.
#[test]
fn a_live_cargo_compile_reads_held_beside_a_large_deps_dir() {
    use trusty_mpm::core::build_lease::stale_guard::cargo_lock_held;
    let tmp = tempfile::tempdir().expect("tmp");
    let krate = tmp.path().join("probe");
    std::fs::create_dir_all(krate.join("src")).expect("crate dir");
    std::fs::write(
        krate.join("Cargo.toml"),
        "[package]\nname = \"leaseprobe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    std::fs::write(krate.join("src/lib.rs"), "pub fn probe() {}\n").expect("lib");
    std::fs::write(
        krate.join("build.rs"),
        "fn main() {\n    let dir = std::path::PathBuf::from(std::env::var(\"PROBE_DIR\").unwrap());\n    \
         std::fs::write(dir.join(\"building\"), \"\").unwrap();\n    for _ in 0..600 {\n        \
         if dir.join(\"release\").exists() {\n            return;\n        }\n        \
         std::thread::sleep(std::time::Duration::from_millis(100));\n    }\n}\n",
    )
    .expect("build script");
    let target = tmp.path().join("target");
    let deps = target.join("debug/deps");
    std::fs::create_dir_all(&deps).expect("deps");
    for i in 0..20_000 {
        std::fs::write(deps.join(format!("libunit{i}-0123456789abcdef.rlib")), "").expect("file");
    }
    let run = Command::new(real_cargo())
        .args(["build", "--offline", "--quiet", "--manifest-path"])
        .arg(krate.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .env("PROBE_DIR", tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cargo build");
    let building = wait_for_file(&tmp.path().join("building"), 180);
    let held = cargo_lock_held(&target);
    std::fs::write(tmp.path().join("release"), "").expect("release");
    let out = run.wait_with_output().expect("cargo build exits");
    assert!(building, "the build script never ran: {}", stderr(&out));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(held, "cargo holds .cargo-lock while it compiles");
    assert!(
        !cargo_lock_held(&target),
        "the finished build left the slot free"
    );
}

/// Give the crate at `dir` a build script that sleeps 1.5 s (#8692).
///
/// Why: the phase flip needs to see cargo's build lock held once. A one-file
/// crate compiled through a warm `sccache` can hold it for less than one
/// 250 ms poll, and a build never seen compiling keeps its capacity by design.
fn slow_compile(dir: &Path) {
    std::fs::write(
        dir.join("build.rs"),
        "fn main() {\n    std::thread::sleep(std::time::Duration::from_millis(1500));\n}\n",
    )
    .expect("build script");
}

/// A one-binary crate at `dir` whose `main` writes `$PROBE_DIR/running` and
/// then waits (at most 60 s) for `$PROBE_DIR/release`: a stand-in server.
fn waiting_bin_crate(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).expect("crate dir");
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"leaseserver\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    std::fs::write(
        dir.join("src/main.rs"),
        "fn main() {\n    let dir = std::path::PathBuf::from(std::env::var(\"PROBE_DIR\").unwrap());\n    \
         std::fs::write(dir.join(\"running\"), \"\").unwrap();\n    for _ in 0..600 {\n        \
         if dir.join(\"release\").exists() {\n            return;\n        }\n        \
         std::thread::sleep(std::time::Duration::from_millis(100));\n    }\n}\n",
    )
    .expect("main");
    slow_compile(dir);
}

/// Whether slot `slot`'s record reads `"phase": "run"` within `secs` (#8692).
fn wait_for_run_phase(home: &Path, slot: u32, secs: u64) -> bool {
    let lock = home
        .join(MPM_DIR_NAME)
        .join(format!("build-slots/slot-{slot}.lock"));
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        let phase = std::fs::read_to_string(&lock)
            .ok()
            .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
            .and_then(|record| record["phase"].as_str().map(str::to_string));
        if phase.as_deref() == Some("run") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The checkout a lease last recorded for slot `slot`, if any.
fn slot_checkout(home: &Path, slot: u32) -> Option<String> {
    std::fs::read_to_string(
        home.join(MPM_DIR_NAME)
            .join(format!("build-slots/slot-{slot}.last")),
    )
    .ok()
}

/// [`waiting_test_crate`] with [`slow_compile`]'s build script.
fn slow_test_crate(dir: &Path) {
    waiting_test_crate(dir);
    slow_compile(dir);
}

/// The target plan a test's first leased build runs under (#8692).
#[derive(Debug, Clone, Copy)]
enum Plan {
    /// The shared dir is inherited and replaced by the lease's slot.
    Slot,
    /// A private `CARGO_TARGET_DIR` the lease keeps.
    Keep,
    /// No `CARGO_TARGET_DIR`: cargo's own `target/`.
    Unset,
}

/// A crate made by `make` for `plan`, and the `CARGO_TARGET_DIR` to inherit.
///
/// What: `Slot` puts the crate at the root of the `acme/widget` repo with
/// the shared directory inherited; `Keep` and `Unset` put it in `probe`, with
/// a private directory or none.
fn crate_for(home: &Path, plan: Plan, make: fn(&Path)) -> (PathBuf, Option<PathBuf>) {
    match plan {
        Plan::Slot => {
            let (repo, _pool, shared) = widget_repo(home);
            make(&repo);
            (repo, Some(shared))
        }
        Plan::Keep => {
            let krate = home.join("probe");
            make(&krate);
            (krate, Some(home.join("private-target")))
        }
        Plan::Unset => {
            let krate = home.join("probe");
            make(&krate);
            (krate, None)
        }
    }
}

/// A leased `cargo <verb> --offline --quiet` in `krate`, inheriting `target`.
fn leased_cargo(home: &Path, krate: &Path, target: Option<&Path>, verb: &str) -> Child {
    let mut cmd = build_lease(home);
    cmd.current_dir(krate)
        .env("PROBE_DIR", home)
        .args(["--", &real_cargo(), verb, "--offline", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = target {
        cmd.env("CARGO_TARGET_DIR", dir);
    }
    cmd.spawn().expect("spawn the first leased build")
}

/// Run a leased `cargo <verb>` over a waiting crate at ceiling 1 and, once
/// its program runs, a second leased build; return the second's output, the
/// first's exit status, whether the program ran, and whether the first's
/// record read phase run within `phase_secs`.
fn second_build_while_the_first_runs(
    home: &Path,
    krate: &Path,
    target: Option<&Path>,
    verb: &str,
    phase_secs: u64,
) -> (Output, std::process::ExitStatus, bool, bool) {
    let mut second = build_lease(home);
    second.args(["--wait-secs", "5", "--", "true"]);
    let (mut outs, status, running, run_phase) =
        builds_while_the_first_runs(home, krate, target, verb, phase_secs, vec![second]);
    (outs.remove(0), status, running, run_phase)
}

/// [`second_build_while_the_first_runs`] with `builds` run in order, once the
/// first's program runs and before it is released (#8692).
fn builds_while_the_first_runs(
    home: &Path,
    krate: &Path,
    target: Option<&Path>,
    verb: &str,
    phase_secs: u64,
    builds: Vec<Command>,
) -> (Vec<Output>, std::process::ExitStatus, bool, bool) {
    let first = leased_cargo(home, krate, target, verb);
    let running = wait_for_file(&home.join("running"), 180);
    let run_phase = wait_for_run_phase(home, 0, phase_secs);
    let outs = builds
        .into_iter()
        .map(|mut build| build.output().expect("a build beside the first"))
        .collect();
    std::fs::write(home.join("release"), "").expect("release");
    let status = first.wait_with_output().expect("the first exits").status;
    (outs, status, running, run_phase)
}

/// The canonical scratch home, as a lease records it for its checkout.
fn canonical(home: &Path) -> Option<String> {
    home.canonicalize()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
}

/// #8692 regression: at ceiling 1, a slot-owned leased `cargo test` whose test
/// binary is running (cargo has dropped `.cargo-lock`) no longer holds compile
/// capacity, so a second leased build is admitted — in slot 1, never in the
/// first's slot 0. Before the fix the second waited and exited 75.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn a_second_build_is_admitted_while_the_first_ones_test_binary_runs_8692() {
    let home = home_with_ceiling_and_cargo(1);
    let (krate, target) = crate_for(home.path(), Plan::Slot, slow_test_crate);
    let (second, first, running, run_phase) =
        second_build_while_the_first_runs(home.path(), &krate, target.as_deref(), "test", 15);
    let err = stderr(&second);
    assert!(running, "the test binary never ran");
    assert_eq!(
        second.status.code(),
        Some(0),
        "a run-phase holder must not hold compile capacity: {err}"
    );
    assert!(run_phase, "the first lease's record never read phase run");
    assert!(first.success(), "the first build exits cleanly: {first:?}");
    assert_eq!(
        slot_checkout(home.path(), 1),
        canonical(home.path()),
        "the second build ran in slot 1, not the run-phase slot 0"
    );
}

/// #8692 PR B (#9223): a `Keep` or `Unset` lease owns its directory by an
/// exclusive dir lock, so once its test binary runs it frees compile capacity
/// like a slot: at ceiling 1 a build elsewhere is admitted. A build into the
/// SAME directory — the same checkout too — still waits and exits 75 naming
/// the lock, so nothing rebuilds binaries those tests use. Before PR B the
/// first lease kept its capacity and the build elsewhere exited 75.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn a_kept_or_unset_dir_lease_frees_capacity_while_its_test_binary_runs_8692() {
    for plan in [Plan::Keep, Plan::Unset] {
        let home = home_with_ceiling_and_cargo(1);
        let (krate, target) = crate_for(home.path(), plan, slow_test_crate);
        let mut elsewhere = build_lease(home.path());
        elsewhere.args(["--wait-secs", "5", "--", "true"]);
        let mut same_dir = build_lease(home.path());
        same_dir
            .current_dir(&krate)
            .args(["--wait-secs", "3", "--", "true"]);
        if let Some(dir) = target.as_deref() {
            same_dir.env("CARGO_TARGET_DIR", dir);
        }
        let (outs, first, running, run_phase) = builds_while_the_first_runs(
            home.path(),
            &krate,
            target.as_deref(),
            "test",
            15,
            vec![elsewhere, same_dir],
        );
        let (elsewhere, same_dir) = (&outs[0], &outs[1]);
        assert!(running, "{plan:?}: the test binary never ran");
        assert!(run_phase, "{plan:?}: the record never read phase run");
        assert_eq!(
            elsewhere.status.code(),
            Some(0),
            "{plan:?}: a run-phase dir-lock holder must not hold capacity: {}",
            stderr(elsewhere)
        );
        let err = stderr(same_dir);
        assert_eq!(
            same_dir.status.code(),
            Some(75),
            "{plan:?}: a build into the owned directory must wait: {err}"
        );
        assert!(
            err.contains(".trusty-checkout.lock")
                && err.contains("held by another lease")
                && err.contains("--wait-secs")
                && err.contains("builders.lease_wait_secs"),
            "{plan:?}: the refusal names the lock: {err}"
        );
        assert!(
            first.success(),
            "{plan:?}: the first build exits: {first:?}"
        );
    }
}

/// #8692 Q1 (owner ruling: refuse when the lock cannot be read): an `Unset`
/// lease whose dir lock cannot be opened — a directory planted at
/// `target/.trusty-checkout.lock` — refuses with exit 75 naming the lock file,
/// and the build never runs. Before PR B the `Unset` plan took no lock and ran.
#[test]
fn an_unreadable_target_dir_lock_refuses_the_build_8692() {
    let home = home_with_ceiling(2, "");
    let krate = home.path().join("probe");
    std::fs::create_dir_all(&krate).expect("crate dir");
    std::fs::write(
        krate.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    let lock = krate.join("target/.trusty-checkout.lock");
    std::fs::create_dir_all(&lock).expect("a directory where the lock file goes");
    let ran = home.path().join("ran");
    let out = build_lease(home.path())
        .current_dir(&krate)
        .args(["--wait-secs", "3", "--", "touch"])
        .arg(&ran)
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(75), "{err}");
    assert!(
        err.contains(".trusty-checkout.lock") && err.contains("cannot be read"),
        "the refusal names the lock file: {err}"
    );
    assert!(!ran.exists(), "the build never runs on a guess: {err}");
}

/// #8692 (Architect condition 2): an `Unset` lease whose `target/` dir lock
/// another process holds waits `--wait-secs`, then exits 75 naming the lock
/// file and the holder's pid and command — or `holder unknown` when the lock
/// file records no live holder. The build never runs.
#[test]
fn a_held_target_dir_lock_exits_75_naming_its_holder_8692() {
    use std::os::fd::AsRawFd;
    let me = std::process::id();
    for (record, want) in [
        (
            format!("pid={me}\ncommand=tm build-lease -- cargo test -p held\n"),
            format!("holder pid {me} running `tm build-lease -- cargo test -p held`"),
        ),
        (String::new(), "holder unknown".to_string()),
    ] {
        let home = home_with_ceiling(2, "");
        let krate = home.path().join("probe");
        std::fs::create_dir_all(krate.join("target")).expect("target dir");
        std::fs::write(
            krate.join("Cargo.toml"),
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .expect("manifest");
        let lock = krate.join("target/.trusty-checkout.lock");
        std::fs::write(&lock, &record).expect("holder record");
        let held = std::fs::File::open(&lock).expect("open the lock");
        // SAFETY: valid descriptor; stands in for the holding lease.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        let ran = home.path().join("ran");
        let started = Instant::now();
        let out = build_lease(home.path())
            .current_dir(&krate)
            .args(["--wait-secs", "1", "--", "touch"])
            .arg(&ran)
            .output()
            .expect("run");
        let err = stderr(&out);
        assert_eq!(out.status.code(), Some(75), "{err}");
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "it waits for the bound"
        );
        assert!(
            err.contains(".trusty-checkout.lock") && err.contains(&want),
            "the refusal names the lock and {want:?}: {err}"
        );
        assert!(!ran.exists(), "the build never runs: {err}");
        drop(held);
    }
}

/// #8692: a slot-owned leased `cargo run` whose program is running (a server)
/// does not hold compile capacity; a second leased build is admitted beside it.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn a_running_cargo_run_server_does_not_hold_capacity_8692() {
    let home = home_with_ceiling_and_cargo(1);
    let (krate, target) = crate_for(home.path(), Plan::Slot, waiting_bin_crate);
    let (second, first, running, run_phase) =
        second_build_while_the_first_runs(home.path(), &krate, target.as_deref(), "run", 15);
    let err = stderr(&second);
    assert!(running, "the server never ran");
    assert_eq!(
        second.status.code(),
        Some(0),
        "a running server must not hold compile capacity: {err}"
    );
    assert!(run_phase, "the server's lease never read phase run");
    assert!(first.success(), "the server exits cleanly: {first:?}");
}

/// #8261, #8692: a holder SIGKILLed while its slot-owned `cargo test` runs the
/// test binary leaves that run alive with no flock and no `.cargo-lock`. Its
/// record says `run`, so the orphan keeps slot 0 — never reused — but holds
/// no compile capacity: at ceiling 1 the next build is admitted into slot 1.
/// Once the orphaned run exits, slot 0 frees and a later lease takes it.
#[test]
// #8692: the unleased census counts every live `tm build-lease` thread on
// Linux, so these never overlap the long-lived 8692 leases.
#[serial_test::serial(lease_processes)]
fn a_sigkilled_run_phase_holder_keeps_its_slot_but_frees_capacity_8692() {
    let home = home_with_ceiling_and_cargo(1);
    let (krate, target) = crate_for(home.path(), Plan::Slot, slow_test_crate);
    let mut holder = leased_cargo(home.path(), &krate, target.as_deref(), "test");
    let running = wait_for_file(&home.path().join("running"), 180);
    let records = wait_for_holders(home.path(), 1);
    let build = u32::try_from(records[0]["child_pid"].as_u64().expect("pid")).expect("pid");
    let slot_dir = PathBuf::from(records[0]["target_dir"].as_str().expect("a slot dir"));
    let run_phase = wait_for_run_phase(home.path(), 0, 15);
    holder.kill().expect("SIGKILL the holder");
    let _ = holder.wait();
    let lock_free = !trusty_mpm::core::build_lease::stale_guard::cargo_lock_held(&slot_dir);
    let admitted = build_lease(home.path())
        .args(["--wait-secs", "5", "--", "true"])
        .output()
        .expect("a second build");
    let orphan_record = std::fs::read_to_string(
        home.path()
            .join(MPM_DIR_NAME)
            .join("build-slots/slot-0.lock"),
    )
    .unwrap_or_default();
    std::fs::write(home.path().join("release"), "").expect("release");
    wait_until_dead(build);
    let got = home.path().join("next-target-dir");
    let mut next_cmd = build_lease(home.path());
    next_cmd
        .current_dir(&krate)
        .args(["--wait-secs", "5", "--"]);
    if let Some(dir) = &target {
        next_cmd.env("CARGO_TARGET_DIR", dir);
    }
    let next = next_cmd
        .args(record_target_dir(&got))
        .output()
        .expect("a build after the run");
    let next_target = std::fs::read_to_string(&got).unwrap_or_default();
    let err = stderr(&admitted);
    assert!(running, "the test binary never ran");
    assert!(run_phase, "the record never read phase run");
    assert!(
        lock_free,
        "the run holds no .cargo-lock while its test runs"
    );
    assert_eq!(
        admitted.status.code(),
        Some(0),
        "a run-phase orphan must not hold compile capacity: {err}"
    );
    assert_eq!(
        slot_checkout(home.path(), 1),
        canonical(home.path()),
        "the orphan's slot 0 is never reused: {err}"
    );
    assert!(
        orphan_record.contains("\"phase\":\"run\""),
        "the orphan's record stays in slot 0: {orphan_record}"
    );
    assert_eq!(
        next.status.code(),
        Some(0),
        "the slot frees once the run exits: {}",
        stderr(&next)
    );
    assert_eq!(
        Path::new(&next_target),
        slot_dir,
        "the freed slot 0 is taken again: {}",
        stderr(&next)
    );
}

/// #6288 step 1: the best-effort decision log goes to the daemon's unix socket
/// (`mpm.build_lease.decision`) and never to TCP — `TRUSTY_MPM_URL` names a
/// listener that must see no connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tm_build_lease_logs_its_decision_over_the_socket() {
    use std::sync::{Arc, Mutex};
    use trusty_common::uds::server::{RpcRouter, RpcServeOptions, serve_until};

    let home = home_with_ceiling(2, "");
    let canary = std::net::TcpListener::bind("127.0.0.1:0").expect("canary");
    canary.set_nonblocking(true).expect("nonblocking");
    let socket = home.path().join("App Support").join("trusty-mpm.sock");
    std::fs::create_dir_all(socket.parent().expect("parent")).expect("socket dir");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let record = Arc::clone(&seen);
    let router = RpcRouter::new().typed::<serde_json::Value, serde_json::Value, _, _>(
        "mpm.build_lease.decision",
        move |params: serde_json::Value| {
            let record = Arc::clone(&record);
            async move {
                record.lock().expect("lock").push(params);
                Ok(serde_json::json!({}))
            }
        },
    );
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_until(
            &listener,
            Arc::new(router),
            RpcServeOptions::default(),
            async {
                let _ = shutdown.await;
            },
        )
        .await;
    });

    let mut cmd = build_lease(home.path());
    cmd.env("TRUSTY_MPM_SOCKET", &socket)
        .env(
            "TRUSTY_MPM_URL",
            format!("http://{}", canary.local_addr().expect("addr")),
        )
        .args(["--", "true"]);
    let out = tokio::task::spawn_blocking(move || cmd.output())
        .await
        .expect("join")
        .expect("run");
    let _ = stop.send(());

    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(!err.contains("did not log"), "{err}");
    let seen = seen.lock().expect("lock");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["verdict"], "admitted");
    assert!(
        matches!(canary.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "the decision log dialled TCP"
    );
}

/// #9239: `tm build-lease status` lists a seed in progress with its slot,
/// owner pid and age, and each slot as seeded or not — and deletes nothing.
#[test]
fn build_lease_status_lists_a_seed_in_progress_9239() {
    let home = home_with_ceiling(2, "");
    let (_repo, pool, _shared) = widget_repo(home.path());
    let repo_dir = pool.join("acme/widget");
    std::fs::create_dir_all(repo_dir.join("slot-0")).expect("slot 0");
    std::fs::write(
        repo_dir.join("slot-0/.trusty-slot-seeded"),
        "#8261 builder slot pool\nstatus: seeded\nseed: ClonedFromShared\n",
    )
    .expect("marker");
    let started = std::time::SystemTime::now() - Duration::from_secs(150);
    let nanos = started
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after epoch")
        .as_nanos();
    let staging = repo_dir.join(format!(".slot-4.seeding.{}.{nanos}", std::process::id()));
    std::fs::create_dir_all(&staging).expect("a seed in progress");

    let out = build_lease(home.path())
        .arg("status")
        .output()
        .expect("status");

    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}{}", stderr(&out));
    assert!(text.starts_with("tm build-lease status: "), "{text}");
    assert!(text.contains("slot-0 seeded"), "{text}");
    assert!(
        text.contains(&format!(
            "seeding slot 4: pid {} (alive), age 2m",
            std::process::id()
        )),
        "{text}"
    );
    assert!(staging.is_dir(), "status deletes nothing: {text}");
}

/// Write `<dir>/debug/<bin>` with an mtime `age_secs` in the past (#10835).
fn built(dir: &Path, bin: &str, age_secs: u64) -> PathBuf {
    let path = dir.join("debug").join(bin);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("debug dir");
    std::fs::write(&path, b"bin").expect("artifact");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(age_secs))
        .expect("mtime");
    path
}

/// A seeded `slot-<index>` in the widget repo's pool.
fn seeded_widget_slot(pool: &Path, index: u32) -> PathBuf {
    let slot = pool.join(format!("acme/widget/slot-{index}"));
    std::fs::create_dir_all(&slot).expect("slot");
    std::fs::write(
        slot.join(".trusty-slot-seeded"),
        "#8261 builder slot pool\nstatus: seeded\nseed: ClonedFromShared\n",
    )
    .expect("marker");
    slot
}

/// #10835: `where` prints the newest artifact across the pool slots and the
/// checkout's own target dir, takes no lease, and has a JSON form.
#[test]
fn build_lease_where_prints_the_newest_slot_binary_10835() {
    let home = home_with_ceiling(2, "");
    let (repo, pool, _shared) = widget_repo(home.path());
    built(&repo.join("target"), "widget", 3_000);
    built(&seeded_widget_slot(&pool, 0), "widget", 1_200);
    let newest = built(&seeded_widget_slot(&pool, 1), "widget", 30);

    let out = build_lease(home.path())
        .current_dir(&repo)
        .args(["where", "widget"])
        .output()
        .expect("where");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}{}", stderr(&out));
    let printed = PathBuf::from(text.trim())
        .canonicalize()
        .expect("a real path");
    assert_eq!(printed, newest.canonicalize().expect("newest"));

    let out = build_lease(home.path())
        .current_dir(&repo)
        .args(["where", "widget", "--json"])
        .output()
        .expect("where --json");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(json["source"], "slot-1", "{json}");
    assert!(json["mtime_unix"].is_u64(), "{json}");
    assert!(
        !home.path().join(MPM_DIR_NAME).join("build-slots").exists()
            && !home.path().join("fallback-store").exists(),
        "where opens no lease store"
    );
}

/// #10835: no artifact is exit 1 with stdout empty and every path searched
/// on stderr — never a guessed path.
#[test]
fn build_lease_where_names_every_dir_when_the_binary_is_absent_10835() {
    let home = home_with_ceiling(2, "");
    let (repo, pool, _shared) = widget_repo(home.path());
    seeded_widget_slot(&pool, 0);

    let out = build_lease(home.path())
        .current_dir(&repo)
        .args(["where", "widget", "--profile", "release"])
        .output()
        .expect("where");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(err.contains("searched:"), "{err}");
    assert!(err.contains("acme/widget/slot-0/release/widget"), "{err}");
    assert!(err.contains("repo/target/release/widget"), "{err}");
}

/// A fake `cargo` whose `test` run reports one target: `passed` run and
/// `filtered` filtered out, with cargo's `Running` line on stderr (#11661).
fn fake_libtest_cargo(dir: &Path, passed: u32, filtered: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).expect("fake bin dir");
    let script = dir.join("cargo");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             [ \"$1\" = test ] || exit 1\n\
             echo '     Running unittests src/lib.rs (/t/debug/deps/widget-d3f97a3eacd4af69)' >&2\n\
             echo 'running {passed} tests'\n\
             echo 'test result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; \
             {filtered} filtered out; finished in 0.00s'\n"
        ),
    )
    .expect("write fake cargo");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");
}

/// #11661 (criterion 2): a `cargo test` that exits 0 while a target ran no
/// test and filtered out every one, with no filter requested, fails the lease
/// loudly naming the target. A requested filter, or a target that ran tests,
/// keeps the build's own exit 0.
#[test]
fn a_cargo_test_target_that_filters_out_every_test_unasked_fails_11661() {
    let home = home_with_ceiling_and_cargo(2);
    let path = |bin: &Path| {
        format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        )
    };
    let run = |bin: &Path, cargo_args: &[&str]| {
        build_lease(home.path())
            .env("PATH", path(bin))
            .args(["--wait-secs", "3", "--", "cargo", "test"])
            .args(cargo_args)
            .output()
            .expect("run")
    };
    let empty = home.path().join("empty-bin");
    fake_libtest_cargo(&empty, 0, 1656);
    let out = run(&empty, &["-p", "widget"]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(65), "{err}");
    assert!(
        err.contains("widget-d3f97a3eacd4af69") && err.contains("1656 filtered out"),
        "the empty target is named: {err}"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("test result: ok. 0 passed"),
        "the build's own output is still forwarded"
    );
    let out = run(&empty, &["-p", "widget", "some_name"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a requested filter: {}",
        stderr(&out)
    );
    let ran = home.path().join("ran-bin");
    fake_libtest_cargo(&ran, 18, 0);
    let out = run(&ran, &["-p", "widget"]);
    assert_eq!(out.status.code(), Some(0), "tests ran: {}", stderr(&out));
}

/// #11661 (criterion 1): a kept (pinned, non-shared) `CARGO_TARGET_DIR` gets
/// the slot's stale-checkout guard. A fingerprint left by another checkout is
/// cleared, so cargo rebuilds instead of running that checkout's binary; the
/// same checkout keeps its fingerprints.
#[test]
fn a_kept_target_dir_last_built_by_another_checkout_rebuilds_11661() {
    let home = home_with_ceiling(2, "");
    let (a, b) = (home.path().join("a"), home.path().join("b"));
    git_repo(&a, None);
    git_repo(&b, None);
    let kept = home.path().join("kept-target");
    let fingerprint = kept.join("debug/.fingerprint/widget-0123456789abcdef");
    let run = |dir: &Path| {
        std::fs::create_dir_all(&fingerprint).expect("fingerprint");
        let out = build_lease(home.path())
            .current_dir(dir)
            .env("CARGO_TARGET_DIR", &kept)
            .args(["--wait-secs", "3", "--", "true"])
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        (fingerprint.exists(), stderr(&out))
    };
    let (kept_fp, err) = run(&a);
    assert!(
        !kept_fp,
        "an unrecorded checkout's fingerprints are cleared: {err}"
    );
    let (kept_fp, err) = run(&a);
    assert!(kept_fp, "the same checkout keeps its fingerprints: {err}");
    let (kept_fp, err) = run(&b);
    assert!(
        !kept_fp && err.contains(&a.canonicalize().expect("a").display().to_string()),
        "another checkout's fingerprints are cleared and the checkout named: {err}"
    );
}

/// #11661 (critic item 2): a leased command that wraps its `cargo test` in a
/// shell cannot have its filter read, so the empty-target check does not run
/// — and the lease says so on stderr instead of skipping it silently.
#[test]
fn a_wrapped_cargo_test_says_the_empty_target_check_did_not_run_11661() {
    let home = home_with_ceiling(2, "");
    let out = build_lease(home.path())
        .args([
            "--wait-secs",
            "3",
            "--",
            "sh",
            "-c",
            "true cargo test -p widget",
        ])
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains("empty-test-target check (#11661) did not run"),
        "the skipped check is named: {err}"
    );
}

/// #11661 (critic item 6): with no lease to take, a build that runs UNLEASED
/// in a kept `CARGO_TARGET_DIR` still gets the stale-checkout guard.
#[test]
#[serial_test::serial(lease_processes)]
fn an_unleased_build_in_a_kept_target_dir_is_still_guarded_11661() {
    let home = home_with_ceiling(64, "");
    // The production resolver names the store this test makes unusable.
    let store = trusty_mpm::core::build_lease::store::canonical_path(home.path());
    std::fs::write(store, "a file").expect("file");
    let blocker = home.path().join("tmp-is-a-file");
    std::fs::write(&blocker, "x").expect("file");
    let kept = home.path().join("kept-target");
    let fingerprint = kept.join("debug/.fingerprint/widget-0123456789abcdef");
    std::fs::create_dir_all(&fingerprint).expect("fingerprint");
    let out = build_lease(home.path())
        .env("TMPDIR", blocker.join("sub"))
        .env("TRUSTY_MPM_TEST_BUILD_SLOT_FALLBACK", blocker.join("store"))
        .env("CARGO_TARGET_DIR", &kept)
        .args(["--wait-secs", "3", "--", "true"])
        .output()
        .expect("run");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("UNLEASED"), "the build ran unleased: {err}");
    assert!(
        !fingerprint.exists(),
        "an unrecorded checkout's fingerprints are cleared: {err}"
    );
}

/// #11661 (Architect ruling 23:30Z): a build outside the lease, from another
/// checkout, rewrites a unit's fingerprint in a kept directory whose marker
/// still names checkout A. A's next lease must not trust the marker alone:
/// the seal its last lease wrote no longer matches, so it clears. A lease
/// after only A's own leased builds clears nothing.
#[test]
fn an_unleased_build_of_another_checkout_cannot_pass_as_this_one_11661() {
    let home = home_with_ceiling(2, "");
    let a = home.path().join("a");
    git_repo(&a, None);
    let kept = home.path().join("kept-target");
    let unit = kept.join("debug/.fingerprint/widget-0123456789abcdef");
    let file = unit.join("lib-widget");
    let lease = |build: &[String]| {
        let out = build_lease(home.path())
            .current_dir(&a)
            .env("CARGO_TARGET_DIR", &kept)
            .args(["--wait-secs", "3", "--"])
            .args(build)
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        stderr(&out)
    };
    // A's leased build writes the unit's fingerprint.
    let build = format!(
        "mkdir -p '{}' && printf 0123456789abcdef > '{}'",
        unit.display(),
        file.display()
    );
    lease(&["sh".into(), "-c".into(), build]);
    assert!(file.exists(), "A's build wrote its fingerprint");
    let err = lease(&["true".into()]);
    assert!(
        file.exists(),
        "no spurious clear after A's own lease: {err}"
    );
    // Checkout B rebuilds the unit with no lease: same name and size, new mtime.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "0123456789abcdef").expect("B's unleased build");
    let err = lease(&["true".into()]);
    assert!(
        !file.exists(),
        "A's next lease clears what the unleased build wrote: {err}"
    );
    assert!(err.contains("changed since"), "the reason is named: {err}");
}
