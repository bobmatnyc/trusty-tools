//! Tests for the running installer kept as its own member (#14016).

use std::path::PathBuf;

use super::super::install_member::{install_one_with, is_integrity_failure};
use super::*;
use crate::commands::stable_set::{stable_set, StableMember};
use crate::download::installer_cargo;
use crate::download::installer_floor::InstallPlace;
use crate::download::pinned::{EndpointSource, Endpoints};
use crate::download::test_fixture::{
    block_staging, dir_snapshot, fake_cargo_install, installer_release_routes,
    lagging_cargo_install, place_installer, serve_fixture, write_fake_binary, InstallerFixture,
    Routes,
};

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

/// Install the installer as the `self_pin` build from the loopback at `base`.
///
/// Why: #14085 — no test may reach crates.io or run cargo, so both are stood in
/// for: the fixture answers 404 for the crate, and the cargo step fails.
async fn install_from(
    base: &str,
    install_dir: &std::path::Path,
    cargo_bin_dir: &std::path::Path,
    self_pin: &SelfPin,
) -> anyhow::Result<InstalledBinary> {
    let (releases_url, download_base) = (format!("{base}/releases"), format!("{base}/dl"));
    let place = InstallPlace {
        install_dir,
        cargo_bin_dir,
        endpoints: EndpointSource::Fixed(Endpoints {
            releases_url: &releases_url,
            download_base: &download_base,
        }),
        crates_io_api: &format!("{base}/crates"),
        running: self_pin.running(),
    };
    let no_cargo = |_| async { anyhow::bail!("this test must not reach cargo") };
    install_one_with(&installer_member(), &place, self_pin, no_cargo).await
}

/// Run `install_from` over a fake build printing `version`,
/// and assert the installed file was not replaced.
async fn install_over(
    base: &str,
    version: &str,
    self_pin: &SelfPin,
) -> anyhow::Result<InstalledBinary> {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("echo 'trusty-installer {version}'");
    let path = write_fake_binary(dir.path(), "trusty-installer", &body);
    let result = install_from(base, dir.path(), dir.path(), self_pin).await;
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
/// stable is older; `install_one_with` returns the kept rc, not the refusal,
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
    serve_fixture(installer_release_routes(NEWER_STABLE)).await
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

/// The two directories an installer install writes to (#14085).
///
/// Why: production uses one directory for both, and the floor must hold when
/// they differ, so a test needs either shape.
struct Dest {
    root: tempfile::TempDir,
    bin: PathBuf,
    cargo: PathBuf,
}

impl Dest {
    /// One directory for the prebuilt and the cargo destination.
    fn shared() -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        Self {
            root,
            cargo: bin.clone(),
            bin,
        }
    }

    /// A separate directory for the cargo destination.
    fn split() -> Self {
        let mut dest = Self::shared();
        dest.cargo = dest.root.path().join("cargo");
        std::fs::create_dir(&dest.cargo).unwrap();
        dest
    }

    /// Every file in both directories with its bytes.
    fn files(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        dir_snapshot(&[&self.bin, &self.cargo])
    }

    /// Install the installer from the fixture at `base` as the `running` build.
    async fn install(&self, base: &str, running: &str) -> anyhow::Result<InstalledBinary> {
        install_from(base, &self.bin, &self.cargo, &SelfPin::new(running, None)).await
    }
}

/// What this thread logs at the default level until `guard` drops (#14085).
#[cfg(unix)]
struct WarnLog {
    file: tempfile::NamedTempFile,
    guard: tracing::subscriber::DefaultGuard,
}

#[cfg(unix)]
impl WarnLog {
    fn start() -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        // `main` filters at `warn` when RUST_LOG is unset.
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Arc::new(file.reopen().unwrap()))
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self { file, guard }
    }

    fn text(self) -> String {
        drop(self.guard);
        std::fs::read_to_string(self.file.path()).unwrap()
    }
}

/// A stand-in installer body printing `version`.
#[cfg(unix)]
fn prints(version: &str) -> String {
    format!("echo 'trusty-installer {version}'")
}

