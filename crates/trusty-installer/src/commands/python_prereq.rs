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
use std::process::{Command, Stdio};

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
/// What: `which_in` resolves [`PYTHON`] on `path_var` (never the host's
/// default search), then runs it with [`VERSION_PROBE`]. Not found, a failed
/// spawn, or a non-zero probe each return one line, prefixed `tctl install:`,
/// naming python3 and how to get it. Never panics.
/// Test: `a_missing_python3_stops_tctl_install_before_anything_is_placed_13349`,
/// `a_present_python3_lets_tctl_install_reach_the_prereq_phase_13349`,
/// `a_python3_older_than_3_9_stops_tctl_install_13349`.
pub fn check(path_var: Option<&OsStr>, cwd: &Path) -> Result<(), String> {
    let Ok(python) = which::which_in(PYTHON, path_var, cwd) else {
        return Err(format!(
            "tctl install: {PYTHON} not found on PATH; trusty-mpm's Architect setup \
             (`tm fleet init`) needs it; {HOW_TO_GET}"
        ));
    };
    let probe = Command::new(&python)
        .args(["-c", VERSION_PROBE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match probe {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(format!(
            "tctl install: {PYTHON} at {} is older than {MIN_VERSION}, which trusty-mpm's \
             Architect setup needs; {HOW_TO_GET}",
            python.display()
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
}
