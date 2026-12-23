//! Tests for `installer_cargo.rs` (#14085). Cargo is always a shell stub.

use super::*;
use crate::download::test_fixture::{dir_snapshot, place_installer, write_fake_binary};

/// A stub cargo in `dir` that logs its arguments, then runs `body` with
/// `$root` set to the value of `--root`.
fn stub_cargo(dir: &Path, body: &str) -> std::path::PathBuf {
    let log = dir.join("argv");
    let script = format!(
        "echo \"$*\" > '{}'\nwhile [ \"$1\" != --root ]; do shift; done\nroot=\"$2\"\n{body}",
        log.display()
    );
    write_fake_binary(dir, "cargo", &script)
}

/// Shell that installs both names reporting `version` under `$root/bin`.
fn builds(version: &str) -> String {
    format!(
        "mkdir -p \"$root/bin\"\nfor n in trusty-installer tctl; do\n\
         printf '#!/bin/sh\\necho trusty-installer {version}\\n' > \"$root/bin/$n\"\n\
         chmod 755 \"$root/bin/$n\"\ndone"
    )
}

/// Why: the approved version is worth nothing unless cargo is held to it.
/// What: the argv carries `--version =2.0.0`, and both names then hold the
/// build with no staging left behind.
/// Test: This is the test.
#[tokio::test]
async fn cargo_is_asked_for_exactly_the_approved_version() {
    let (tools, bin) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    place_installer(bin.path(), &["tctl"], "2.0.0-rc.3");
    let cargo = stub_cargo(tools.path(), &builds("2.0.0"));
    install_approved_with(&cargo, "2.0.0", bin.path(), true)
        .await
        .expect("the approved build is placed");
    let argv = std::fs::read_to_string(tools.path().join("argv")).unwrap();
    let want = "install trusty-installer --version =2.0.0 --locked --root ";
    assert!(argv.starts_with(want), "{argv:?}");
    verify_landed(bin.path(), "2.0.0").await.unwrap();
    assert_eq!(dir_snapshot(&[bin.path()]).len(), 2, "only the two names");
}

/// Why: a cargo that cannot serve the approved version, or builds another one,
/// must leave the running build in place.
/// What: cargo fails, builds 1.9.0, or builds only one of the names; each is an
/// error and both names keep their bytes.
/// Test: This is the test.
#[tokio::test]
async fn a_failed_or_wrong_cargo_build_replaces_nothing() {
    let one_name = format!("{}\nrm \"$root/bin/tctl\"", builds("2.0.0"));
    for body in [
        "echo 'could not find it' >&2; exit 101".to_owned(),
        builds("1.9.0"),
        one_name,
    ] {
        let (tools, bin) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        place_installer(bin.path(), &["trusty-installer", "tctl"], "2.0.0-rc.3");
        let before = dir_snapshot(&[bin.path()]);
        let cargo = stub_cargo(tools.path(), &body);
        let result = install_approved_with(&cargo, "2.0.0", bin.path(), true).await;
        assert!(result.is_err(), "{body}");
        assert_eq!(dir_snapshot(&[bin.path()]), before, "{body}");
    }
}
