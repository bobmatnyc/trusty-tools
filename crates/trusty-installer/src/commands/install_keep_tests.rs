//! Tests for `install_keep.rs` (#14979): loopback release list, fake binaries.

use std::path::Path;

use super::*;
use crate::commands::stable_set::stable_set;
use crate::download::pinned::{EndpointSource, Endpoints};
use crate::download::test_fixture::{serve_fixture, write_fake_binary, Routes};

fn member(name: &str) -> StableMember {
    stable_set()
        .into_iter()
        .find(|m| m.crate_name == name)
        .expect("a stable-set member")
}

/// Place both browser binaries: `browser` and `mcp` are their versions.
fn place_browser(dir: &Path, browser: &str, mcp: &str) {
    write_fake_binary(
        dir,
        "trusty-browser",
        &format!("echo 'trusty-browser {browser}'"),
    );
    write_fake_binary(
        dir,
        "trusty-browser-mcp",
        &format!("echo 'trusty-browser-mcp {mcp}'"),
    );
}

/// [`keep_current`] for `name` in `dir`, where `newest` is the newest release
/// of that crate; `None` answers the release list with a 500.
async fn keep(
    macos: bool,
    name: &str,
    dir: &Path,
    newest: Option<&str>,
) -> Option<InstalledBinary> {
    let list = newest.map_or((500, b"down".to_vec()), |v| {
        let body = format!(r#"[{{"tag_name":"{name}-v{v}","prerelease":false}}]"#);
        (200, body.into_bytes())
    });
    let base = serve_fixture(Routes::from([("/releases".to_owned(), list)])).await;
    let (releases_url, download_base) = (format!("{base}/releases"), format!("{base}/dl"));
    let place = InstallPlace {
        install_dir: dir,
        cargo_bin_dir: dir,
        endpoints: EndpointSource::Fixed(Endpoints {
            releases_url: &releases_url,
            download_base: &download_base,
        }),
        crates_io_api: &base,
        running: "0.0.0",
    };
    let m = member(name);
    let have = probe_installed_build(name, &[dir.join(&m.binary).as_path()])
        .await
        .expect("a readable build");
    keep_current(macos, &m, &place, have.as_ref()).await
}

/// Why: a rerun that replaced the same version made a current broker look old.
/// What: the newest version, complete, is kept and counts as not placed. A
/// newer release, a release list that cannot be read, and no installed browser
/// go to the normal install.
/// Test: This is the test.
#[tokio::test]
async fn an_unchanged_browser_is_left_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(keep(true, "trusty-browser", dir.path(), Some("0.14.0"))
        .await
        .is_none());
    place_browser(dir.path(), "0.14.0", "0.14.0");
    let kept = keep(true, "trusty-browser", dir.path(), Some("0.14.0"))
        .await
        .expect("kept");
    assert_eq!(kept.version, "0.14.0");
    assert_eq!(kept.path, dir.path().join("trusty-browser"));
    assert!(kept.existed_before && !kept.placed_new());
    for newest in [Some("0.15.0"), None] {
        assert!(keep(true, "trusty-browser", dir.path(), newest)
            .await
            .is_none());
    }
}

/// Why: an install that stopped between the two files must be finished.
/// What: an older, a broken or a missing `trusty-browser-mcp` is not kept.
/// Test: This is the test.
#[tokio::test]
async fn a_browser_of_mixed_versions_is_installed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    place_browser(dir.path(), "0.14.0", "0.13.2");
    let kept = || keep(true, "trusty-browser", dir.path(), Some("0.14.0"));
    assert!(kept().await.is_none());
    write_fake_binary(dir.path(), "trusty-browser-mcp", "exit 3");
    assert!(kept().await.is_none());
    std::fs::remove_file(dir.path().join("trusty-browser-mcp")).expect("removed");
    assert!(kept().await.is_none());
}

/// What: off macOS, and for another member, the install is as before.
/// Test: This is the test.
#[tokio::test]
async fn only_the_browser_on_macos_is_kept() {
    let dir = tempfile::tempdir().expect("tempdir");
    place_browser(dir.path(), "0.14.0", "0.14.0");
    assert!(keep(false, "trusty-browser", dir.path(), Some("0.14.0"))
        .await
        .is_none());
    write_fake_binary(dir.path(), "trusty-search", "echo 'trusty-search 1.0.0'");
    assert!(keep(true, "trusty-search", dir.path(), Some("1.0.0"))
        .await
        .is_none());
}
