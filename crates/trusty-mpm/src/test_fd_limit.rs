//! A bounded fd limit for the lib test binary (#14380).
//!
//! Why: on macOS every child spawned through `trusty_common::child_fds` checks
//! each descriptor up to the process fd limit (at most 65,536) between `fork`
//! and `exec`. Until its `exec` it also holds a copy of every pipe its siblings
//! have open. From a shell whose `ulimit -n` is 1,048,576, parallel tests kept
//! children there for up to four seconds, so a sibling's git had exited while
//! its pipe stayed open past the 2 s drain wait. Tests that need a healthy git
//! then failed; the same tests pass at 1,024.
//! On Linux, sysinfo sets the soft limit to the hard limit once per process, at
//! its first process listing. The hook makes that happen first, then lowers.
//! What: lowers the soft limit to [`MAX_TEST_FDS`] before `main`. It leaves no
//! limit above its starting value, and it leaves the hard limit alone.
//! Test: `tests::the_lib_test_binary_runs_under_a_bounded_fd_limit`,
//! `tests::a_sysinfo_process_listing_leaves_the_fd_limit_bounded`.

use std::sync::OnceLock;

/// The soft fd limit the tests run under: the usual Linux default.
const MAX_TEST_FDS: libc::rlim_t = 1024;

/// The limits this process started with, recorded by [`bound_fd_limit`].
static START_LIMITS: OnceLock<libc::rlimit> = OnceLock::new();

/// This process's fd limits, or `None` when they cannot be read.
fn fd_limits() -> Option<libc::rlimit> {
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limits` is a valid, writable `rlimit` that outlives the call.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) };
    (rc == 0).then_some(limits)
}

/// Lower the soft fd limit before libtest starts a test thread.
#[ctor::ctor]
fn bound_fd_limit() {
    let Some(mut limits) = fd_limits() else {
        return;
    };
    START_LIMITS.get_or_init(|| limits);
    let soft = limits.rlim_cur.min(MAX_TEST_FDS);
    // #14380: spends sysinfo's one raise here and caps the `/proc` files it keeps
    // open at half the limit, its own rule. Off Linux it only returns `false`.
    let raised = sysinfo::set_open_files_limit((soft / 2) as isize);
    if raised || limits.rlim_cur > soft {
        limits.rlim_cur = soft;
        // SAFETY: `limits` is a valid `rlimit`; lowering the soft limit needs no
        // privilege. A refusal leaves the old limit, which the test reports.
        unsafe {
            libc::setrlimit(libc::RLIMIT_NOFILE, &limits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lib_test_binary_runs_under_a_bounded_fd_limit() {
        let limits = fd_limits().expect("read the fd limit");
        assert!(limits.rlim_cur <= MAX_TEST_FDS, "{}", limits.rlim_cur);
    }

    /// Lists the processes itself, so it does not depend on which test ran first.
    #[test]
    fn a_sysinfo_process_listing_leaves_the_fd_limit_bounded() {
        let listed =
            sysinfo::System::new().refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        assert!(listed > 0, "sysinfo listed no process");

        let start = START_LIMITS.get().expect("the hook recorded the limits");
        let now = fd_limits().expect("read the fd limit");
        let bound = start.rlim_cur.min(MAX_TEST_FDS);
        assert!(now.rlim_cur <= bound, "{} > {bound}", now.rlim_cur);
        assert_eq!(now.rlim_max, start.rlim_max, "the hard limit moved");
    }
}
