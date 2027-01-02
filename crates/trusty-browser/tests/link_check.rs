//! `check` against a real broker and a played extension (#14847).
//!
//! Every path is in a temp directory; nothing reaches `~/.trusty`, launchd, the
//! Keychain or a browser.

#[path = "common/chrome.rs"]
mod chrome;
mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};

use chrome::{Answer, Profile, Service, code_id, once};
use trusty_browser::link_check::{LinkError, NO_TAB, check, prove, proven};
use trusty_browser::mcp_session::CodeSession;
use trusty_browser::pyjson::Json;
use trusty_browser::versions::{Extension, OWN, Running};
use trusty_browser::{assets, build_id};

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
    assert!(text.starts_with("alpha@example.com: connected."), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(out.stderr.is_empty(), "{out:?}");

    // Chrome was asked once, for no tab list and with no banner names; the version asks no tab.
    assert_eq!(*alpha.ops.lock().expect("ops"), ["page_tab", "link_check"]);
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
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("alpha@example.com: connected."));
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.starts_with("beta@example.com: not proven."), "{err}");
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

/// What `check` finds for a broker of this very build; elsewhere no program has a build id.
fn this_build() -> Running {
    if cfg!(target_os = "macos") {
        Running::Current(OWN.to_owned())
    } else {
        Running::Unsure(OWN.to_owned())
    }
}

/// #14980: each side from before and from after the version questions.
#[test]
fn old_and_new_sides_work_together() {
    let installed = assets::installed_version().expect("version");
    for (old_broker, old_extension, extension, broker) in [
        (false, false, Extension::Current(installed), this_build()),
        (false, true, Extension::Older, this_build()),
        (true, false, Extension::Unasked, Running::Older),
        (true, true, Extension::Unasked, Running::Older),
    ] {
        let case = format!("old broker {old_broker}, old extension {old_extension}");
        let dir = common::state_dir();
        let state = dir.path();
        let _broker = if old_broker {
            Service::start_older(state)
        } else {
            Service::start(state)
        };
        assets::extension_path(state).expect("published, as `setup` does");
        let alpha = Profile::alpha();
        if old_extension {
            alpha.tells(None);
        }
        alpha.connect(state);
        let before = grants(state);
        let rows = check(state, None);
        assert!(proven(&rows), "{case}: {rows:?}");
        assert_eq!(rows[0].result, Ok(extension), "{case}");
        assert_eq!(rows[0].broker, Some(broker), "{case}");
        let line = rows[0].to_string();
        assert!(
            line.starts_with("alpha@example.com: connected."),
            "{case}: {line}"
        );
        let action = "click Reload on Trusty Browser at chrome://extensions, then Connect.";
        assert_eq!(
            line.contains(action),
            old_extension && !old_broker,
            "{case}: {line}"
        );
        assert_eq!(
            line.contains("run `trusty-browser setup`"),
            old_broker,
            "{case}: {line}"
        );
        assert_eq!(grants(state), before, "{case}: the grant stays");
    }
}

