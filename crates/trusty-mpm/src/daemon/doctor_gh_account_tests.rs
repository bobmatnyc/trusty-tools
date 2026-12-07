//! Unit tests for the `gh_account` doctor check — every branch of
//! `build_gh_account_check`, driven by a constructed [`GhAuthProbe`] so no live
//! `gh` is needed.
//! Test: this module IS the test suite for `super`.

#[cfg(unix)]
use std::time::{Duration, Instant};

use super::*;

/// An answered probe carrying `active` and `logged_in` — the shape
/// [`build_gh_account_check`] folds (#5032 changed it from two loose arguments).
fn answered(active: Option<&str>, logged_in: &[&str]) -> GhAuthProbe {
    GhAuthProbe::Answered(GhAccountStatus {
        active: active.map(str::to_string),
        logged_in: logged_in.iter().map(|s| s.to_string()).collect(),
    })
}

#[test]
fn build_gh_account_check_single_ok() {
    // A single clear active account is healthy (Ok), naming the login.
    let check = build_gh_account_check(answered(Some("bobmatnyc"), &["bobmatnyc"]));
    assert_eq!(check.status, CheckStatus::Ok);
    assert_eq!(check.name, "gh_account");
    assert!(check.message.contains("bobmatnyc"));
}

#[test]
fn build_gh_account_check_multi_warn() {
    // Multiple logged-in accounts is the ambiguity that hid the admin-merge
    // bug: Warn, name both accounts, and point at `gh auth switch`.
    let check = build_gh_account_check(answered(Some("acme-admin"), &["acme-admin", "bobmatnyc"]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("acme-admin"));
    assert!(check.message.contains("bobmatnyc"));
    assert!(check.message.contains("gh auth switch"));
}

#[test]
fn build_gh_account_check_unauthenticated_warn() {
    // No account at all: Warn (advisory), not Fail, pointing at `gh auth login`.
    let check = build_gh_account_check(answered(None, &[]));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("not authenticated"));
    assert!(check.message.contains("gh auth login"));
}

#[test]
fn build_gh_account_check_inconclusive_is_not_unauthenticated() {
    // #5032: a probe that could not finish must read as UNKNOWN. It must not
    // claim the definite negative the unauthenticated arm claims.
    let check = build_gh_account_check(GhAuthProbe::Inconclusive(
        "`gh auth status` did not answer within 5s".to_string(),
    ));
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("UNKNOWN"));
    assert!(check.message.contains("did not answer"));
    assert!(!check.message.contains("gh is not authenticated"));
    assert!(!check.message.contains("gh auth login"));
    // The two states must be distinguishable in the rendered output.
    assert_ne!(
        check.message,
        build_gh_account_check(answered(None, &[])).message
    );
}

#[test]
fn gh_account_check_is_advisory_only() {
    // Every branch must be advisory — never a hard Fail.
    for check in [
        build_gh_account_check(answered(Some("a"), &["a"])),
        build_gh_account_check(answered(Some("a"), &["a", "b"])),
        build_gh_account_check(answered(None, &[])),
        build_gh_account_check(answered(None, &["a"])),
        build_gh_account_check(GhAuthProbe::Inconclusive("timed out".to_string())),
    ] {
        assert_ne!(
            check.status,
            CheckStatus::Fail,
            "gh_account must never Fail"
        );
    }
}

/// Kills the stub `gh` on drop, so a red run leaves no sleeper behind.
#[cfg(unix)]
struct KillOnDrop(Option<u32>);

#[cfg(unix)]
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0.and_then(|p| libc::pid_t::try_from(p).ok()) {
            // SAFETY: `kill` takes no pointers; a stale pid only yields ESRCH.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// The pid the stub `gh` wrote to `pid_file`, polled until `bound` elapses.
#[cfg(unix)]
fn wait_for_pid(pid_file: &std::path::Path, bound: Duration) -> Option<u32> {
    let end = Instant::now() + bound;
    loop {
        let pid = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|s| s.trim().parse().ok());
        if pid.is_some() || Instant::now() >= end {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// #12943: a `gh auth status` that hangs is killed at the probe's bound, and
/// the row reads UNKNOWN — never Ok — with no `gh` child left running.
#[cfg(unix)]
#[test]
fn a_hung_gh_auth_status_is_killed_at_the_row_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("gh.pid");
    let script = format!(
        "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
        pid_file.display()
    );
    trusty_common::exec_stub::write_executable(&dir.path().join("gh"), script)
        .expect("write stub gh");
    // The stub dir leads the child's `PATH`; this process's env is untouched.
    let cmd = crate::core::gh_shim_path::bind_gh_path(
        trusty_common::gh::GhCommand::new(["auth", "status"]),
        &[(
            crate::core::gh_session_shim::GH_SHIM_ENV.to_string(),
            dir.path().to_string_lossy().into_owned(),
        )],
        &[],
    );

    // Long enough for a fresh stub's first exec on macOS to write its pid.
    let bound = Duration::from_secs(2);
    let started = Instant::now();
    let probe = crate::core::gh_login_probe::probe_gh_auth_command(&cmd, bound);
    let elapsed = started.elapsed();
    let pid = wait_for_pid(&pid_file, Duration::from_secs(5));
    let _guard = KillOnDrop(pid);
    let check = build_gh_account_check(probe);

    assert_eq!(check.name, "gh_account");
    assert_ne!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(check.message.contains("UNKNOWN"), "{}", check.message);
    assert!(
        check.message.contains("did not answer"),
        "{}",
        check.message
    );
    assert!(
        elapsed < bound + Duration::from_secs(2),
        "the probe ran {elapsed:?} against a {bound:?} bound"
    );
    let pid = pid.unwrap_or_else(|| {
        panic!(
            "the stub gh never wrote {}, so the test cannot tell whether it was killed",
            pid_file.display()
        )
    });
    assert!(
        !crate::core::daemon_identity::pid_alive(pid),
        "the stub gh (pid {pid}) is still running after the probe returned"
    );
}
