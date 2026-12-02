//! `tctl upgrade` and `tctl upgrade --check` fail closed when crates.io is
//! unreachable (#12474).
//!
//! Why: with the network blocked, `--check` printed "All stable-set tools are
//! up to date." and exited 0, because a failed lookup read as "no newer
//! release".
//!
//! What: runs the binary in a sandboxed home with every proxy variable pointed
//! at a closed loopback port, so each crates.io request fails at once and no
//! request leaves the host. Asserts a non-zero exit, "could not check", and a
//! named stable-set member.
//!
//! Test: `check_with_unreachable_crates_io_exits_nonzero_and_names_members`,
//! `upgrade_with_unreachable_crates_io_applies_nothing_and_exits_nonzero`.

use std::process::Command;

/// A loopback port with no listener: bind, read the port, drop the socket.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("local addr").port()
}

/// Output of `trusty-installer <args>` in a sandboxed home, with every proxy
/// variable pointed at a closed loopback port. Returns (exit code, stdout,
/// stderr, sandbox) — the sandbox is kept alive for inspection.
fn run_with_dead_proxy(args: &[&str]) -> (Option<i32>, String, String, tempfile::TempDir) {
    let sandbox = tempfile::tempdir().expect("tempdir");
    let root = sandbox.path();
    for dir in ["home", "cargo", "tmp"] {
        std::fs::create_dir(root.join(dir)).expect("mkdir");
    }
    let proxy = format!("http://127.0.0.1:{}", closed_port());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-installer"));
    cmd.env_clear()
        // No trusty binary on PATH: every member reads as not installed.
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("CARGO_HOME", root.join("cargo"))
        .env("TMPDIR", root.join("tmp"))
        .env("TRUSTY_NO_UPDATE_CHECK", "1");
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        cmd.env(var, &proxy);
    }
    let out = cmd.args(args).output().expect("spawn trusty-installer");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        sandbox,
    )
}

/// Why (#12474): every failed lookup must surface, not read as up to date.
/// What: all crates.io requests go to a dead proxy; the command must exit
/// non-zero, say "could not check", name `trusty-search`, and must not print
/// the up-to-date line.
/// Test: This is the test.
#[test]
fn check_with_unreachable_crates_io_exits_nonzero_and_names_members() {
    let (code, stdout, stderr, _sandbox) = run_with_dead_proxy(&["upgrade", "--check"]);
    assert_ne!(
        code,
        Some(0),
        "a failed lookup must not exit 0\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("could not check"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("trusty-search"),
        "the failed member must be named\nstdout: {stdout}"
    );
    assert!(
        !stdout.contains("up to date"),
        "a failed lookup must never read as up to date\nstdout: {stdout}"
    );
}

/// Why (#12474): `tctl upgrade` (no `--check`) read every failed lookup as
/// "All stable-set tools are up to date." and exited 0.
/// What: `--yes upgrade` with every lookup failing must exit non-zero, say
/// "could not check", name `trusty-search`, never print the up-to-date line,
/// and place nothing under the sandboxed `CARGO_HOME`.
/// Test: This is the test.
#[test]
fn upgrade_with_unreachable_crates_io_applies_nothing_and_exits_nonzero() {
    let (code, stdout, stderr, sandbox) = run_with_dead_proxy(&["--yes", "upgrade"]);
    assert_ne!(
        code,
        Some(0),
        "a failed lookup must not exit 0\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("could not check"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("trusty-search"),
        "the failed member must be named\nstdout: {stdout}"
    );
    assert!(
        !stdout.contains("up to date") && !stderr.contains("up to date"),
        "a failed lookup must never read as up to date\nstdout: {stdout}\nstderr: {stderr}"
    );
    let cargo_home = sandbox.path().join("cargo");
    let placed: Vec<_> = std::fs::read_dir(&cargo_home)
        .expect("read cargo home")
        .collect();
    assert!(placed.is_empty(), "nothing may be applied: {placed:?}");
}
