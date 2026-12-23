//! Regression test for #12484 — a version-only member must not fail the
//! self-check.
//!
//! Why: `tctl doctor --self-check trusty-mpm` ran `trusty-mpm version --json`,
//! which trusty-mpm does not have, so a healthy install exited non-zero as a
//! failure (exit 2). The ruling makes a version-only member that answers
//! `--version` exit 4 and label itself `version-only`.
//!
//! What: runs the real binary with `PATH` holding only a fake `trusty-mpm`
//! that answers `--version` and rejects `version`, and asserts exit 4 plus the
//! label and notice.
//!
//! Test: `version_only_member_exits_4_not_2`.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn version_only_member_exits_4_not_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).expect("bin dir");
    let fake = bin_dir.join("trusty-mpm");
    std::fs::write(
        &fake,
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo 'trusty-mpm 1.15.1'; exit 0; fi\n\
         echo \"error: unrecognized subcommand '$1'\" >&2; exit 2\n",
    )
    .expect("write fake");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let out = Command::new(env!("CARGO_BIN_EXE_trusty-installer"))
        .args(["doctor", "--self-check", "trusty-mpm"])
        .env("PATH", &bin_dir)
        .env("HOME", dir.path())
        .output()
        .expect("spawn trusty-installer");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(4),
        "a version-only member answering --version must exit 4; stdout: {stdout} stderr: {stderr}"
    );
    assert!(stdout.contains("[version-only]"), "stdout: {stdout}");
    assert!(
        stdout.contains("not a full contract pass"),
        "stdout: {stdout}"
    );
}
