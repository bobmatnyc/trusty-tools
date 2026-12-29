//! Tests for `installer_floor.rs` (#14085). No request is made.

use super::*;
use crate::download::test_fixture::place_installer;

/// Why: the floor is only as good as the builds it reads.
/// What: the highest build at each name of each directory in turn, the others
/// older, sets the floor over an older running build; a running build above all
/// of them, or alone, sets it instead.
/// Test: This is the test.
#[tokio::test]
async fn the_floor_is_the_highest_of_every_installed_and_the_running_build() {
    let (bin, cargo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let place = |running| InstallPlace {
        install_dir: bin.path(),
        cargo_bin_dir: cargo.path(),
        endpoints: EndpointSource::PerCrate,
        crates_io_api: "",
        running,
    };
    let floor = InstallerFloor::read(&place("1.0.0")).await.unwrap();
    assert!(floor.installed.is_none());
    assert_eq!(floor.build.version, "1.0.0", "nothing is installed");

    let spots = [bin.path(), cargo.path()]
        .map(|dir| [(dir, "trusty-installer"), (dir, "tctl")])
        .concat();
    for highest in &spots {
        for spot in &spots {
            let version = if spot == highest {
                "2.0.0-rc.3"
            } else {
                "1.9.0"
            };
            place_installer(spot.0, &[spot.1], version);
        }
        let floor = InstallerFloor::read(&place("1.9.5")).await.unwrap();
        assert_eq!(floor.build.version, "2.0.0-rc.3");
        assert_eq!(floor.build.path, highest.0.join(highest.1));
        let floor = InstallerFloor::read(&place("2.0.0")).await.unwrap();
        assert_eq!(floor.build.version, "2.0.0", "the running build is higher");
    }
}

/// Why: a kept installer is a success, so its message is all the user sees.
/// What: an rc running with nothing installed, refusing 0.18.0; the message
/// names both versions and that nothing was written.
/// Test: This is the test.
#[tokio::test]
async fn the_kept_message_names_both_versions_and_that_nothing_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut place = InstallPlace::production(dir.path(), dir.path());
    place.running = "0.19.0-rc.3";
    let floor = InstallerFloor::read(&place).await.unwrap();
    let refusal = version_guard::check_no_downgrade(INSTALLER, &floor.build, "0.18.0").unwrap_err();
    let shown = floor.kept_message(&refusal).expect("the rc is kept");
    for want in ["0.19.0-rc.3", "0.18.0", "nothing was written"] {
        assert!(shown.contains(want), "{want:?} missing from {shown:?}");
    }
}
