//! The trusty-summarizer release archive, fetched the way `tctl install` does
//! (#12262, #12278).
//!
//! Why: 2.0.0 ships trusty-summarizer as a prebuilt archive. The installer
//! must request the file release.yml publishes, and a release that resolves
//! without that file must say which file is missing.
//! What: loopback release servers. One publishes a release with no archive
//! and checks the typed [`ArchiveUnavailable`] fact; one publishes no release
//! and checks there is no such fact; one serves an unparseable list. The ignored clean-HOME test packages the
//! locally built binary as release.yml does, installs it into an empty temp
//! HOME and runs `trusty-summarizer --version` from that PATH; its launcher is
//! `scripts/check_summarizer_clean_install.sh`.
//! Test: this module.

use super::test_fixture::{serve_fixture, sha256_hex, Routes};
use super::*;

const CRATE: &str = "trusty-summarizer";

/// The host's Tier-1 target, failing visibly elsewhere (#11817).
fn tier1() -> &'static str {
    super::mod_tests::require_tier1(platform::current_target())
}

/// Run the prebuilt pipeline for trusty-summarizer against `routes`.
async fn install_against(routes: Routes, dir: &std::path::Path) -> Outcome {
    let base = serve_fixture(routes).await;
    let releases_url = format!("{base}/releases");
    let download_base = format!("{base}/dl");
    try_install_prebuilt_at(
        &http_client(),
        &pinned::Endpoints {
            releases_url: &releases_url,
            download_base: &download_base,
        },
        CRATE,
        dir,
        None,
    )
    .await
}

/// A releases-list route publishing `trusty-summarizer-v<version>`.
fn release_list(version: &str) -> (String, (u16, Vec<u8>)) {
    let body = format!(r#"[{{"tag_name":"{CRATE}-v{version}","prerelease":false}}]"#);
    ("/releases".to_owned(), (200, body.into_bytes()))
}

/// Why (#12278): a release that resolved but carries no archive for this host
/// read as "no prebuilt for this platform" and an optional member skipped
/// with exit 0. The fallback must carry the missing archive's name.
/// What: publishes `trusty-summarizer-v0.2.0` with no assets; asserts a
/// `Fallback` whose `failure` names `trusty-summarizer-0.2.0-<target>.tar.gz`
/// and the URL release.yml uploads it under.
/// Test: This is the test.
#[tokio::test]
async fn a_resolved_release_with_no_archive_names_the_archive() {
    let target = tier1();
    let dir = tempfile::tempdir().unwrap();
    let routes: Routes = [release_list("0.2.0")].into_iter().collect();
    let outcome = install_against(routes, dir.path()).await;

    let Outcome::Fallback {
        failure: Some(PrebuiltFailure::Archive(missing)),
        ..
    } = &outcome
    else {
        panic!("a resolved release with no archive must name it: {outcome:?}")
    };
    let expected = format!("{CRATE}-0.2.0-{target}.tar.gz");
    assert_eq!(missing.archive, expected);
    assert!(
        missing
            .url
            .ends_with(&format!("/{CRATE}-v0.2.0/{expected}")),
        "{missing:?}"
    );
    assert!(missing.to_string().contains(&expected), "{missing}");
}

/// Why (#12341): with no release published there is no archive to name, so
/// the optional skip that keeps a fresh install green must stay available.
/// What: publishes an empty release list; asserts a `Fallback` with no
/// `failure`.
/// Test: This is the test.
#[tokio::test]
async fn no_published_release_carries_no_missing_archive() {
    tier1();
    let dir = tempfile::tempdir().unwrap();
    let routes: Routes = [("/releases".to_owned(), (200, b"[]".to_vec()))]
        .into_iter()
        .collect();
    let outcome = install_against(routes, dir.path()).await;
    assert!(
        matches!(outcome, Outcome::Fallback { failure: None, .. }),
        "no release means nothing to name: {outcome:?}"
    );
}

/// Why (#12262): a release list that does not parse was read as "no release
/// published", the fail-open path the 403 and 500 cases also took.
/// What: the release list answers 200 with a non-JSON body; asserts a
/// `Fallback` carrying `PrebuiltFailure::ReleaseList` naming the parse error.
/// Test: This is the test.
#[tokio::test]
async fn an_unparseable_release_list_is_a_release_list_failure() {
    tier1();
    let dir = tempfile::tempdir().unwrap();
    let routes: Routes = [("/releases".to_owned(), (200, b"<html>".to_vec()))]
        .into_iter()
        .collect();
    let outcome = install_against(routes, dir.path()).await;
    let Outcome::Fallback {
        failure: Some(PrebuiltFailure::ReleaseList(unfetched)),
        ..
    } = &outcome
    else {
        panic!("an unparseable release list is a fault: {outcome:?}")
    };
    assert!(unfetched.cause.contains("deserialising"), "{unfetched:?}");
}

/// trusty-summarizer's version, read from its manifest.
fn summarizer_version() -> String {
    let manifest = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../trusty-summarizer/Cargo.toml"
    );
    let text = std::fs::read_to_string(manifest).expect("read trusty-summarizer/Cargo.toml");
    text.lines()
        .find_map(|l| l.strip_prefix("version = \""))
        .and_then(|v| v.strip_suffix('"'))
        .expect("a package version line")
        .to_owned()
}

