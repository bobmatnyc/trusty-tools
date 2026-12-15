//! `tctl install`: refuse early when the Architect setup would need a python3
//! the host lacks (#13349).
//!
//! Why: `tm fleet init` creates the Architect's Intent Ledger with
//! `python3 scripts/datg.py`. On a host without python3 the install placed
//! every binary and then failed in that step, exit 2. #13045 made tm skip the
//! ledger instead, but tctl installs tm's published release, which predates
//! that fix, and a ledger-less Architect is not a finished install anyway.
//! What: [`check`] finds `python3` on the given `PATH` and asks it to exit 0
//! only when it is at least [`MIN_VERSION`]. The minimum comes from the
//! Architect scripts tm seeds: `architect_config.py` states "Python 3.9+",
//! and `task_tag.py` calls `str.removeprefix` (3.9). [`required`] limits the
//! check to runs that reach `tm fleet init`: trusty-mpm selected and the
//! service step enabled (`--no-service` skips the Architect setup).
//! Test: `python_prereq_13349.rs` (the real binary), and `tests` here.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use super::content_step::{CommandRunner as _, ProcessRunner, PROBE_DEADLINE};

/// The interpreter the Architect scripts run under.
pub const PYTHON: &str = "python3";

/// The oldest Python the Architect scripts run on (see the module doc).
pub const MIN_VERSION: &str = "3.9";

/// Exits 0 only on Python 3.9 or newer; an older python3 exits 1.
const VERSION_PROBE: &str = "import sys; sys.exit(0 if sys.version_info >= (3, 9) else 1)";

/// How to get python3, shared by every refusal line.
const HOW_TO_GET: &str = "install python3 3.9 or newer (e.g. `apt-get install python3` or \
                          `brew install python3`) and re-run `tctl install`; nothing has \
                          been installed";

/// Whether this run reaches `tm fleet init` and so needs python3.
///
/// Test: `required_only_when_mpm_is_selected_and_the_service_step_runs`.
pub fn required(mpm_selected: bool, service_enabled: bool) -> bool {
    mpm_selected && service_enabled
}

/// Checks for a usable python3 on `path_var`; `Err` is the one refusal line.
///
/// Why: see the module doc.
/// What: [`check_within`] with the content step's [`PROBE_DEADLINE`] (10 s).
/// Test: `a_missing_python3_stops_tctl_install_before_anything_is_placed_13349`,
/// `a_present_python3_lets_tctl_install_reach_the_prereq_phase_13349`,
/// `a_python3_older_than_3_9_stops_tctl_install_13349`.
pub fn check(path_var: Option<&OsStr>, cwd: &Path) -> Result<(), String> {
    check_within(path_var, cwd, PROBE_DEADLINE)
}

/// [`check`] with the probe's deadline as a seam.
///
/// What: `which_in` resolves [`PYTHON`] on `path_var` (never the host's
/// default search), then runs it with [`VERSION_PROBE`] through
/// [`ProcessRunner`], which kills and reaps it at `limit`. Not found, a
/// failed spawn, a timeout or a non-zero probe each return one line,
/// prefixed `tctl install:`, naming python3 and how to get it. Fails closed:
/// only a probe that exits 0 in time is `Ok`. Never panics.
/// Test: `a_python3_that_never_answers_fails_closed_within_the_deadline_13349`.
pub fn check_within(path_var: Option<&OsStr>, cwd: &Path, limit: Duration) -> Result<(), String> {
    let Ok(python) = which::which_in(PYTHON, path_var, cwd) else {
        return Err(format!(
            "tctl install: {PYTHON} not found on PATH; trusty-mpm's Architect setup \
             (`tm fleet init`) needs it; {HOW_TO_GET}"
        ));
    };
    // #13349 critic HIGH: a blocking python3 (pyenv shim, macOS CLT stub) must not hang install.
    let probe = ProcessRunner::with_deadline(limit).run(&python, &["-c", VERSION_PROBE]);
    match probe {
        Ok(out) if out.success => Ok(()),
        Ok(_) => Err(format!(
            "tctl install: {PYTHON} at {} is older than {MIN_VERSION}, which trusty-mpm's \
             Architect setup needs; {HOW_TO_GET}",
            python.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => Err(format!(
            "tctl install: {PYTHON} at {} did not answer within {}s; {HOW_TO_GET}",
            python.display(),
            limit.as_secs()
        )),
        Err(e) => Err(format!(
            "tctl install: {PYTHON} at {} could not run ({e}); {HOW_TO_GET}",
            python.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: `--no-service` skips `tm fleet init`, and a run without
    /// trusty-mpm never reaches it; neither may need python3.
    /// What: the truth table of [`required`].
    /// Test: This is the test.
    #[test]
    fn required_only_when_mpm_is_selected_and_the_service_step_runs() {
        assert!(required(true, true));
        assert!(!required(true, false));
        assert!(!required(false, true));
        assert!(!required(false, false));
    }

    /// Why: an empty `PATH` has no python3; the refusal names the tool and
    /// the fix on one line.
    /// What: [`check`] over an empty temp dir as `PATH`.
    /// Test: This is the test.
    #[test]
    fn check_names_python3_and_the_fix_when_path_has_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = check(Some(dir.path().as_os_str()), dir.path()).expect_err("no python3");
        assert!(err.contains("python3 not found on PATH"), "{err}");
        assert!(err.contains("apt-get install python3"), "{err}");
        assert_eq!(err.lines().count(), 1, "{err}");
    }

    /// Why: a python3 that blocks (a pyenv shim on a lock, the macOS CLT
    /// stub's dialog) hung `tctl install` before anything was placed.
    /// What: a python3 stub that records its pid and `exec`s `sleep 30`;
    /// [`check_within`] with a 1 s deadline must fail closed with the timeout
    /// line well inside 10 s, and the stub must be gone afterwards.
    /// Test: This is the test.
    #[cfg(unix)]
    #[test]
    fn a_python3_that_never_answers_fails_closed_within_the_deadline_13349() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("pid");
        let stub = dir.path().join(PYTHON);
        let body = format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            pid_file.display()
        );
        std::fs::write(&stub, body).expect("write stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let started = std::time::Instant::now();
        let err = check_within(
            Some(dir.path().as_os_str()),
            dir.path(),
            Duration::from_secs(1),
        )
        .expect_err("a silent python3 must fail closed");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "bounded: {:?}",
            started.elapsed()
        );
        assert!(err.contains("did not answer within 1s"), "{err}");
        assert_eq!(err.lines().count(), 1, "{err}");

        let pid = std::fs::read_to_string(&pid_file).expect("the stub ran");
        let alive = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("kill -0 {}", pid.trim())])
            .status()
            .expect("run kill -0");
        assert!(
            !alive.success(),
            "the stub (pid {}) must be killed",
            pid.trim()
        );
    }
}