/// #14980: the real program names both sides, and an outdated one does not change the exit code.
#[test]
fn an_outdated_extension_is_named_and_still_passes() {
    let dir = common::state_dir();
    let state = dir.path();
    assets::extension_path(state).expect("published, as `setup` does");
    let exe = Path::new(env!("CARGO_BIN_EXE_trusty-browser"));
    let broker = Service::start_build(state, build_id::of_file(exe));
    let alpha = Profile::alpha();
    alpha.connect(state);
    let printed = |code: i32| {
        let out = run_check(state, &[]);
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let text = if code == 0 { out.stdout } else { out.stderr };
        String::from_utf8(text).expect("utf8")
    };
    let installed = assets::installed_version().expect("version");
    let line = printed(0);
    assert!(
        line.contains(&format!(" Extension {installed}: current. Broker {OWN}: ")),
        "{line}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            line.ends_with(&format!("Broker {OWN}: current.\n")),
            "{line}"
        );
    }

    // Another version, and the same version with other files.
    for other in ["0.2.3+0123456789abcdef", "0.2.4+0123456789abcdef", "0.2.4"] {
        alpha.tells(Some(&format!(r#"{{"version":"{other}"}}"#)));
        let line = printed(0);
        let want = format!(" Extension {other}: not the one this program installs; click Reload");
        assert!(line.contains(&want), "{line}");
        assert!(
            !line.contains(&format!("Extension {other}: current")),
            "{line}"
        );
    }

    // The same version number and another build is another broker.
    drop(broker);
    let _broker = Service::start_build(state, Some("0".repeat(32)));
    alpha.wake(state);
    let line = printed(0);
    if cfg!(target_os = "macos") {
        let want = format!("Broker {OWN}: another build than this program");
        assert!(line.contains(&want), "{line}");
    }
    assert!(!line.contains(&format!("Broker {OWN}: current")), "{line}");

    // A failed connection names the broker too, and keeps its exit code.
    alpha.answers(Answer::Refuse("ProfileMismatch"));
    let line = printed(1);
    assert!(line.contains(&format!(" Broker {OWN}: ")), "{line}");
    assert!(!line.contains(" Extension "), "{line}");
}

/// #14980: a reload of the old files changes nothing and costs the grant.
#[test]
fn a_reload_is_not_the_action_before_setup() {
    let dir = common::state_dir();
    let state = dir.path();
    let broker = Service::start(state);
    let alpha = Profile::alpha();
    alpha.connect(state);
    let old = Some(r#"{"version":"0.2.3+0123456789abcdef"}"#);
    let says = |case: &str, set_up: bool| {
        // Another version, no answer to the question, and an answer that is none.
        for told in [old, None, Some("null")] {
            alpha.tells(told);
            let rows = check(state, None);
            assert!(proven(&rows), "{case}: {rows:?}");
            let line = rows[0].to_string();
            let extension = line.split(" Broker ").next().expect("text");
            assert_eq!(extension.contains("click Reload"), set_up, "{case}: {line}");
            let first = extension.contains("run `trusty-browser setup` first.");
            assert_eq!(first, !set_up, "{case}: {line}");
        }
    };
    says("no folder", false);
    let folder = assets::extension_path(state).expect("published");
    says("after setup", true);
    let manifest = folder.join("manifest.json");
    let ours = std::fs::read_to_string(&manifest).expect("manifest");
    let installed = assets::installed_version().expect("version");
    let theirs = ours.replace(&installed, "0.2.3+0123456789abcdef");
    std::fs::write(&manifest, theirs).expect("the old files");
    says("the old folder", false);
    assets::extension_path(state).expect("published");
    says("after setup again", true);

    if cfg!(target_os = "macos") {
        drop(broker);
        let _broker = Service::start_build(state, Some("0".repeat(32)));
        alpha.wake(state);
        says("another broker build", false);
    }
}

/// #14980: the extension's text is untrusted; what is no version is unknown and never printed.
#[test]
fn a_version_that_is_none_is_unknown_and_never_printed() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    let alpha = Profile::alpha();
    alpha.connect(state);
    let long = format!(r#"{{"version":"1{}"}}"#, "CANARY".repeat(20));
    for bad in [
        r#"{"version":"CANARY title"}"#,
        r#"{"version":"1 CANARY"}"#,
        r#"{"version":"1\nCANARY"}"#,
        r#"{"version":"1\u001b[2JCANARY"}"#,
        r#"{"version":"1/CANARY"}"#,
        r#"{"version":["1","CANARY"]}"#,
        r#"{"title":"CANARY"}"#,
        r#""CANARY""#,
        "null",
        long.as_str(),
    ] {
        alpha.tells(Some(bad));
        let rows = check(state, None);
        assert_eq!(rows[0].result, Ok(Extension::Unknown), "{bad}");
        let line = rows[0].to_string();
        assert!(!line.contains("CANARY"), "{line}");
        assert!(line.contains("Extension: version not known."), "{line}");
    }
    // The broker itself relays no more than the version.
    alpha.tells(Some(r#"{"version":"0.2.4","title":"CANARY"}"#));
    let mut session = CodeSession::new(state.join("agent.sock"));
    session.connect(Some(alpha.id)).expect("attached");
    let reply = session.call("link_check", vec![]).expect("answer");
    assert_eq!(
        reply.dumps(false).expect("dump"),
        r#"{"ok":true,"version":"0.2.4","code":null}"#
    );
    alpha.tells(Some(r#"{"version":"CANARY"}"#));
    let reply = session.call("link_check", vec![]).expect("answer");
    assert_eq!(
        reply.dumps(false).expect("dump"),
        r#"{"ok":true,"version":null,"code":null}"#
    );
}

/// #15003: one table for `check` and for the popup, whose half `tests/js/popup.test.mjs` reads.
#[test]
fn check_says_what_the_table_that_the_popup_shares_with_it_says() {
    let table = include_str!("fixtures/check_and_popup.tsv");
    let rows: Vec<Vec<&str>> = table
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split('\t').collect())
        .collect();
    assert_eq!(rows.len(), 40);
    let (installed, own) = (assets::installed_version().expect("version"), code_id());
    let other = Some("0".repeat(32));
    for broker in ["current", "other", "no_id", "older"] {
        if !cfg!(target_os = "macos") && matches!(broker, "other" | "no_id") {
            continue; // No program has a build id there, so no build is another one.
        }
        let dir = common::state_dir();
        let state = dir.path();
        let _broker = match broker {
            "current" => Service::start(state),
            "other" => Service::start_build(state, other.clone()),
            "no_id" => Service::start_without_id(state, other.clone()),
            _ => Service::start_older(state),
        };
        assets::extension_path(state).expect("published");
        let alpha = Profile::alpha();
        alpha.connect(state);
        for row in rows.iter().filter(|r| r[2] == broker) {
            let version = match row[1] {
                "new" => installed.as_str(),
                _ => "0.2.3+fedcba9876543210",
            };
            let told = match row[0] {
                "own" => Some(format!(r#"{{"version":"{version}","code":"{own}"}}"#)),
                "older" => Some(format!(
                    r#"{{"version":"{version}","code":"0123456789abcdef"}}"#
                )),
                "none" => Some(format!(r#"{{"version":"{version}"}}"#)),
                "malformed" => Some(format!(
                    r#"{{"version":"{version}","code":"{}"}}"#,
                    "CANARY".repeat(800)
                )),
                _ => None,
            };
            alpha.tells(told.as_deref());
            let checked = check(state, None);
            assert!(proven(&checked), "{row:?}: {checked:?}");
            let line = checked[0].to_string();
            assert!(!line.contains("CANARY"), "{row:?}: {line}");
            let said = line.split_once("answered. ").expect("the versions").1;
            let (extension, service) = said.split_once(" Broker").expect("the broker");
            for (kind, is) in [
                ("current", extension.ends_with(": current.")),
                ("older", extension.starts_with("Extension: older, ")),
                (
                    "other",
                    extension.contains("not the one this program installs"),
                ),
                (
                    "unknown",
                    extension.starts_with("Extension: version not known"),
                ),
            ] {
                assert_eq!(is, kind == row[4], "{row:?} is not {kind}: {line}");
            }
            for (step, is) in [
                ("reload", extension.contains("click Reload")),
                (
                    "setup",
                    extension.contains("run `trusty-browser setup` first."),
                ),
            ] {
                assert_eq!(is, step == row[5], "{row:?} {step}: {line}");
            }
            let setup = service.contains("run `trusty-browser setup`");
            assert_eq!(setup, broker != "current", "{row:?}: {line}");
            let first = if setup { "setup" } else { row[5] };
            assert_eq!(first, row[6], "{row:?}: {line}");
        }
    }
}

/// #15003: an id that is none is never current and never printed, and the connection still passes.
#[test]
fn an_id_that_is_none_is_never_current() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start(state);
    assets::extension_path(state).expect("published");
    let alpha = Profile::alpha();
    alpha.connect(state);
    let (installed, own) = (assets::installed_version().expect("version"), code_id());
    let line = check(state, None)[0].to_string();
    assert!(
        line.contains(&format!(" Extension {installed}: current.")),
        "{line}"
    );
    for id in [
        "null".to_owned(),
        "7".to_owned(),
        r#""""#.to_owned(),
        format!(r#"["{own}"]"#),
        format!(r#"" {own}""#),
        format!(r#""{own}CANARY""#),
        format!(r#""{own}\u001b[2J""#),
        format!(r#""{}""#, &own[..15]),
    ] {
        alpha.tells(Some(&format!(r#"{{"version":"{installed}","code":{id}}}"#)));
        let rows = check(state, None);
        assert!(proven(&rows), "{id}: {rows:?}");
        let line = rows[0].to_string();
        assert!(
            !line.contains(&format!("{installed}: current")),
            "{id}: {line}"
        );
        assert!(
            line.contains("click Reload on Trusty Browser"),
            "{id}: {line}"
        );
        assert!(
            !line.contains(own) && !line.contains("CANARY"),
            "{id}: {line}"
        );
    }
}

/// #14980: the broker tells its version and build and nothing of a profile.
#[test]
fn the_broker_tells_its_version_and_build_only() {
    let dir = common::state_dir();
    let state = dir.path();
    let _broker = Service::start_build(state, Some("ab".repeat(16)));
    Profile::alpha().connect(state);
    let reply = once(state, "operator.sock", r#"{"op":"version"}"#);
    let want = format!(
        r#"{{"ok":true,"version":"{OWN}","build":"{}"}}"#,
        "ab".repeat(16)
    );
    assert_eq!(reply.dumps(false).expect("dump"), want);
    // Any other shape is refused as every unknown request.
    let reply = once(state, "operator.sock", r#"{"op":"version","x":1}"#);
    assert_eq!(reply.get("ok"), Some(&Json::Bool(false)));
}