/// The locally built `trusty-summarizer`: `TRUSTY_SUMMARIZER_BIN`, else the
/// binary cargo placed beside this test's `deps/` directory.
fn local_summarizer_bin() -> std::path::PathBuf {
    if let Some(bin) = std::env::var_os("TRUSTY_SUMMARIZER_BIN") {
        return bin.into();
    }
    let exe = std::env::current_exe().expect("test executable path");
    let profile_dir = exe
        .parent()
        .and_then(std::path::Path::parent)
        .expect("<target>/<profile>/deps/<test>");
    profile_dir.join(CRATE)
}

/// Package `bin` the way release.yml's "Package" step does: one top-level
/// `<crate>-<version>-<target>/` directory holding the binary and `LICENSE`,
/// named `<crate>-<version>-<target>.tar.gz`. Returns `(file name, bytes)`.
fn release_yml_archive(bin: &std::path::Path, version: &str, target: &str) -> (String, Vec<u8>) {
    use flate2::{write::GzEncoder, Compression};
    // Spelled here, not via `release::asset_filename`, so a drift between the
    // installer's name and release.yml's `${CRATE}-${VERSION}-${SUFFIX}` fails.
    let asset = format!("{CRATE}-{version}-{target}");
    let mut ar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let entries: [(&str, Vec<u8>, u32); 2] = [
        (CRATE, std::fs::read(bin).expect("read the binary"), 0o755),
        ("LICENSE", b"MIT\n".to_vec(), 0o644),
    ];
    for (name, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        ar.append_data(&mut header, format!("{asset}/{name}"), data.as_slice())
            .expect("add an archive entry");
    }
    let bytes = ar.into_inner().unwrap().finish().unwrap();
    (format!("{asset}.tar.gz"), bytes)
}

/// Why (#12262): after a fresh install `trusty-summarizer --version` must run
/// from PATH. Only an archive of the real binary, laid out as release.yml
/// lays it out, proves the asset name and the installer's extraction agree.
/// What: packages the locally built binary (see [`local_summarizer_bin`]),
/// serves it beside a `.sha256` under `trusty-summarizer-v<version>`,
/// installs into `<empty HOME>/.cargo/bin` with no crates.io and no cargo
/// fallback, then runs `trusty-summarizer --version` with a cleared
/// environment whose PATH starts at that directory.
/// Launcher: `scripts/check_summarizer_clean_install.sh`.
/// Test: This is the test.
#[tokio::test]
#[ignore = "needs a built trusty-summarizer: run scripts/check_summarizer_clean_install.sh"]
async fn summarizer_archive_installs_into_a_clean_home() {
    let target = tier1();
    let version = summarizer_version();
    let bin = local_summarizer_bin();
    assert!(
        bin.is_file(),
        "build trusty-summarizer first: {}",
        bin.display()
    );
    let (file, bytes) = release_yml_archive(&bin, &version, target);

    let key = format!("/dl/{CRATE}-v{version}/{file}");
    let sidecar = format!("{}  {file}\n", sha256_hex(&bytes)).into_bytes();
    let routes: Routes = [
        release_list(&version),
        (format!("{key}.sha256"), (200, sidecar)),
        (key, (200, bytes)),
    ]
    .into_iter()
    .collect();

    let home = tempfile::tempdir().unwrap();
    let bin_dir = home.path().join(".cargo/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let outcome = install_against(routes, &bin_dir).await;
    let Outcome::Installed {
        paths,
        version: got,
    } = &outcome
    else {
        panic!("the local archive must install without a cargo fallback: {outcome:?}")
    };
    assert_eq!(got, &version);
    assert_eq!(
        paths,
        &vec![bin_dir.join(CRATE)],
        "only the binary is placed"
    );

    let path_var = format!("{}:/usr/bin:/bin", bin_dir.display());
    let out = std::process::Command::new(CRATE)
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", &path_var)
        .output()
        .expect("trusty-summarizer resolves from the clean PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "--version failed: {stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains(&version), "{stdout}");
}

/// Why (#12262): release.yml builds the archive and the installer keeps the
/// binaries it expects from it; a binary list or asset variant that drifts
/// between the two ships an archive the installer drops or never requests.
/// What: parses release.yml's trusty-summarizer block; asserts `BINARIES`
/// equals the installer's `installed_binaries` set, and that no AL2023 asset
/// is built while the installer never routes the crate to one.
/// Test: This is the test.
#[test]
fn release_yml_summarizer_block_matches_the_installer() {
    let yml = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/workflows/release.yml"
    ))
    .expect("read release.yml");
    let start = yml
        .find(r#"elif [[ "$CRATE" == "trusty-summarizer" ]]; then"#)
        .expect("release.yml has a trusty-summarizer block");
    let block = &yml[start..];
    // The block ends at the next branch of the `if` chain.
    let end = block
        .lines()
        .skip(1)
        .find(|l| l.trim_start().starts_with("elif ") || l.trim() == "else")
        .and_then(|l| block.find(l))
        .expect("the trusty-summarizer block ends");
    let block = &block[..end];
    let value = |key: &str| -> String {
        block
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{key}=\"")))
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or_else(|| panic!("{key} in the trusty-summarizer block"))
            .to_owned()
    };
    assert_eq!(value("CARGO_PKG"), CRATE);
    let bins: Vec<String> = value("BINARIES")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(bins, trusty_common::bin_resolve::installed_binaries(CRATE));
    assert_eq!(value("AL2023_VARIANT"), "false");
    assert!(
        !glibc::ORT_CRATES.contains(&CRATE),
        "no AL2023 asset is built, so the installer must never request one"
    );
}
