//! Tests for the `architect_sched` doctor row (#12266).
//!
//! The resolver looks only in a temp dir, standing in for a temp `PATH` and
//! `HOME`; the green and unknown cases run real stub binaries.

use std::path::{Path, PathBuf};

use super::*;

fn in_dir(dir: &Path) -> impl Fn(&str) -> Option<PathBuf> + '_ {
    move |name| {
        let p = dir.join(name);
        p.is_file().then_some(p)
    }
}

/// Install a stub scheduler with no open write fd (#10248).
#[cfg(unix)]
fn stub(dir: &Path, body: &str) {
    let path = dir.join(SCHED_BIN);
    trusty_common::exec_stub::write_executable(&path, body).expect("install the stub");
}

#[test]
fn an_absent_scheduler_warns_with_the_install_command() {
    let empty = tempfile::tempdir().expect("tempdir");
    let check = build_architect_sched_check(&in_dir(empty.path()), &architect_bin::probe_version);
    assert_eq!(check.name, NAME);
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains(SCHED_BIN), "{}", check.message);
    assert!(check.message.contains(INSTALL_COMMAND), "{}", check.message);
}

#[cfg(unix)]
#[test]
fn a_scheduler_printing_this_release_is_green() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub(
        dir.path(),
        &format!("#!/bin/sh\necho \"{SCHED_BIN} {EXPECTED_VERSION}\"\n"),
    );
    let check = build_architect_sched_check(&in_dir(dir.path()), &architect_bin::probe_version);
    assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    assert!(
        check.message.contains(EXPECTED_VERSION),
        "{}",
        check.message
    );
}

/// A scheduler that treats `--version` as a usage error has no version to report.
#[cfg(unix)]
#[test]
fn a_scheduler_rejecting_version_is_unknown_and_says_reinstall() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub(dir.path(), "#!/bin/sh\necho 'unknown verb' >&2\nexit 2\n");
    let check = build_architect_sched_check(&in_dir(dir.path()), &architect_bin::probe_version);
    assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
    assert!(
        check.message.contains("version unknown — reinstall"),
        "{}",
        check.message
    );
}

#[test]
fn a_scheduler_from_another_release_warns() {
    let found = |name: &str| Some(PathBuf::from("/bin").join(name));
    let old = |_: &Path| BinVersion::Reported("0.0.1".to_owned());
    let check = build_architect_sched_check(&found, &old);
    assert_eq!(check.status, CheckStatus::Warn);
    assert!(check.message.contains("0.0.1"), "{}", check.message);
    assert!(check.message.contains(INSTALL_COMMAND), "{}", check.message);
}

/// The async wrapper returns the row under its own name on this host,
/// whichever of the three verdicts the host's install state gives it.
#[tokio::test]
async fn the_async_check_reports_through_the_doctor_row() {
    let check = check_architect_sched_async().await;
    assert_eq!(check.name, NAME);
    assert_ne!(check.status, CheckStatus::Fail, "{}", check.message);
}
