//! Tests for `install_browser.rs` (#14979).

use std::path::Path;

use super::super::install_report::InstallOutcome;
use super::*;

/// A report with one clean row of `member`; `service_ok` as given.
fn report(member: &str, ok: bool, service_ok: bool) -> InstallReport {
    InstallReport::build(vec![InstallOutcome {
        member: member.to_owned(),
        ok,
        detail: "installed".to_owned(),
        service_ok,
        service_detail: String::new(),
        shadow_ok: true,
        shadow_detail: String::new(),
        required: false,
        soft: false,
        integrity_ok: true,
        release_ok: true,
    }])
}

fn placed() -> Vec<Placement> {
    vec![Placement::new(
        MEMBER,
        Path::new("/bin/dir/trusty-browser"),
        "0.14.0",
    )]
}

/// What: the browser typed alone or beside another member is a named install;
/// no names, a bundle and another member are not.
/// Test: This is the test.
#[test]
fn only_a_typed_name_asks_for_the_browser() {
    let of = |names: &[&str]| caller(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
    for typed in [
        &["trusty-browser"][..],
        &["trusty-search", "trusty-browser"],
    ] {
        assert_eq!(of(typed), Caller::NamedInstall, "{typed:?}");
    }
    for typed in [&[][..], &["core"], &["agents"], &["trusty-search"]] {
        assert_eq!(of(typed), Caller::BareInstall, "{typed:?}");
    }
}

/// What: the command is in the JSON, and the run is still clean with exit 0:
/// a browser that is not connected is not a failure.
/// Test: This is the test.
#[test]
fn a_ready_browser_puts_the_command_in_the_report() {
    let mut r = report(MEMBER, true, true);
    let chrome = Chrome::on(true, &mut r, &placed(), Caller::BareInstall);
    let json = serde_json::to_value(&r).expect("serialises");
    assert_eq!(json["connect_browser"], "tctl install trusty-browser");
    assert!(r.all_ok);
    assert_eq!(chrome.finish(false, true, true, r.exit_code()), 0);
}

/// What: a failed install, a failed broker step and a missing placement are not
/// ready, and the report carries no command.
/// Test: This is the test.
#[test]
fn a_failed_browser_is_not_ready() {
    for (ok, service_ok, at) in [
        (false, true, placed()),
        (true, false, placed()),
        (true, true, vec![]),
    ] {
        let mut r = report(MEMBER, ok, service_ok);
        let chrome = Chrome::on(true, &mut r, &at, Caller::NamedInstall);
        assert!(r.connect_browser.is_none());
        let browser = chrome.0.expect("a browser row");
        assert!(!browser.ready && browser.named);
    }
}

/// What: off macOS, and in a run without the browser, the report has no new key
/// and the exit code is the install's own.
/// Test: This is the test.
#[test]
fn linux_has_no_browser_part() {
    for (macos, member) in [(false, MEMBER), (true, "trusty-search")] {
        let mut r = report(member, true, true);
        let chrome = Chrome::on(macos, &mut r, &placed(), Caller::NamedInstall);
        let json = serde_json::to_value(&r).expect("serialises");
        assert!(json.get("connect_browser").is_none());
        assert_eq!(chrome.finish(false, false, true, 2), 2);
    }
}