/// Why: #14085 — with the running rc only at `tctl`, the probe of
/// `trusty-installer` found nothing, so an older stable release replaced both
/// names.
/// What: the rc sits at `tctl`, in the prebuilt directory and then in a
/// separate cargo directory; the stable release ships a valid archive with
/// both binaries. The rc is returned as kept, no file changes, and the user is
/// told at the default log level that 0.18.0 was refused.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_rc_only_at_tctl_is_kept_over_an_older_stable_release() {
    let base = serve_fixture(installer_release_routes(STABLE)).await;
    for dest in [Dest::shared(), Dest::split()] {
        write_fake_binary(&dest.cargo, "tctl", &prints(RC));
        let before = dest.files();
        let log = WarnLog::start();
        let result = dest.install(&base, RC).await;
        let shown = log.text();
        assert_eq!(dest.files(), before, "the running rc at tctl was replaced");
        assert_kept(result, RC);
        for want in [RC, STABLE, "nothing was written"] {
            assert!(shown.contains(want), "{want:?} missing from {shown:?}");
        }
        assert!(
            !shown.contains("still"),
            "no older build is left: {shown:?}"
        );
    }
}

/// Why: #14085 — an older stable build at `trusty-installer` hid the running
/// rc at `tctl`, and the equal-version release replaced both names.
/// What: 0.18.0 at `trusty-installer`, the rc at `tctl`; the rc is returned as
/// kept, neither file changes, and the user is told that `trusty-installer`
/// is still 0.18.0.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_rc_at_tctl_is_kept_beside_an_older_stable_trusty_installer() {
    let base = serve_fixture(installer_release_routes(STABLE)).await;
    let dest = Dest::shared();
    let older = write_fake_binary(&dest.bin, SELF_CRATE, &prints(STABLE));
    write_fake_binary(&dest.bin, "tctl", &prints(RC));
    let before = dest.files();
    let log = WarnLog::start();
    let result = dest.install(&base, RC).await;
    let shown = log.text();
    assert_eq!(dest.files(), before, "the running rc at tctl was replaced");
    assert_kept(result, RC);
    let still = format!("{} is still {STABLE}", older.display());
    for want in [RC, "nothing was written", still.as_str()] {
        assert!(shown.contains(want), "{want:?} missing from {shown:?}");
    }
}

/// Why: #14085 — an rc run from outside the destination must not install an
/// older release there; the running build is part of the floor.
/// What: with an empty destination, and with an older stable build in it, the
/// run writes nothing and its error names the running version, the release and
/// that nothing was written. It is a routine skip, so a bulk run still exits 0.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_running_rc_outside_the_destination_writes_nothing_and_says_so() {
    let base = serve_fixture(installer_release_routes(STABLE)).await;
    for installed in [None, Some("0.17.0")] {
        let dest = Dest::shared();
        if let Some(version) = installed {
            write_fake_binary(&dest.bin, SELF_CRATE, &prints(version));
        }
        let before = dest.files();
        let result = dest.install(&base, RC).await;
        assert_eq!(dest.files(), before, "an older release was written");
        let e = result.err().expect("nothing was installed");
        assert!(!is_integrity_failure(&e), "{e:#}");
        let shown = format!("{e:#}");
        for want in [RC, STABLE, "nothing was written"] {
            assert!(shown.contains(want), "{want:?} missing from {shown:?}");
        }
    }
}

/// Why: #14085 Fail-Open Check — a `tctl` whose version cannot be read may be
/// the newer build, so it must stop the install.
/// What: a `tctl` that exits non-zero, prints no version, prints a non-semver
/// one, is not executable, or is a dangling link, beside a readable
/// `trusty-installer`; each is `UnreadableInstalled` naming `tctl`, and no
/// file changes.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_tctl_fails_the_install_and_writes_nothing() {
    let base = serve_fixture(installer_release_routes(STABLE)).await;
    for case in ["exit 1", "echo hello", "echo 'tctl 2.0'", "plain", "link"] {
        let dest = Dest::shared();
        write_fake_binary(&dest.bin, SELF_CRATE, &prints(STABLE));
        let tctl = dest.bin.join("tctl");
        match case {
            "plain" => std::fs::write(&tctl, "not a program").unwrap(),
            "link" => std::os::unix::fs::symlink("/nonexistent/tctl", &tctl).unwrap(),
            body => drop(write_fake_binary(&dest.bin, "tctl", body)),
        }
        let state = || (std::fs::read(&tctl).ok(), std::fs::read_link(&tctl).ok());
        let installer = || std::fs::read(dest.bin.join(SELF_CRATE)).unwrap();
        let before = (state(), installer());
        let result = dest.install(&base, STABLE).await;
        assert_eq!(
            (state(), installer()),
            before,
            "{case}: a file was replaced"
        );
        let e = result.err().expect("an unreadable tctl must be an error");
        assert!(
            matches!(
                e.downcast_ref::<DowngradeRefusal>(),
                Some(DowngradeRefusal::UnreadableInstalled { path, .. }) if *path == tctl
            ),
            "{case}: {e:#}"
        );
    }
}

