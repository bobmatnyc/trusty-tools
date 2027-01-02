//! Leave a trusty-browser that is already the newest release in place (#14979).
//!
//! Why: placing the same version again replaces the file under the running
//! broker. `trusty-browser setup` compares the broker's start with the file's
//! change time, so every rerun of `tctl install` made a current broker look old
//! and ended the sessions of its agents.
//! What: [`keep_current`] runs before any download and only on macOS, the one
//! platform with that service.
//! Test: `install_keep_tests.rs`.

use crate::commands::browser_service;
use crate::commands::stable_set::StableMember;
use crate::download::installer_floor::InstallPlace;
use crate::download::release::{fetch_release_list, select_highest_semver};
use crate::download::version_guard::{probe_installed_build, InstalledBuild};

use super::install_member::InstalledBinary;

/// The installed browser, when it is complete and equals the newest release.
///
/// What: `None` for every other member, off macOS, without an installed build
/// in the install directory, when a binary of the member is missing or has
/// another version (an install that stopped between two files), when the
/// newest release differs, and when the release list cannot be read. `None`
/// means the normal install, which reports its own errors.
/// Test: `an_unchanged_browser_is_left_in_place`,
/// `a_browser_of_mixed_versions_is_installed_again`,
/// `only_the_browser_on_macos_is_kept`.
pub(super) async fn keep_current(
    macos: bool,
    m: &StableMember,
    place: &InstallPlace<'_>,
    have: Option<&InstalledBuild>,
) -> Option<InstalledBinary> {
    let have = have?;
    if !macos
        || m.crate_name != browser_service::MEMBER
        || have.path != place.install_dir.join(&m.binary)
    {
        return None;
    }
    for binary in m.binaries() {
        let path = place.install_dir.join(binary);
        let build = probe_installed_build(&m.crate_name, &[path.as_path()])
            .await
            .ok()??;
        if build.version != have.version {
            return None;
        }
    }
    let endpoints = place.endpoints.for_crate(&m.crate_name);
    let releases = fetch_release_list(&crate::download::http_client(), endpoints.releases_url)
        .await
        .ok()?;
    let newest = select_highest_semver(&releases, &m.crate_name).ok()?;
    (newest.version == have.version).then(|| InstalledBinary {
        path: have.path.clone(),
        version: have.version.clone(),
        existed_before: true,
        previous: Some(have.version.clone()),
    })
}

#[cfg(test)]
#[path = "install_keep_tests.rs"]
mod tests;
