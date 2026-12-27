//! `tctl self-update` never places a build older than the floor (#14085).
//!
//! Why: self-update checked neither the installed nor the running version, so
//! a release candidate was replaced by the newest stable release.
//! What: drives `update_in` against a loopback GitHub and crates.io, with a
//! stand-in cargo step that records whether it ran.
//! Test: This is the test module.

use std::cell::Cell;

use super::*;
use crate::download::test_fixture::{
    block_staging, dir_snapshot, fake_cargo_install, lagging_cargo_install, place_installer,
    InstallerFixture,
};

/// The running release candidate of the report.
const RC: &str = "0.19.0-rc.3";

/// The newest stable release when that candidate ran.
const STABLE: &str = "0.18.0";

/// Self-update in `dir` as the `running` installer, with a cargo step that
/// would place `cargo_version`; returns the outcome and whether the step ran.
async fn self_update(
    fixture: &InstallerFixture,
    dir: &Path,
    running: &str,
    cargo_version: &str,
) -> (Updated, bool) {
    let ran = Cell::new(false);
    let step = |_| fake_cargo_install(dir, cargo_version, &ran);
    let got = update_in(&fixture.place(dir, running), true, Some(step)).await;
    (got, ran.get())
}

/// Why: #14085 — `tctl self-update` from the rc placed the newest stable
/// release over it.
/// What: the rc only at `tctl`, and beside an older stable `trusty-installer`;
/// the update reports it kept, runs no cargo step and changes no file.
/// Test: This is the test.
#[tokio::test]
async fn a_self_update_keeps_a_running_rc_at_tctl() {
    let fixture = InstallerFixture::serve(Some(STABLE), Some(STABLE)).await;
    for beside_stable in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], RC);
        if beside_stable {
            place_installer(dir.path(), &["trusty-installer"], STABLE);
        }
        let before = dir_snapshot(&[dir.path()]);
        let got = self_update(&fixture, dir.path(), RC, STABLE).await;
        assert_eq!(dir_snapshot(&[dir.path()]), before, "the rc was replaced");
        assert_eq!(got, (Updated::Kept, false));
    }
}

/// Why: #14085 Fail-Open Check — a version that cannot be read, on disk or at
/// crates.io, must stop the update, and so must a newer foreign build.
/// What: an unreadable `tctl`, a newer `tctl` that is not running, and both
/// sources unreachable each fail; an older crates.io release keeps the rc. No
/// cargo step runs and no file changes.
/// Test: This is the test.
#[tokio::test]
async fn a_self_update_that_cannot_prove_the_version_writes_nothing() {
    for (release, crates_io, at_tctl, want) in [
        (Some("0.20.0"), Some("0.20.0"), "2.0", Updated::Failed),
        (Some(STABLE), Some(STABLE), "9.9.9", Updated::Failed),
        (None, None, RC, Updated::Failed),
        (None, Some(STABLE), RC, Updated::Kept),
    ] {
        let fixture = InstallerFixture::serve(release, crates_io).await;
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], at_tctl);
        let before = dir_snapshot(&[dir.path()]);
        let got = self_update(&fixture, dir.path(), RC, STABLE).await;
        let case = format!("{release:?} {crates_io:?} {at_tctl}");
        assert_eq!(dir_snapshot(&[dir.path()]), before, "{case}: replaced");
        assert_eq!(got, (want, false), "{case}");
    }
}

/// Why: #14085 — the floor must not stop a real self-update.
/// What: 2.0.0 over a running 2.0.0-rc.3 and over an equal 2.0.0 at `tctl`,
/// from the archive and, with GitHub unreachable, from the cargo step.
/// Test: This is the test.
#[tokio::test]
async fn a_self_update_still_places_a_release_at_or_above_the_floor() {
    for running in ["2.0.0-rc.3", "2.0.0"] {
        for (release, by_cargo) in [(Some("2.0.0"), false), (None, true)] {
            let fixture = InstallerFixture::serve(release, Some("2.0.0")).await;
            let dir = tempfile::tempdir().unwrap();
            place_installer(dir.path(), &["tctl"], running);
            let got = self_update(&fixture, dir.path(), running, "2.0.0").await;
            let want = Updated::Placed {
                path: dir.path().join("trusty-installer"),
                version: (!by_cargo).then(|| "2.0.0".to_owned()),
            };
            assert_eq!(got, (want, by_cargo), "{running} {release:?}");
            let tctl = std::fs::read_to_string(dir.path().join("tctl")).unwrap();
            assert!(tctl.contains("installer 2.0.0'"), "{running}: {tctl:?}");
        }
    }
}

