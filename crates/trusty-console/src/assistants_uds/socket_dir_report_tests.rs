//! The startup report on the ask-socket directory (#13414, #13402).
//!
//! Each case builds a real directory under a `tempfile` root and asserts on
//! the returned `SocketDirReport`, never on captured log lines.

use std::fs;

use super::socket_dir_report::report_socket_dir;

const OVERRIDE_VAR: &str = "TRUSTY_DATA_DIR_OVERRIDE";

#[test]
fn sockets_present_give_the_info_line_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(dir.join("trusty-agents-a.sock"), b"").expect("socket a");
    fs::write(dir.join("trusty-agents-b.sock"), b"").expect("socket b");
    // #13414: a lock file and an unrelated file are not sockets.
    fs::write(dir.join("trusty-agents-c.sock.lock"), b"").expect("lock");
    fs::write(dir.join("notes.txt"), b"").expect("other");

    let report = report_socket_dir(dir, None);

    assert_eq!(report.sockets, 2, "{report:?}");
    assert_eq!(report.warning, None, "{report:?}");
    let info = report.info_line();
    assert!(info.contains(&dir.display().to_string()), "{info}");
    assert!(info.contains("; 2 ask socket(s) present"), "{info}");
}

#[test]
fn an_empty_dir_warns_and_names_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    // #13414: lock files alone are the #13402 state, and still warn.
    fs::write(dir.join("trusty-agents-a.sock.lock"), b"").expect("lock");

    let report = report_socket_dir(dir, None);

    assert_eq!(report.sockets, 0, "{report:?}");
    let warning = report.warning.expect("an empty directory warns");
    assert!(warning.contains(&dir.display().to_string()), "{warning}");
    assert!(!warning.contains(OVERRIDE_VAR), "{warning}");
}

#[test]
fn a_missing_dir_warns_and_is_not_created() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("trusty-agents");

    let report = report_socket_dir(&dir, None);

    assert_eq!(report.sockets, 0, "{report:?}");
    let warning = report.warning.expect("a missing directory warns");
    assert!(warning.contains(&dir.display().to_string()), "{warning}");
    assert!(
        !dir.exists(),
        "the report must not create {}",
        dir.display()
    );
}

#[test]
fn an_override_is_named_in_the_warning() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("trusty-agents");

    let report = report_socket_dir(&dir, Some("/opt/console-data"));

    let warning = report.warning.expect("a missing directory warns");
    assert!(warning.contains(OVERRIDE_VAR), "{warning}");
    assert!(warning.contains("/opt/console-data"), "{warning}");
}