/// Why: #14085 — the floor must not stop a real upgrade: a final release is
/// newer than its own release candidates.
/// What: 2.0.0 over a running 2.0.0-rc.3 at `tctl`, and over an equal 2.0.0;
/// both names then hold the release.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_release_at_or_above_the_floor_still_installs() {
    let base = serve_fixture(installer_release_routes("2.0.0")).await;
    for running in ["2.0.0-rc.3", "2.0.0"] {
        let dest = Dest::shared();
        write_fake_binary(&dest.bin, "tctl", &format!("# old\n{}", prints(running)));
        let installed = dest.install(&base, running).await.expect("must install");
        assert_eq!(installed.version, "2.0.0");
        for (path, bytes) in dest.files() {
            let text = String::from_utf8(bytes).unwrap();
            assert!(!text.contains("# old"), "{running}: {path:?} kept {text:?}");
        }
        assert_eq!(dest.files().len(), 2, "both names are placed");
    }
}

/// Why: #14085 Fail-Open Check — only the running build is kept; a newer
/// foreign build at `tctl` is still a refusal, as one at `trusty-installer` is.
/// What: 9.9.9 at `tctl` while the rc runs; `NewerInstalled` names it and no
/// file changes.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_newer_tctl_that_is_not_the_running_installer_is_refused() {
    let base = serve_fixture(installer_release_routes(STABLE)).await;
    let dest = Dest::shared();
    write_fake_binary(&dest.bin, "tctl", &prints("9.9.9"));
    let before = dest.files();
    let result = dest.install(&base, RC).await;
    assert_eq!(dest.files(), before, "the newer tctl was replaced");
    let e = result.err().expect("a newer foreign tctl must be refused");
    assert!(
        matches!(
            e.downcast_ref::<DowngradeRefusal>(),
            Some(DowngradeRefusal::NewerInstalled { installed, .. }) if installed == "9.9.9"
        ),
        "{e:#}"
    );
}

/// Why: #14085 Fail-Open Check — with GitHub unreachable the run fell through
/// to `cargo install --force`, and a failed crates.io lookup did not stop it.
/// What: both sources answer 500, with the rc only at `tctl` and with an empty
/// destination; the cargo step never runs, nothing is written, and the error
/// is `UnknownTarget`.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn unreachable_sources_run_no_cargo_install_over_the_floor() {
    let fixture = InstallerFixture::serve(None, None).await;
    for at_tctl in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        if at_tctl {
            place_installer(dir.path(), &["tctl"], RC);
        }
        let before = dir_snapshot(&[dir.path()]);
        let ran = std::cell::Cell::new(false);
        let result = install_one_with(
            &installer_member(),
            &fixture.place(dir.path(), RC),
            &SelfPin::new(RC, None),
            |_| fake_cargo_install(dir.path(), STABLE, &ran),
        )
        .await;
        assert!(!ran.get(), "at_tctl={at_tctl}: cargo install ran");
        assert_eq!(dir_snapshot(&[dir.path()]), before);
        let e = result.err().expect("an unknown target must be an error");
        assert!(
            matches!(
                e.downcast_ref::<DowngradeRefusal>(),
                Some(DowngradeRefusal::UnknownTarget { .. })
            ),
            "{e:#}"
        );
    }
}

