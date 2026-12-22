//! Tests for the running installer kept as its own member (#14016).

use std::path::PathBuf;

use super::super::install_member::{install_one_in, MemberPlace};
use super::*;
use crate::commands::stable_set::{stable_set, StableMember};
use crate::download::pinned::{EndpointSource, Endpoints};
use crate::download::test_fixture::{serve_fixture, write_fake_binary, Routes};

/// The rc install.sh placed in the #14016 report.
const RC: &str = "0.19.0-rc.2";

/// The newest stable release when the rc was cut.
const STABLE: &str = "0.18.0";

/// The trusty-installer member of the stable set.
fn installer_member() -> StableMember {
    stable_set()
        .into_iter()
        .find(|m| m.crate_name == SELF_CRATE)
        .expect("trusty-installer is a stable-set member")
}

/// A loopback release list publishing `STABLE` and the `RC` prerelease.
async fn release_list_with_older_stable() -> String {
    let body = format!(
        r#"[{{"tag_name":"trusty-installer-v{RC}","prerelease":true}},
            {{"tag_name":"trusty-installer-v{STABLE}","prerelease":false}}]"#
    );
    let routes: Routes = [("/releases".to_owned(), (200, body.into_bytes()))]
        .into_iter()
        .collect();
    serve_fixture(routes).await
}

/// Run `install_one_in` for the installer over a fake build printing `version`,
/// and assert the installed file was not replaced.
async fn install_over(
    base: &str,
    version: &str,
    self_pin: &SelfPin,
) -> anyhow::Result<InstalledBinary> {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("echo 'trusty-installer {version}'");
    let path = write_fake_binary(dir.path(), "trusty-installer", &body);
    let (releases_url, download_base) = (format!("{base}/releases"), format!("{base}/dl"));
    let place = MemberPlace {
        install_dir: dir.path(),
        cargo_bin_path: &path,
        endpoints: EndpointSource::Fixed(Endpoints {
            releases_url: &releases_url,
            download_base: &download_base,
        }),
    };
    let result = install_one_in(&installer_member(), &place, self_pin).await;
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.contains(&body),
        "the installed build was replaced: {after:?}"
    );
    result
}

/// Assert `result` kept the installer at `version` without replacing it.
fn assert_kept(result: anyhow::Result<InstalledBinary>, version: &str) {
    let kept = result.unwrap_or_else(|e| panic!("the running installer must be kept: {e:#}"));
    assert_eq!(kept.version, version);
    assert!(kept.existed_before);
    assert!(!kept.placed_new(), "nothing new was placed");
}

/// Why: #14016 — `TRUSTY_VERSION=0.19.0-rc.2 sh install.sh -y` placed the rc,
/// then its bulk install resolved trusty-installer to stable 0.18.0, the
/// no-downgrade guard refused it, and the run exited 2.
/// What: the destination holds the running rc and the release list's newest
/// stable is older; `install_one_in` returns the kept rc, not the refusal,
/// and leaves the file as it was.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_rc_installer_keeps_itself_over_an_older_stable_release() {
    crate::download::platform::current_target().expect("this test needs a Tier-1 host");
    let base = release_list_with_older_stable().await;
    let result = install_over(&base, RC, &SelfPin::new(RC, None)).await;
    assert_kept(result, RC);
}

/// The newer stable release a pin must not move to.
const NEWER_STABLE: &str = "0.19.0";

/// A loopback release list publishing `NEWER_STABLE` with a valid archive.
///
/// Why: unpinned, this release installs over the rc, so the file changes;
/// only the pinned keep leaves it in place. No request reaches crates.io.
async fn release_list_with_newer_stable() -> String {
    use crate::download::{
        glibc, release,
        test_fixture::{fake_tarball, sha256_hex},
    };
    let target = crate::download::platform::current_target().expect("a Tier-1 host");
    let suffix = glibc::select_asset_suffix(SELF_CRATE, target, glibc::host_glibc_version()).suffix;
    let archive = release::asset_filename(SELF_CRATE, NEWER_STABLE, &suffix);
    let tarball = fake_tarball(SELF_CRATE, &format!("{SELF_CRATE} {NEWER_STABLE}"));
    let digest = sha256_hex(&tarball);
    let body = format!(r#"[{{"tag_name":"{SELF_CRATE}-v{NEWER_STABLE}","prerelease":false}}]"#);
    let key = format!("/dl/{SELF_CRATE}-v{NEWER_STABLE}/{archive}");
    let routes: Routes = [
        ("/releases".to_owned(), (200, body.into_bytes())),
        (
            format!("{key}.sha256"),
            (200, format!("{digest}  {archive}\n").into_bytes()),
        ),
        (key, (200, tarball)),
    ]
    .into_iter()
    .collect();
    serve_fixture(routes).await
}

/// Why: #14016 — with a pin, a stable release newer than it must not replace
/// the pinned installer, so the pinned path decides before any fetch.
/// What: the release list publishes `NEWER_STABLE` with a valid archive; a
/// pinned run keeps the rc and leaves the file as it was. Without the pinned
/// keep, the run installs `NEWER_STABLE` over it and `install_over` fails.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_pinned_install_keeps_the_running_installer_over_a_newer_stable_release() {
    let base = release_list_with_newer_stable().await;
    let pin = SelfPin::new(RC, Some(&format!("trusty-installer-v{RC}")));
    let result = install_over(&base, RC, &pin).await;
    assert_kept(result, RC);
}

