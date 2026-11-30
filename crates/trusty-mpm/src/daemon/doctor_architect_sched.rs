//! The `tm doctor` `architect_sched` row — is the scheduler binary installed (#12266).
//!
//! Why: the Architect's cutover runs `trusty-architect-sched`, and nothing
//! reported whether it was installed or from which release.
//! What: [`check_architect_sched_async`] resolves the binary through
//! [`architect_bin::resolve`] and reads `--version` through
//! [`architect_bin::probe_version`] (under a 5 s bound, on a blocking thread);
//! [`build_architect_sched_check`] folds the two. `Warn` when absent, with the
//! install command: the scheduler is optional until the cutover, so this is
//! advisory and never `Fail` (the `doctor_rtk.rs` rule for an optional
//! binary). `Ok` when the version is [`architect_bin::EXPECTED_VERSION`], the
//! trusty-architect version this `tm` was built with; `Warn` for another
//! version, or none (a scheduler that cannot answer `--version`), both naming
//! the reinstall.
//! Test: `doctor_architect_sched_tests.rs`.

use std::path::{Path, PathBuf};

use crate::core::architect_bin::{self, BinVersion, EXPECTED_VERSION, INSTALL_COMMAND, SCHED_BIN};
use crate::core::doctor::{CheckStatus, DoctorCheck};

/// The row's name.
pub(super) const NAME: &str = "architect_sched";

/// Report whether the installed scheduler is present and from this release.
///
/// Why: the `--version` probe waits up to 5 s on a child and runs on a tokio
/// worker serving `GET /api/v1/doctor`, so it must not run on the worker.
/// What: `spawn_blocking` around the real resolver and probe; a join failure
/// (the probe panicked) is a `Warn` naming it, never a pass.
/// Test: the fold is `doctor_architect_sched_tests.rs`;
/// `the_async_check_reports_through_the_doctor_row` runs this wrapper.
pub(super) async fn check_architect_sched_async() -> DoctorCheck {
    tokio::task::spawn_blocking(|| {
        build_architect_sched_check(&architect_bin::resolve, &architect_bin::probe_version)
    })
    .await
    .unwrap_or_else(|e| {
        DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!("{SCHED_BIN} probe task failed: {e}"),
        )
    })
}

/// Fold a resolver and a version probe into the row (pure given pure closures).
///
/// Test: `an_absent_scheduler_warns_with_the_install_command`,
/// `a_scheduler_printing_this_release_is_green`,
/// `a_scheduler_rejecting_version_is_unknown_and_says_reinstall`,
/// `a_scheduler_from_another_release_warns`.
pub(super) fn build_architect_sched_check(
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
    probe_version: &dyn Fn(&Path) -> BinVersion,
) -> DoctorCheck {
    let path = match architect_bin::require_with(SCHED_BIN, resolve) {
        Ok(path) => path,
        Err(e) => return DoctorCheck::new(NAME, CheckStatus::Warn, e.to_string()),
    };
    let shown = path.display();
    match probe_version(&path) {
        BinVersion::Reported(v) if v == EXPECTED_VERSION => DoctorCheck::new(
            NAME,
            CheckStatus::Ok,
            format!("{SCHED_BIN} found at `{shown}` ({v}, this release)"),
        ),
        BinVersion::Reported(v) => DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!(
                "{SCHED_BIN} at `{shown}` is {v}, but this tm ships {EXPECTED_VERSION}; \
                 reinstall with {INSTALL_COMMAND}"
            ),
        ),
        BinVersion::Unknown(why) => DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!(
                "{SCHED_BIN} found at `{shown}`, version unknown — reinstall with \
                 {INSTALL_COMMAND} ({why})"
            ),
        ),
    }
}

#[cfg(test)]
#[path = "doctor_architect_sched_tests.rs"]
mod tests;
