//! Stub `gh` executables for tests that run a real `gh` child (#12964).
//!
//! Why: the hang tests for the `gh_account` doctor row (#12943), the
//! `issue_audit` row (#12445) and the sibling probes (#12964) each need a `gh`
//! that hangs, answers, or is missing, plus a check that the hung one was
//! killed. One copy here replaces the copies those test files carried.
//! What: [`StubGh`] writes a `gh` shell script into its own temp dir; the script
//! appends its pid to a file, then runs its body. [`StubGh::path`] is a `PATH`
//! that finds the stub first; this process's own environment is only read.
//! [`StubGh::assert_reaped`] fails when the first run is still alive. Dropping a
//! stub SIGKILLs every pid it recorded unless [`StubGh::assert_reaped`] already
//! saw them dead, so a failed assertion leaves no sleeper behind.
//! Test: `a_hung_gh_auth_status_is_killed_at_the_row_bound`,
//! `a_hung_gh_is_killed_before_the_row_budget`,
//! `a_hung_gh_login_probe_is_killed_at_its_bound`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a test waits for a fresh stub's first exec to record its pid.
const PID_WAIT: Duration = Duration::from_secs(5);

/// A stub `gh` in its own temp dir.
pub(crate) struct StubGh {
    dir: tempfile::TempDir,
    pid_file: PathBuf,
    /// Set once every recorded pid was seen dead, so `Drop` kills nothing.
    reaped: bool,
}

impl StubGh {
    /// A `gh` that records its pid, then sleeps 30 s: a hung `gh`.
    pub(crate) fn hanging() -> Self {
        Self::with_body("exec sleep 30\n")
    }

    /// A `gh` that prints `stdout` and exits with `code`.
    pub(crate) fn answering(stdout: &str, code: i32) -> Self {
        Self::with_body_and_stdout(&format!("exit {code}\n"), Some(stdout))
    }

    fn with_body(body: &str) -> Self {
        Self::with_body_and_stdout(body, None)
    }

    /// Write the script; `write_executable` keeps the write fd out of every
    /// forked child, so the first exec cannot fail with ETXTBSY.
    fn with_body_and_stdout(body: &str, stdout: Option<&str>) -> Self {
        let dir = tempfile::tempdir().expect("stub gh tempdir");
        let pid_file = dir.path().join("gh.pid");
        let cat = stdout.map_or_else(String::new, |text| {
            let out_file = dir.path().join("stdout");
            std::fs::write(&out_file, text).expect("write stub stdout");
            format!("cat '{}'\n", out_file.display())
        });
        let script = format!(
            "#!/bin/sh\necho $$ >> '{}'\n{cat}{body}",
            pid_file.display()
        );
        trusty_common::exec_stub::write_executable(&dir.path().join("gh"), script)
            .expect("write stub gh");
        Self {
            dir,
            pid_file,
            reaped: false,
        }
    }

    /// The directory holding the stub `gh`.
    pub(crate) fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// A `PATH` that finds this stub first, then this process's own `PATH`.
    pub(crate) fn path(&self) -> OsString {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let entries = std::iter::once(self.dir.path().to_path_buf())
            .chain(std::env::split_paths(&rest))
            .collect::<Vec<_>>();
        std::env::join_paths(entries).expect("PATH entries hold no separator")
    }

    /// Every pid the stub recorded so far.
    fn pids(&self) -> Vec<u32> {
        std::fs::read_to_string(&self.pid_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }

    /// The pid of the stub's first run, polled until `bound` elapses.
    pub(crate) fn wait_for_pid(&self, bound: Duration) -> Option<u32> {
        let end = Instant::now() + bound;
        loop {
            let pid = self.pids().first().copied();
            if pid.is_some() || Instant::now() >= end {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Assert that the stub ran and that its first run is no longer running
    /// after `what` returned; then stop guarding it, so `Drop` sends no signal
    /// to a pid that may since have been reused.
    pub(crate) fn assert_reaped(&mut self, what: &str) {
        let pid = self.wait_for_pid(PID_WAIT).unwrap_or_else(|| {
            panic!(
                "the stub gh never wrote {}, so the test cannot tell whether it was killed",
                self.pid_file.display()
            )
        });
        assert!(
            !crate::core::daemon_identity::pid_alive(pid),
            "the stub gh (pid {pid}) is still running after {what} returned"
        );
        self.reaped = self
            .pids()
            .iter()
            .all(|p| !crate::core::daemon_identity::pid_alive(*p));
    }
}

impl Drop for StubGh {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        for pid in self.pids() {
            if let Ok(pid) = libc::pid_t::try_from(pid) {
                // SAFETY: `kill` takes no pointers; a stale pid only yields ESRCH.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

/// A directory holding no `gh`, for a `PATH` on which `gh` is missing.
pub(crate) fn dir_without_gh() -> tempfile::TempDir {
    tempfile::tempdir().expect("empty PATH dir")
}