/// Why: #14085 — the cargo fallback places crates.io's newest, which must obey
/// the same floor as a GitHub release.
/// What: with GitHub unreachable, crates.io's older 0.18.0 leaves the rc at
/// `tctl` kept and never runs the cargo step; crates.io's 2.0.0 runs it.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn the_cargo_fallback_obeys_the_floor_at_tctl() {
    for (newest, want_ran, want) in [(STABLE, false, RC), ("2.0.0", true, "2.0.0")] {
        let fixture = InstallerFixture::serve(None, Some(newest)).await;
        let dir = tempfile::tempdir().unwrap();
        place_installer(dir.path(), &["tctl"], RC);
        let ran = std::cell::Cell::new(false);
        let result = install_one_with(
            &installer_member(),
            &fixture.place(dir.path(), RC),
            &SelfPin::new(RC, None),
            |_| fake_cargo_install(dir.path(), newest, &ran),
        )
        .await;
        assert_eq!(ran.get(), want_ran, "crates.io {newest}: cargo step ran?");
        let got = result.unwrap_or_else(|e| panic!("crates.io {newest}: {e:#}"));
        assert_eq!(got.version, want);
        let tctl = std::fs::read_to_string(dir.path().join("tctl")).unwrap();
        assert!(tctl.contains(want), "crates.io {newest}: {tctl:?}");
    }
}

/// Install over the rc at both names from crates.io's 2.0.0, through `step`.
#[cfg(unix)]
async fn install_by_cargo<F>(
    dir: &std::path::Path,
    step: impl FnOnce(Option<String>) -> F,
) -> anyhow::Result<InstalledBinary>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let fixture = InstallerFixture::serve(None, Some("2.0.0")).await;
    place_installer(dir, &["trusty-installer", "tctl"], "2.0.0-rc.3");
    let place = fixture.place(dir, "2.0.0-rc.3");
    let pin = SelfPin::new("2.0.0-rc.3", None);
    install_one_with(&installer_member(), &place, &pin, step).await
}

/// Why: #14085 — the guard approved crates.io's 2.0.0 and dropped it, so cargo
/// resolved again and could place an older version.
/// What: with GitHub unreachable the cargo step receives exactly 2.0.0.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn the_approved_version_reaches_the_cargo_step_of_an_install() {
    let dir = tempfile::tempdir().unwrap();
    let got = std::cell::RefCell::new(None);
    let result = install_by_cargo(dir.path(), |approved| {
        *got.borrow_mut() = approved.clone();
        lagging_cargo_install(dir.path(), approved, "2.0.0")
    })
    .await;
    assert_eq!(got.borrow().as_deref(), Some("2.0.0"), "the approved pin");
    assert_eq!(result.expect("must install").version, "2.0.0");
}

/// Why: #14085 — an index that lags the crates.io API must fail the install,
/// not place the older version it has.
/// What: cargo can only serve 1.9.0 while 2.0.0 is approved; the install fails
/// and both names keep their bytes.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_index_without_the_approved_version_leaves_both_names_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let old = tempfile::tempdir().unwrap();
    place_installer(old.path(), &["trusty-installer", "tctl"], "2.0.0-rc.3");
    let result = install_by_cargo(dir.path(), |approved| {
        lagging_cargo_install(dir.path(), approved, "1.9.0")
    })
    .await;
    for name in ["trusty-installer", "tctl"] {
        let now = std::fs::read(dir.path().join(name)).unwrap();
        let before = std::fs::read(old.path().join(name)).unwrap();
        assert!(now == before, "1.9.0 replaced the rc at {name}");
    }
    assert!(result.is_err(), "a cargo failure must be reported");
}

/// Why: #14085 — the second layer: a cargo step that places another version
/// than the approved one must never read as a success or an optional skip.
/// What: a step that ignores the approved 2.0.0 and places 1.9.0 fails the
/// member as an integrity failure, which fails a bulk run too.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn an_install_that_lands_another_version_is_an_integrity_failure() {
    let dir = tempfile::tempdir().unwrap();
    let result = install_by_cargo(dir.path(), |_| {
        lagging_cargo_install(dir.path(), None, "1.9.0")
    })
    .await;
    let e = result.err().expect("1.9.0 was reported as a success");
    assert!(is_integrity_failure(&e), "{e:#}");
}