/// Why: #14016 Fail-Open Check — only the running build is kept. A newer
/// build at the destination that is NOT the running installer is still
/// refused, and the run still fails on it.
/// What: the destination holds 9.9.9 while the running build is the rc; the
/// older stable release is refused with `NewerInstalled`, naming both.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_newer_build_that_is_not_the_running_installer_is_still_refused() {
    crate::download::platform::current_target().expect("this test needs a Tier-1 host");
    let base = release_list_with_older_stable().await;
    let result = install_over(&base, "9.9.9", &SelfPin::new(RC, Some(RC))).await;
    let e = result.err().expect("a newer foreign build must be refused");
    assert!(
        matches!(
            e.downcast_ref::<DowngradeRefusal>(),
            Some(DowngradeRefusal::NewerInstalled { installed, target, .. })
                if installed == "9.9.9" && target == STABLE
        ),
        "{e:#}"
    );
}

/// An installed build of `version` at `path`.
fn build(path: &str, version: &str) -> InstalledBuild {
    InstalledBuild {
        path: PathBuf::from(path),
        version: version.to_owned(),
    }
}

/// A `NewerInstalled` refusal of `STABLE` over `installed` at `path`.
fn newer_installed(crate_name: &str, path: &str, installed: &str) -> anyhow::Error {
    anyhow::Error::new(DowngradeRefusal::NewerInstalled {
        crate_name: crate_name.to_owned(),
        installed: installed.to_owned(),
        target: STABLE.to_owned(),
        path: PathBuf::from(path),
    })
}

/// Why: #14016 Fail-Open Check — `settle` turns exactly one refusal into
/// success; every other failure must still fail the member.
/// What: another member, a foreign newer build, a refusal naming another
/// path, an unreadable build, a non-refusal error and no installed build all
/// come back as the same `Err`; the matching refusal, under context, is kept.
/// Test: This is the test.
#[test]
fn settle_keeps_every_other_refusal() {
    let pin = SelfPin::new(RC, None);
    let bin = "/h/.cargo/bin/trusty-installer";
    let have = build(bin, RC);
    let still_err = |crate_name: &str, have: Option<&InstalledBuild>, e: anyhow::Error| {
        let shown = format!("{e:#}");
        let got = pin.settle(crate_name, have, Err(e));
        assert_eq!(
            got.err().map(|e| format!("{e:#}")),
            Some(shown),
            "{crate_name}"
        );
    };
    still_err(
        "trusty-mpm",
        Some(&have),
        newer_installed("trusty-mpm", bin, RC),
    );
    let foreign = build(bin, "9.9.9");
    still_err(
        SELF_CRATE,
        Some(&foreign),
        newer_installed(SELF_CRATE, bin, "9.9.9"),
    );
    still_err(
        SELF_CRATE,
        Some(&have),
        newer_installed(SELF_CRATE, "/elsewhere", RC),
    );
    let unreadable = anyhow::Error::new(DowngradeRefusal::UnreadableInstalled {
        crate_name: SELF_CRATE.to_owned(),
        path: PathBuf::from(bin),
        reason: "no version token".to_owned(),
    });
    still_err(SELF_CRATE, Some(&have), unreadable);
    still_err(
        SELF_CRATE,
        Some(&have),
        anyhow::anyhow!("checksum mismatch"),
    );
    still_err(SELF_CRATE, None, newer_installed(SELF_CRATE, bin, RC));

    let wrapped = newer_installed(SELF_CRATE, bin, RC).context("trusty-installer");
    assert_kept(pin.settle(SELF_CRATE, Some(&have), Err(wrapped)), RC);
}

/// Why: #14016 — the pre-fetch keep must need all three facts, or a pin
/// would skip the guard for a build it does not name.
/// What: a table over pin, member, installed version and presence.
/// Test: This is the test.
#[test]
fn keep_pinned_needs_the_installer_its_version_and_a_matching_pin() {
    let bin = "/h/.cargo/bin/trusty-installer";
    let have = build(bin, RC);
    let cases: [(Option<&str>, &str, Option<InstalledBuild>, bool); 6] = [
        (Some(RC), SELF_CRATE, Some(have.clone()), true),
        (None, SELF_CRATE, Some(have.clone()), false),
        (Some("0.19.0-rc.1"), SELF_CRATE, Some(have.clone()), false),
        (Some(RC), "trusty-mpm", Some(have.clone()), false),
        (Some(RC), SELF_CRATE, Some(build(bin, STABLE)), false),
        (Some(RC), SELF_CRATE, None, false),
    ];
    for (pin, crate_name, have, want) in cases {
        let got = SelfPin::new(RC, pin).keep_pinned(crate_name, have.as_ref());
        assert_eq!(got.is_some(), want, "{pin:?} {crate_name} {have:?}");
    }
}

/// Why: install.sh accepts a pasted tag; a value that is not a version must
/// leave only the guarded path, never a keep.
/// What: tag and `v` prefixes are stripped; non-semver values are dropped.
/// Test: This is the test.
#[test]
fn a_pin_is_normalised_or_dropped() {
    let pin = |raw: &str| SelfPin::new(RC, Some(raw)).pin;
    assert_eq!(pin("trusty-installer-v0.19.0-rc.2").as_deref(), Some(RC));
    assert_eq!(pin("v0.18.0").as_deref(), Some(STABLE));
    assert_eq!(pin(" 0.18.0 ").as_deref(), Some(STABLE));
    assert_eq!(pin("latest"), None);
    assert_eq!(pin(""), None);
    assert_eq!(SelfPin::new(RC, None).pin, None);
}
