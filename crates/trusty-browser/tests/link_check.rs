//! `check` against a real broker and a played extension (#14847).
//!
//! Every path is in a temp directory; nothing reaches `~/.trusty`, launchd, the
//! Keychain or a browser.

#[path = "common/chrome.rs"]
mod chrome;
mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};

use chrome::{Answer, Profile, Service, once};
use trusty_browser::link_check::{LinkError, NO_TAB, check, prove, proven};
use trusty_browser::pyjson::Json;

fn run_check(state: &Path, more: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-browser"))
        .arg("--state")
        .arg(state)
        .arg("check")
        .args(more)
        .env("HOME", state)
        .stdin(Stdio::null())
        .output()
        .expect("run")
}

fn grants(state: &Path) -> String {
    let reply = once(state, "operator.sock", r#"{"op":"grants"}"#);
    let Some(Json::Array(rows)) = reply.get("grants") else {
        panic!("{reply:?}");
    };
    rows.iter().map(|g| common::s(g, "grant")).collect()
}

#[test]
fn a_connected_profile_is_proven_and_nothing_of_a_page_is_told() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    let alpha = Profile::alpha();
    alpha.connect(state);
    let before = grants(state);
    assert!(!before.is_empty());

    let out = run_check(state, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.starts_with("alpha@example.test: connected."), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(out.stderr.is_empty(), "{out:?}");

    // Chrome was asked once, for no tab list and with no banner names.
    assert_eq!(*alpha.ops.lock().expect("ops"), ["page_tab"]);
    assert_eq!(NO_TAB, 2_147_483_647);
    assert_eq!(grants(state), before, "the check keeps the grant");

    // A tab that really has the id proves the link too, and stays untold.
    alpha.answers(Answer::RealTab);
    let out = run_check(state, &["--profile", alpha.id]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        !format!("{out:?}").to_lowercase().contains("canary"),
        "{out:?}"
    );
    assert_eq!(grants(state), before);
}

#[test]
fn several_profiles_are_each_checked() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    let (alpha, beta) = (Profile::alpha(), Profile::beta());
    alpha.connect(state);
    beta.connect(state);
    let rows = check(state, None);
    assert_eq!(rows.len(), 2);
    assert!(proven(&rows), "{rows:?}");

    // One that fails is named, and the whole check fails.
    beta.answers(Answer::Refuse("InvalidOperation"));
    let out = run_check(state, &[]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("alpha@example.test: connected."));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.starts_with("beta@example.test: not proven."), "{err}");
    assert!(proven(&check(state, Some(alpha.id))));
}

#[test]
fn each_failure_has_its_own_message() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    let alpha = Profile::alpha();
    alpha.connect(state);
    let before = grants(state);
    let mut told = vec![];
    for (answer, want) in [
        (Answer::Refuse("InvalidOperation"), LinkError::OldExtension),
        (Answer::Refuse("InvalidRequest"), LinkError::OldExtension),
        (Answer::Refuse("ProfileMismatch"), LinkError::OtherAccount),
        (
            Answer::Refuse("SomethingNew"),
            LinkError::Refused("BrowserRefused".to_owned()),
        ),
        (Answer::Nothing, LinkError::NoReply),
    ] {
        alpha.answers(answer);
        let got = prove(state, alpha.id).expect_err("not proven");
        assert_eq!(got, want, "{answer:?}");
        assert!(!proven(&check(state, None)), "{answer:?}");
        told.push(got.to_string());
        assert_eq!(grants(state), before, "{answer:?} keeps the grant");
    }
    told.extend(
        [
            LinkError::BrokerUnreachable,
            LinkError::NoGrant,
            LinkError::Disconnected,
            LinkError::GrantEnded,
        ]
        .map(|e| e.to_string()),
    );
    told.remove(1); // InvalidRequest shares the older-extension text.
    let all = told.len();
    told.sort();
    told.dedup();
    assert_eq!(told.len(), all, "{told:#?}");
}

/// The one answer that ends a grant: the extension no longer knows it, as for any agent's call.
#[test]
fn a_grant_the_extension_forgot_is_reported_as_ended() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    let alpha = Profile::alpha();
    alpha.connect(state);
    alpha.answers(Answer::Refuse("UnknownGrant"));
    assert_eq!(prove(state, alpha.id), Err(LinkError::GrantEnded));
    assert!(grants(state).is_empty());
}

#[test]
fn a_closed_browser_is_not_proven_though_its_grant_is_listed() {
    let dir = common::state_dir();
    let state = dir.path();
    let alpha = Profile::alpha();
    let broker = Service::start(state);
    alpha.connect(state);
    let before = grants(state);
    // After a broker restart the grant is back at once, the extension is not.
    drop(broker);
    let _broker = Service::start(state);
    assert_eq!(grants(state), before);
    assert_eq!(prove(state, alpha.id), Err(LinkError::Disconnected));
    assert_eq!(run_check(state, &[]).status.code(), Some(1));
    assert_eq!(grants(state), before);
}

#[test]
fn without_a_grant_the_check_fails() {
    let dir = common::state_dir();
    let state = dir.path();
    let none = check(state, None);
    assert_eq!(none[0].result, Err(LinkError::BrokerUnreachable));
    assert_eq!(run_check(state, &[]).status.code(), Some(1));

    let _broker = Service::start(state);
    let rows = check(state, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].result, Err(LinkError::NoGrant));
    assert!(!proven(&rows) && !proven(&[]));
    assert_eq!(run_check(state, &[]).status.code(), Some(1));
    // A profile without a grant beside one with a grant.
    Profile::alpha().connect(state);
    let rows = check(state, Some(Profile::beta().id));
    assert_eq!(rows[0].result, Err(LinkError::NoGrant));
}

#[test]
fn a_malformed_profile_id_is_a_usage_error() {
    let dir = common::state_dir();
    let out = run_check(dir.path(), &["--profile", "nope"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}
