//! #12473 regression tests: `--yes` never runs a remote installer script, and
//! the Claude Code fetches tctl still starts are bounded and fail closed.
//!
//! Why: `tctl --yes install` piped `https://claude.ai/install.sh` to `sh`
//! unprompted and, on a blocked network, waited ~150s before failing.
//! What: drive `run_prereq_phase_with` with a recording exec seam, and run the
//! claude hint command under `sh` with a stub `curl` first on `PATH`. No test
//! here reaches the network or runs a real `curl | sh`.
//! Test: this module.

use super::exec_heartbeat::run_captured_with_heartbeat;
use super::hints::{install_hint_for, Os, PkgMgr, PlatformInfo};
use super::phase::{run_prereq_phase_with, PrereqPhaseConfig};
use super::privilege::Privilege;
use std::cell::RefCell;
use std::time::{Duration, Instant};

const SCRIPT_URL: &str = "https://claude.ai/install.sh";

fn linux_apt_no_npm() -> PlatformInfo {
    PlatformInfo {
        os: Os::Linux,
        pkg_mgr: Some(PkgMgr::Apt),
        npm_available: false,
        privilege: Privilege::Sudo,
    }
}

/// Why: #1818 and #12473 — `--yes` is no consent to fetch and run a script.
/// What: `yes` on, no TTY, claude absent, no npm. Asserts the exec seam saw no
/// command, claude stays in `still_missing`, and tmux (a package manager
/// install) is still attempted, per #3821.
/// Test: this is the test.
#[test]
fn yes_never_runs_remote_install_script() {
    let ran: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let selected = vec!["trusty-mpm".to_owned()];
    let config = PrereqPhaseConfig {
        selected: &selected,
        yes: true,
        json: false,
    };
    let result = run_prereq_phase_with(
        &config,
        &linux_apt_no_npm(),
        &[],
        &|bin| bin != "claude" && bin != "tmux",
        &|_| None,
        &|cmd| {
            ran.borrow_mut().push(cmd.to_owned());
            Ok(())
        },
        &|| false,
        &|_| panic!("must not prompt under --yes"),
    );
    let ran = ran.into_inner();
    assert!(
        !ran.iter().any(|c| c.contains(SCRIPT_URL)),
        "--yes ran a remote installer script: {ran:?}"
    );
    assert!(
        ran.iter().any(|c| c.contains("apt-get install -y tmux")),
        "--yes must still run the tmux package-manager install, ran: {ran:?}"
    );
    let claude = result
        .still_missing
        .iter()
        .find(|m| m.binary == "claude")
        .expect("claude must stay missing under --yes");
    assert!(
        claude.hint.contains("claude.ai/download"),
        "{}",
        claude.hint
    );
    assert!(claude.detail.is_none(), "no install attempt was made");
}

/// Why: #12473 — the consented script fetch hung ~150s on a dead network, and
/// `curl … | sh` exits 0 when curl fails, so a failed fetch read as success.
/// What: a stub `curl` that records its argv and exits 7 (connect failed) sits
/// first on `PATH`. Runs the claude hint command through `sh -c`. Asserts the
/// run returns `Err` naming the URL, and that curl was given `--max-time` of
/// 30s or less plus a `--connect-timeout`.
/// Test: this is the test.
#[cfg(unix)]
#[test]
fn claude_script_fetch_fails_fast_and_closed_on_dead_network() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let args_file = dir.path().join("curl.args");
    let stub = dir.path().join("curl");
    let body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n\
         echo 'curl: (7) Failed to connect to claude.ai port 443' >&2\nexit 7\n",
        args_file.display()
    );
    std::fs::write(&stub, body).expect("write stub curl");
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");

    let hint = install_hint_for("claude", &linux_apt_no_npm());
    let cmd = hint
        .auto_cmd
        .expect("claude has a script route without npm");
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(&cmd)
        .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()));
    let start = Instant::now();
    let outcome = run_captured_with_heartbeat(command, "claude", Duration::from_secs(60), |_| {});
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "fetch was not bounded"
    );

    let err = match outcome {
        Ok(()) => panic!("a failed script download must not report success; cmd: {cmd}"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains(SCRIPT_URL), "error must name the URL: {err}");

    let args = std::fs::read_to_string(&args_file).expect("stub curl was invoked");
    let argv: Vec<&str> = args.lines().collect();
    assert!(argv.contains(&"--connect-timeout"), "argv: {argv:?}");
    let max_time = argv
        .iter()
        .position(|a| *a == "--max-time")
        .and_then(|i| argv.get(i + 1))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("curl lacks --max-time: {argv:?}"));
    assert!(max_time <= 30, "--max-time {max_time} exceeds 30s");
}

/// Why: #12473 — npm's registry fetch is the one remaining claude-path fetch
/// `--yes` may start, and npm's defaults retry for minutes on a dead network.
/// What: asserts the npm route sets `--fetch-timeout` of 30000ms or less and
/// `--fetch-retries=0`.
/// Test: this is the test.
#[test]
fn claude_npm_fetch_is_bounded() {
    let platform = PlatformInfo {
        npm_available: true,
        ..linux_apt_no_npm()
    };
    let cmd = install_hint_for("claude", &platform)
        .auto_cmd
        .expect("npm route");
    let timeout_ms = cmd
        .split_whitespace()
        .find_map(|w| w.strip_prefix("--fetch-timeout="))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("npm lacks --fetch-timeout: {cmd}"));
    assert!(timeout_ms <= 30_000, "fetch timeout {timeout_ms}ms > 30s");
    assert!(cmd.contains("--fetch-retries=0"), "{cmd}");
}
