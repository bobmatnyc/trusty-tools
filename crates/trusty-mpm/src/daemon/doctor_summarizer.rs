//! The `tm doctor` `summarizer` check — is `trusty-summarizer` on PATH (#12263).
//!
//! Why: the shipped agent instructions tell agents to outline large files with
//! `trusty-summarizer`, and 2.0.0 includes it (owner ruling 2026-11-29). A host
//! without the binary gave no sign of it, so every agent run there hit a
//! missing command with no diagnostic.
//! What: [`check_summarizer`] resolves the binary through the shared
//! [`trusty_common::bin_resolve::resolve_binary`], probes `--version` under
//! [`SUMMARIZER_VERSION_TIMEOUT`], and folds both via
//! [`build_summarizer_check`]. Advisory only — `Warn` with the install command
//! when absent, never `Fail`: agents can still read files directly.
//! Test: `doctor_summarizer_tests.rs` — an injected resolver plus a stub binary,
//! so no test depends on the real PATH.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::core::doctor::{CheckStatus, DoctorCheck};

/// The binary name the check resolves and the row names.
const SUMMARIZER_BIN: &str = "trusty-summarizer";

/// How long `trusty-summarizer --version` gets before the row reports presence
/// without a version. A wedged binary must not stall `tm doctor`.
const SUMMARIZER_VERSION_TIMEOUT: Duration = Duration::from_secs(2);

/// The fix every absent-summarizer message ends with.
///
/// Why: the operator needs the one command that places the binary, the same
/// way the release installs the other trusty binaries.
/// What: a single literal, shared by the doctor message and the catalog row.
/// Test: `summarizer_missing_warns_with_the_install_command`.
// #12263: the installer places trusty-summarizer with the other binaries (#12262).
pub(super) const SUMMARIZER_REMEDIATION: &str = "install with `tctl install trusty-summarizer`";

/// Report whether `trusty-summarizer` is available to agents.
///
/// Why: see the module header — a missing binary was otherwise invisible.
/// What: binds the real resolver and the bounded version probe to
/// [`build_summarizer_check`].
/// Test: the fold is covered by `doctor_summarizer_tests.rs`; this wrapper only
/// binds the two real probes to it.
// #12263: a doctor row for trusty-summarizer.
pub(super) fn check_summarizer() -> DoctorCheck {
    build_summarizer_check(
        &|name| trusty_common::bin_resolve::resolve_binary(name),
        &probe_summarizer_version,
    )
}

/// Fold a resolver result and a version probe into a [`DoctorCheck`].
///
/// Why: injected closures make both branches testable without a real
/// `trusty-summarizer` on the test machine's PATH.
/// What: `Ok` naming the resolved path and the version the probe printed (or
/// that it did not answer); `Warn` carrying [`SUMMARIZER_REMEDIATION`] when the
/// resolver finds nothing. Never `Fail`.
/// Test: `summarizer_present_reports_its_version`,
/// `summarizer_missing_warns_with_the_install_command`,
/// `a_summarizer_that_hangs_on_version_is_bounded`.
pub(super) fn build_summarizer_check(
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
    probe_version: &dyn Fn(&Path) -> Option<String>,
) -> DoctorCheck {
    let Some(path) = resolve(SUMMARIZER_BIN) else {
        return DoctorCheck::new(
            "summarizer",
            CheckStatus::Warn,
            format!(
                "`{SUMMARIZER_BIN}` is not on PATH — agents cannot outline large files \
                 and read them whole instead. {SUMMARIZER_REMEDIATION}"
            ),
        );
    };
    let shown = path.display();
    let message = match probe_version(&path) {
        Some(version) => format!("{SUMMARIZER_BIN} found at `{shown}` ({version})"),
        None => format!("{SUMMARIZER_BIN} found at `{shown}` (version probe did not answer)"),
    };
    DoctorCheck::new("summarizer", CheckStatus::Ok, message)
}

/// Run `<path> --version` under [`SUMMARIZER_VERSION_TIMEOUT`] and return its
/// first stdout line.
///
/// What: bounded spawn via `run_bounded`; `None` on spawn failure, non-zero
/// exit, empty output, or timeout.
/// Test: `summarizer_present_reports_its_version`,
/// `a_summarizer_that_hangs_on_version_is_bounded`.
pub(super) fn probe_summarizer_version(path: &Path) -> Option<String> {
    let path = path.to_path_buf();
    crate::core::gh_account::run_bounded(SUMMARIZER_VERSION_TIMEOUT, move || {
        let out = std::process::Command::new(&path)
            .arg("--version")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.lines().next()?.trim().to_owned();
        (!first.is_empty()).then_some(first)
    })
}

#[cfg(test)]
#[path = "doctor_summarizer_tests.rs"]
mod tests;