/// Why: #14085 — the guard approved crates.io's 2.0.0 and dropped it, so cargo
/// resolved again; and whatever cargo placed was reported as an update.
/// What: with GitHub unreachable the cargo step receives exactly 2.0.0; a step
/// that places 1.9.0 instead is a failed update.
/// Test: This is the test.
#[tokio::test]
async fn a_self_update_by_cargo_places_only_the_approved_version() {
    let fixture = InstallerFixture::serve(None, Some("2.0.0")).await;
    for (landed, want_failed) in [("2.0.0", false), ("1.9.0", true)] {
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["trusty-installer", "tctl"], "2.0.0-rc.3");
        let pin = std::cell::RefCell::new(None);
        let step = |approved| {
            *pin.borrow_mut() = approved;
            lagging_cargo_install(dir.path(), None, landed)
        };
        let place = fixture.place(dir.path(), "2.0.0-rc.3");
        let got = update_in(&place, true, Some(step)).await;
        assert_eq!(pin.borrow().as_deref(), Some("2.0.0"), "the approved pin");
        assert_eq!(got == Updated::Failed, want_failed, "{landed}: {got:?}");
    }
}

/// Why: #14085 — an rc run from outside the destination must not place an
/// older release there either.
/// What: an empty destination and an rc newer than both sources, with GitHub
/// reachable and not; the update reports the rc kept and writes nothing.
/// Test: This is the test.
#[tokio::test]
async fn a_self_update_into_an_empty_destination_writes_no_older_release() {
    for release in [Some(STABLE), None] {
        let fixture = InstallerFixture::serve(release, Some(STABLE)).await;
        let dir = tempfile::tempdir().unwrap();
        let got = self_update(&fixture, dir.path(), RC, STABLE).await;
        assert!(
            dir_snapshot(&[dir.path()]).is_empty(),
            "{release:?}: written"
        );
        assert_eq!(got, (Updated::Kept, false), "{release:?}");
    }
}

/// Why: #14085 Fail-Open Check — an archive that replaces one name and then
/// fails must not let cargo place an older build over it.
/// What: 2.1.0 replaces `trusty-installer` and cannot stage `tctl`; crates.io
/// offers 2.0.0. The update fails, runs no cargo step and leaves 2.1.0.
/// Test: This is the test.
#[tokio::test]
async fn a_half_placed_self_update_is_not_replaced_by_an_older_crates_io_release() {
    let fixture = InstallerFixture::serve(Some("2.1.0"), Some("2.0.0")).await;
    let dir = tempfile::tempdir().unwrap();
    place_installer(dir.path(), &["trusty-installer", "tctl"], "1.9.0");
    block_staging(dir.path(), "tctl");
    let got = self_update(&fixture, dir.path(), "1.9.0", "2.0.0").await;
    assert_eq!(got, (Updated::Failed, false));
    let first = std::fs::read_to_string(dir.path().join("trusty-installer")).unwrap();
    assert!(first.contains("2.1.0"), "{first:?}");
}

/// Why: #14085 — a second run can place a newer build while this one downloads
/// its archive; a self-update must then fail, not report the old build kept.
/// What: 2.0.0 is downloaded over the running 1.9.0 while 2.1.0 lands at
/// `tctl`; the update fails, runs no cargo step, and neither name is replaced.
/// Test: This is the test.
#[tokio::test]
async fn a_newer_build_placed_during_the_download_stays_and_fails_the_self_update() {
    let dir = tempfile::tempdir().unwrap();
    place_installer(dir.path(), &["trusty-installer", "tctl"], "1.9.0");
    let bin = dir.path().to_owned();
    let second_run = move || place_installer(&bin, &["tctl"], "2.1.0");
    let fixture = InstallerFixture::serve_during(Some("2.0.0"), Some("2.2.0"), second_run).await;
    let got = self_update(&fixture, dir.path(), "1.9.0", "2.2.0").await;
    for (name, want) in [("trusty-installer", "1.9.0"), ("tctl", "2.1.0")] {
        let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(text.contains(want), "{name} was replaced: {text:?}");
    }
    assert_eq!(got, (Updated::Failed, false));
}