/// Why: #14085 — a second rename that fails leaves the two names on different
/// versions; a bulk run must report that as a failure, not an optional skip.
/// What: `tctl` becomes a non-empty directory once the version is approved, so
/// only `trusty-installer` is replaced; the member fails as an integrity
/// failure naming `tctl`.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_second_name_that_cannot_be_replaced_is_an_integrity_failure() {
    let (dir, built) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    place_installer(built.path(), &["trusty-installer", "tctl"], "2.0.0");
    let tctl = dir.path().join("tctl");
    let result = install_by_cargo(dir.path(), |_| {
        std::fs::remove_file(&tctl).unwrap();
        std::fs::create_dir_all(tctl.join("in-the-way")).unwrap();
        let staged = installer_cargo::stage_both(built.path(), dir.path());
        std::future::ready(staged.and_then(installer_cargo::Staged::rename_all))
    })
    .await;
    let e = result.err().expect("a half-placed installer was a success");
    let first = std::fs::read_to_string(dir.path().join("trusty-installer")).unwrap();
    assert!(!first.contains("rc.3"), "the first name must be replaced");
    assert!(is_integrity_failure(&e), "optional skip: {e:#}");
    let text = format!("{e:#}");
    assert!(text.contains(&tctl.display().to_string()), "{text}");
    assert!(text.contains("may now hold different versions"), "{text}");
}

/// Why: #14085 Fail-Open Check — an archive that replaces one name and then
/// fails falls back to cargo; a floor read before that write let an older
/// crates.io release replace the build just placed.
/// What: the 2.1.0 archive replaces `trusty-installer` and cannot stage `tctl`;
/// crates.io offers 2.0.0 over the running 1.9.0. Cargo never runs, 2.1.0 stays
/// and the member fails as an integrity failure.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_half_placed_archive_is_not_replaced_by_an_older_crates_io_release() {
    let fixture = InstallerFixture::serve(Some("2.1.0"), Some("2.0.0")).await;
    let dir = tempfile::tempdir().unwrap();
    place_installer(dir.path(), &["trusty-installer", "tctl"], "1.9.0");
    block_staging(dir.path(), "tctl");
    let ran = std::cell::Cell::new(false);
    let result = install_one_with(
        &installer_member(),
        &fixture.place(dir.path(), "1.9.0"),
        &SelfPin::new("1.9.0", None),
        |_| fake_cargo_install(dir.path(), "2.0.0", &ran),
    )
    .await;
    assert!(!ran.get(), "cargo install ran below the build just placed");
    let first = std::fs::read_to_string(dir.path().join("trusty-installer")).unwrap();
    assert!(first.contains("2.1.0"), "{first:?}");
    let e = result.err().expect("a half-placed installer was a success");
    assert!(is_integrity_failure(&e), "optional skip: {e:#}");
}

/// Why: #14085 — a second run can place a newer build while this one downloads
/// its archive; the floor read before the download did not see it.
/// What: 2.0.0 is downloaded over 1.9.0, and into an empty destination, while a
/// newer or an unreadable build lands at `tctl`. That build stays, nothing is
/// written, cargo does not run though crates.io has 2.2.0, and the member fails
/// as an integrity failure, so a bulk run fails too.
/// Test: This is the test.
#[cfg(unix)]
#[tokio::test]
async fn a_newer_build_placed_during_the_download_stays_and_fails_the_install() {
    for (installed, landed) in [
        (Some("1.9.0"), "2.1.0"),
        (None, "2.1.0"),
        (Some("1.9.0"), "2.0"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        if let Some(version) = installed {
            place_installer(dir.path(), &["trusty-installer", "tctl"], version);
        }
        let mut want = dir_snapshot(&[dir.path()]);
        want.insert(
            dir.path().join("tctl"),
            format!("#!/bin/sh\n{}\n", prints(landed)).into_bytes(),
        );
        let bin = dir.path().to_owned();
        let second_run = move || place_installer(&bin, &["tctl"], landed);
        let fixture =
            InstallerFixture::serve_during(Some("2.0.0"), Some("2.2.0"), second_run).await;
        let ran = std::cell::Cell::new(false);
        let result = install_one_with(
            &installer_member(),
            &fixture.place(dir.path(), "1.9.0"),
            &SelfPin::new("1.9.0", None),
            |_| fake_cargo_install(dir.path(), "2.2.0", &ran),
        )
        .await;
        let case = format!("{landed} over {installed:?}");
        assert!(!ran.get(), "{case}: cargo install ran");
        assert_eq!(dir_snapshot(&[dir.path()]), want, "{case}: replaced");
        let e = result.err().expect("the run must not report success");
        assert!(is_integrity_failure(&e), "{case}: optional skip: {e:#}");
        assert!(format!("{e:#}").contains(landed), "{case}: {e:#}");
    }
}
