//! `tctl install` checks for python3 before anything that needs it (#13349).
//!
//! Why: on a clean ubuntu:26.04 host without python3, `tctl install --yes`
//! placed every binary and then failed in `tm fleet init`, whose Intent
//! Ledger step runs `python3 datg.py`. #13045 fixed that inside tm, which the
//! installer downloads as a published release that predates the fix.
//! What: runs the real binary with `env_clear`, a temp `HOME`/`CARGO_HOME`/
//! `TMPDIR`, every proxy pointed at a closed loopback port (no request leaves
//! the host), and a `PATH` holding only stub tools, so the host's own python3
//! is never seen. The credential sandbox's own rule for a spawned child is
//! `env_clear` plus an allowlist, so no in-process sandbox is needed.
//! tmux is left off the stub `PATH` on purpose: the step after the python3
//! check is the prerequisite phase, whose tmux gate stops `--yes` before any
//! download (#3821), so the "present" case shows the next step was reached
//! without installing anything.
//! Test: `a_missing_python3_stops_tctl_install_before_anything_is_placed_13349`,
//! `a_present_python3_lets_tctl_install_reach_the_prereq_phase_13349`,
//! `a_python3_older_than_3_9_stops_tctl_install_13349`,
//! `a_missing_python3_and_tmux_give_one_refusal_naming_both_14038`.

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

/// The run's exit code, stdout, stderr, and the sandbox kept for inspection.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    sandbox: tempfile::TempDir,
}

/// `trusty-installer --yes install trusty-mpm` with a stub-only `PATH`.
/// `python3` is the body of a python3 stub, or `None` for no python3 at all.
fn install_with(python3: Option<&str>) -> Run {
    let sandbox = tempfile::tempdir().expect("tempdir");
    let root = sandbox.path();
    for dir in ["home", "cargo", "tmp", "bin"] {
        std::fs::create_dir(root.join(dir)).expect("mkdir");
    }
    let bin = root.join("bin");
    for tool in ["git", "claude", "rtk"] {
        stub(&bin, tool, &format!("echo '{tool} 1.0.0'"));
    }
    if let Some(body) = python3 {
        stub(&bin, "python3", body);
    }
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
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        sandbox,
    }
}

/// The lines of `text` that name python3.
fn python_lines(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.contains("python3")).collect()
}

/// Asserts the run placed nothing and never reached the Architect setup.
fn assert_nothing_placed(run: &Run) {
    let all = format!("{}{}", run.stdout, run.stderr);
    assert!(
        !all.contains("architect setup:"),
        "tm fleet init must not run\n{all}"
    );
    let cargo_home: Vec<_> = std::fs::read_dir(run.sandbox.path().join("cargo"))
        .expect("read cargo home")
        .collect();
    assert!(
        cargo_home.is_empty(),
        "nothing may be placed: {cargo_home:?}"
    );
    let home = run.sandbox.path().join("home");
    for dir in ["trusty-mpm-projects", ".trusty-mpm", ".trusty-tools"] {
        assert!(!home.join(dir).exists(), "{dir} must not be created");
    }
}

/// Why (#13349): without python3, `tctl install` placed every binary and then
/// failed in `tm fleet init`.
/// What: no python3 on `PATH`; exit 3, exactly one stderr line naming python3
/// and how to install it, before the tmux gate, with nothing placed and no
/// Architect setup line.
/// Test: This is the test.
#[test]
fn a_missing_python3_stops_tctl_install_before_anything_is_placed_13349() {
    let run = install_with(None);
    assert_eq!(
        run.code,
        Some(3),
        "stdout: {}\nstderr: {}",
        run.stdout,
        run.stderr
    );
    let lines = python_lines(&run.stderr);
    assert_eq!(lines.len(), 1, "one python3 line\nstderr: {}", run.stderr);
    assert!(
        lines[0].contains("python3 not found on PATH")
            && lines[0].contains("apt-get install python3"),
        "the line names the tool and the fix: {}",
        lines[0]
    );
    assert!(
        !run.stderr.contains("tmux is required"),
        "the python3 check runs before the prerequisite phase\nstderr: {}",
        run.stderr
    );
    assert_nothing_placed(&run);
}

/// Why (#13349): with python3 present, install must behave as before.
/// What: a python3 stub that answers the version probe; the run passes the
/// check and stops at the next step, the tmux gate (tmux is absent), with no
/// python3 line and nothing placed.
/// Test: This is the test.
#[test]
fn a_present_python3_lets_tctl_install_reach_the_prereq_phase_13349() {
    let run = install_with(Some("exit 0"));
    assert!(
        run.stderr.contains("tmux is required"),
        "the run reaches the prerequisite phase\nstdout: {}\nstderr: {}",
        run.stdout,
        run.stderr
    );
    assert!(
        python_lines(&run.stderr).is_empty(),
        "no python3 refusal\nstderr: {}",
        run.stderr
    );
    assert_nothing_placed(&run);
}

/// Why (#13349): the Architect scripts need Python 3.9 (`str.removeprefix`
/// in `task_tag.py`; `architect_config.py` says "Python 3.9+").
/// What: a python3 stub whose version probe exits 1; exit 3 and one line
/// naming the 3.9 minimum, nothing placed.
/// Test: This is the test.
#[test]
fn a_python3_older_than_3_9_stops_tctl_install_13349() {
    let run = install_with(Some("exit 1"));
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);
    let lines = python_lines(&run.stderr);
    assert_eq!(lines.len(), 1, "one python3 line\nstderr: {}", run.stderr);
    assert!(lines[0].contains("3.9"), "names the minimum: {}", lines[0]);
    assert_nothing_placed(&run);
}

/// Why (#14038): with python3 and tmux both missing, the user saw only the
/// python3 refusal, fixed it, re-ran, and only then saw the tmux one.
/// What: no python3 and no tmux on `PATH` (git, claude, rtk stubbed); exit 3
/// with one refusal whose header counts two missing prerequisites, followed
/// by one item naming python3 and its fix and one naming tmux and its fix,
/// and nothing placed.
/// Test: This is the test.
#[test]
fn a_missing_python3_and_tmux_give_one_refusal_naming_both_14038() {
    let run = install_with(None);
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);
    let lines: Vec<&str> = run.stderr.lines().collect();
    let headers: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains("prerequisites are missing"))
        .collect();
    assert_eq!(headers.len(), 1, "one refusal\nstderr: {}", run.stderr);
    let header = lines[headers[0]];
    assert!(
        header.starts_with("tctl install: 2 prerequisites are missing"),
        "the header counts both: {header}"
    );
    let items: Vec<&str> = lines[headers[0] + 1..]
        .iter()
        .take_while(|l| l.starts_with("  - "))
        .copied()
        .collect();
    assert_eq!(items.len(), 2, "two items\nstderr: {}", run.stderr);
    assert!(
        items[0].contains("python3 not found on PATH")
            && items[0].contains("apt-get install python3"),
        "python3 and its fix: {}",
        items[0]
    );
    assert!(
        items[1].contains("tmux not found on PATH") && items[1].contains("Install tmux"),
        "tmux and its fix: {}",
        items[1]
    );
    assert_nothing_placed(&run);
}
