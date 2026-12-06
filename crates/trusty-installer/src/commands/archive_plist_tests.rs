//! Tests for the `tm archive run` LaunchAgent plist (#12739).

use super::*;
use crate::commands::plist_bootstrap::StubLaunchctl;
use trusty_common::launchd_labels::ARCHIVE;

/// The plist names the archive label, runs `<tm> archive run`, fires once a
/// day from `StartCalendarInterval`, and neither runs at load nor stays alive.
#[test]
fn archive_plist_runs_tm_archive_run_daily() {
    let body = fill_archive_template("/Users/example", "/Users/example/.cargo/bin/tm");
    assert!(
        body.contains(&format!("<string>{ARCHIVE}</string>")),
        "{body}"
    );
    assert!(body.contains(
        "<array>\n    <string>/Users/example/.cargo/bin/tm</string>\n    \
         <string>archive</string>\n    <string>run</string>\n  </array>"
    ));
    assert!(body.contains("<key>StartCalendarInterval</key>"));
    assert!(body.contains(&format!(
        "<key>Hour</key>\n    <integer>{ARCHIVE_HOUR}</integer>"
    )));
    assert!(body.contains(&format!(
        "<key>Minute</key>\n    <integer>{ARCHIVE_MINUTE}</integer>"
    )));
    assert!(!body.contains("StartInterval<"), "calendar, not interval");
    assert!(
        !body.contains("RunAtLoad"),
        "installing must not start an upload"
    );
    assert!(!body.contains("KeepAlive"), "a one-shot job");
    assert!(body.contains("/Users/example/.trusty-mpm/logs/archive.stderr.log"));
    assert!(!body.contains("__"), "every placeholder filled:\n{body}");
}

#[test]
fn archive_plist_escapes_paths() {
    let body = fill_archive_template("/Users/x&b", "/opt/<tm>");
    assert!(body.contains("/Users/x&amp;b/.trusty-mpm/logs"));
    assert!(body.contains("<string>/opt/&lt;tm&gt;</string>"));
}

#[test]
fn install_archive_plist_for_writes_and_bootstraps_through_the_stub() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::new();
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let tm = tmp.path().join("bin").join("tm");
    let plist = install_archive_plist_for(&target, &tm).expect("install");
    assert_eq!(plist, archive_plist_path(tmp.path()));
    assert!(plist.ends_with(format!("Library/LaunchAgents/{ARCHIVE}.plist")));
    let written = std::fs::read_to_string(&plist).expect("plist written");
    assert!(written.contains(&tm.display().to_string()), "{written}");
    assert!(tmp.path().join(".trusty-mpm").join("logs").is_dir());
    let calls = stub.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].starts_with("bootout gui/999999-isolated-test-domain "));
    assert!(calls[1].starts_with("bootstrap gui/999999-isolated-test-domain "));
}

#[test]
fn install_archive_plist_for_surfaces_a_bootstrap_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = StubLaunchctl::failing_bootstrap("Bootstrap failed: 5: Input/output error");
    let target = SupervisorTarget {
        home: tmp.path().to_owned(),
        domain: "gui/999999-isolated-test-domain".to_owned(),
        launchctl: &stub,
    };
    let err = install_archive_plist_for(&target, &tmp.path().join("tm"))
        .expect_err("a failed bootstrap is an error");
    assert!(
        err.to_string().contains("launchctl bootstrap failed"),
        "{err:#}"
    );
}
