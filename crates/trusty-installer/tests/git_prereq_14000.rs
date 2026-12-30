//! `tctl install` refuses before placing anything when git is missing (#14000).
//!
//! Why: on a host without git, `tctl install` placed every binary and then
//! `tm fleet init --no-launch` ran `git init` and exited 1. tctl listed git as
//! warn-only.
//! What: runs the real binary with `env_clear`, a temp `HOME`/`CARGO_HOME`/
//! `TMPDIR`, every proxy pointed at a closed loopback port (no request leaves
//! the host), and a `PATH` holding only stub tools, as
//! `python_prereq_13349.rs` does. python3 and tmux are stubbed so the run
//! passes the python3 check and the tmux gate; only git is absent. No package
//! manager is on the stub `PATH`, so the prerequisite phase cannot
//! auto-install git.
//! Test: `a_missing_git_stops_tctl_install_before_anything_is_placed_14000`.

#![cfg(unix)]

use std::path::Path;
use std::process::Command;

/// A loopback port with no listener: bind, read the port, drop the socket.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.local_addr().expect("local addr").port()
}

/// Writes a mode-0755 `#!/bin/sh` stub named `name` into `dir`.
fn stub(dir: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

/// Why (#14000): without git, `tctl install` placed every binary and then
/// failed in `tm fleet init`'s `git init`.
/// What: python3, tmux, claude and rtk stubbed, no git on `PATH`; exit 3 with
/// exactly one `tctl install: git ...` refusal line naming the fix, no
/// Architect setup line, and nothing placed under `CARGO_HOME` or `HOME`.
/// Test: This is the test.
#[test]
fn a_missing_git_stops_tctl_install_before_anything_is_placed_14000() {
    let sandbox = tempfile::tempdir().expect("tempdir");
    let root = sandbox.path();
    for dir in ["home", "cargo", "tmp", "bin"] {
        std::fs::create_dir(root.join(dir)).expect("mkdir");
    }
    let bin = root.join("bin");
    for tool in ["claude", "rtk", "tmux"] {
        stub(&bin, tool, &format!("echo '{tool} 1.0.0'"));
    }
    stub(&bin, "python3", "exit 0");

    let proxy = format!("http://127.0.0.1:{}", closed_port());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-installer"));
    cmd.env_clear()
        .env("PATH", &bin)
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
        .args(["--yes", "install", "trusty-mpm"])
        .output()
        .expect("spawn trusty-installer");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let refusals: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("tctl install: git "))
        .collect();
    assert_eq!(refusals.len(), 1, "one git refusal line\nstderr: {stderr}");
    assert!(
        refusals[0].contains("apt-get install git") && refusals[0].contains("brew install git"),
        "the line names how to install git: {}",
        refusals[0]
    );
    assert!(
        !stderr.contains("tmux is required"),
        "tmux is stubbed, so the tmux gate passes\nstderr: {stderr}"
    );

    let all = format!("{stdout}{stderr}");
    assert!(
        !all.contains("architect setup:"),
        "tm fleet init must not run\n{all}"
    );
    let cargo_home: Vec<_> = std::fs::read_dir(root.join("cargo"))
        .expect("read cargo home")
        .collect();
    assert!(
        cargo_home.is_empty(),
        "nothing may be placed: {cargo_home:?}"
    );
    let home = root.join("home");
    for dir in ["trusty-mpm-projects", ".trusty-mpm", ".trusty-tools"] {
        assert!(!home.join(dir).exists(), "{dir} must not be created");
    }
}
