//! `tctl upgrade --check` fails closed when crates.io is unreachable (#12474).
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
//! Test: `check_with_unreachable_crates_io_exits_nonzero_and_names_members`.

use std::process::Command;

/// A loopback port with no listener: bind, read the port, drop the socket.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("local addr").port()
}

/// Why (#12474): every failed lookup must surface, not read as up to date.
/// What: all crates.io requests go to a dead proxy; the command must exit
/// non-zero, say "could not check", name `trusty-search`, and must not print
/// the up-to-date line.
/// Test: This is the test.
#[test]
fn check_with_unreachable_crates_io_exits_nonzero_and_names_members() {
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
    let out = cmd
        .args(["upgrade", "--check"])
        .output()
        .expect("spawn trusty-installer");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_ne!(
        out.status.code(),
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
