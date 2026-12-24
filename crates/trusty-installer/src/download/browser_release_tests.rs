//! release.yml's trusty-browser block against the installer (#13675).
//!
//! Why: `tctl install trusty-browser` fetches the archive release.yml builds
//! and keeps the binaries `installed_binaries` names; a list that drifts
//! between the two ships an archive the installer drops or never finds.
//! What: one parse of release.yml through the summarizer test's
//! [`ReleaseBlock`].
//! Test: this module.

use super::summarizer_release_tests::{release_yml, ReleaseBlock};

const CRATE: &str = "trusty-browser";

/// Why (#13675): the trusty-browser block shipped as a separate commit from
/// the installer's member row; nothing tied their binary lists together.
/// What: release.yml's trusty-browser block builds `CARGO_PKG` trusty-browser,
/// its `BINARIES` equal `installed_binaries("trusty-browser")` in order and
/// the set tctl signs as `com.trusty.browser`, and it builds no AL2023 asset,
/// which the installer never requests for this crate.
/// Test: This is the test.
#[test]
fn release_yml_browser_block_matches_the_installer() {
    let yml = release_yml();
    let block = ReleaseBlock::of(&yml, CRATE);
    assert_eq!(block.value("CARGO_PKG"), CRATE);
    let bins: Vec<String> = block
        .value("BINARIES")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(bins, trusty_common::bin_resolve::installed_binaries(CRATE));
    let signed = crate::commands::macos_signing::binaries_for_set(
        crate::commands::macos_signing::BROWSER_SET,
    );
    assert_eq!(bins, signed, "tctl signs every binary the archive ships");
    assert_eq!(block.value("AL2023_VARIANT"), "false");
    assert!(
        !super::glibc::ORT_CRATES.contains(&CRATE),
        "no AL2023 asset is built, so the installer must never request one"
    );
}
