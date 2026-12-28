//! The trusty-summarizer release archive, fetched the way `tctl install` does
//! (#12262, #12278, #12470).
//!
//! Why: the trusty-mpm 2.0.0 release ships trusty-summarizer (crate 0.2.0,
//! tag `trusty-summarizer-v0.2.0`) as a prebuilt archive holding the CLI
//! and its converter worker. The installer must request the file release.yml
//! publishes, place both binaries, and a release that resolves without that
//! file, or with an archive lacking the converter, must say what is missing.
//! What: loopback release servers. One publishes a release with no archive
//! and checks the typed [`ArchiveUnavailable`] fact; one publishes no release
//! and checks there is no such fact; one serves an unparseable list; two
//! serve archives with and without the converter. The ignored clean-HOME
//! test packages the locally built binaries as release.yml does, installs
//! them into an empty temp HOME and, from that PATH, runs `--version` and
//! converts a PDF and a .docx; its launcher is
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

/// The binaries the trusty-summarizer archive must carry (#12470), spelled
/// here so a drift in release.yml or in trusty-common's table fails a test.
const RELEASE_BINARIES: [&str; 2] = ["trusty-summarizer", "trusty-summarizer-convert"];

/// The PDF/Office converter worker, the archive's second binary (#12470).
const CONVERTER: &str = "trusty-summarizer-convert";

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

/// The locally built converter worker: `TRUSTY_SUMMARIZER_CONVERT_BIN`, else
/// the file beside [`local_summarizer_bin`].
fn local_converter_bin() -> std::path::PathBuf {
    if let Some(bin) = std::env::var_os("TRUSTY_SUMMARIZER_CONVERT_BIN") {
        return bin.into();
    }
    local_summarizer_bin().with_file_name(CONVERTER)
}

/// Package `files` the way release.yml's "Package" step does: one top-level
/// `<crate>-<version>-<target>/` directory holding each `(name, bytes)` at
/// mode 0755 and `LICENSE` at 0644, named `<crate>-<version>-<target>.tar.gz`.
/// Returns `(file name, bytes)`.
fn release_yml_archive(
    files: &[(&str, Vec<u8>)],
    version: &str,
    target: &str,
) -> (String, Vec<u8>) {
    use flate2::{write::GzEncoder, Compression};
    // Spelled here, not via `release::asset_filename`, so a drift between the
    // installer's name and release.yml's `${CRATE}-${VERSION}-${SUFFIX}` fails.
    let asset = format!("{CRATE}-{version}-{target}");
    let mut ar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    let license = ("LICENSE", b"MIT\n".to_vec(), 0o644);
    let entries = files
        .iter()
        .map(|(name, data)| (*name, data.clone(), 0o755))
        .chain(std::iter::once(license));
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

/// Routes publishing `files` as release `trusty-summarizer-v<version>`, the
/// archive beside its `.sha256`.
fn release_routes(files: &[(&str, Vec<u8>)], version: &str, target: &str) -> Routes {
    let (file, bytes) = release_yml_archive(files, version, target);
    let key = format!("/dl/{CRATE}-v{version}/{file}");
    let sidecar = format!("{}  {file}\n", sha256_hex(&bytes)).into_bytes();
    [
        release_list(version),
        (format!("{key}.sha256"), (200, sidecar)),
        (key, (200, bytes)),
    ]
    .into_iter()
    .collect()
}

/// Why (#12470): a release install answered `worker_missing` for every PDF
/// and Office file because only `trusty-summarizer` was placed.
/// What: an archive carrying both release binaries (stand-in bytes) installs
/// both into the bin directory, in archive order.
/// Test: This is the test.
#[tokio::test]
async fn an_archive_with_the_converter_places_both_binaries() {
    let target = tier1();
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<(&str, Vec<u8>)> = RELEASE_BINARIES
        .iter()
        .map(|b| (*b, b"#!/bin/sh\n".to_vec()))
        .collect();
    let outcome = install_against(release_routes(&files, "0.2.0", target), dir.path()).await;
    let Outcome::Installed { paths, .. } = &outcome else {
        panic!("a complete archive must install: {outcome:?}")
    };
    let want: Vec<_> = RELEASE_BINARIES
        .iter()
        .map(|b| dir.path().join(b))
        .collect();
    assert_eq!(paths, &want);
    for path in &want {
        assert!(path.is_file(), "{} not placed", path.display());
    }
}

/// Why (#12470): an archive without the converter installed the CLI alone
/// with a warn line, so PDF and Office files failed later with no install
/// error. The prebuilt path must refuse it and name the converter.
/// What: an archive with `trusty-summarizer` only; asserts the outcome is a
/// `Fallback` whose archive failure names `trusty-summarizer-convert`, and
/// that nothing was placed. The cargo fallback that follows is gated by
/// `companions::verify_companions` (see the install and upgrade
/// `a_cli_only_cargo_fallback_*` tests).
/// Test: This is the test.
#[tokio::test]
async fn an_archive_without_the_converter_falls_back_naming_it() {
    let target = tier1();
    let dir = tempfile::tempdir().unwrap();
    let files = [(CRATE, b"#!/bin/sh\n".to_vec())];
    let outcome = install_against(release_routes(&files, "0.2.0", target), dir.path()).await;
    let Outcome::Fallback {
        failure: Some(PrebuiltFailure::Archive(missing)),
        ..
    } = &outcome
    else {
        panic!("an archive without the converter must fail: {outcome:?}")
    };
    assert!(missing.cause.contains(CONVERTER), "{missing:?}");
    assert!(
        !dir.path().join(CRATE).exists(),
        "a half archive places nothing"
    );
}

/// The outcome of installing a trusty-summarizer 0.2.0 archive that holds the
/// CLI only, the state that sends `tctl install` and `tctl upgrade` to their
/// cargo fallback (#12470). Asserts it is that fallback.
pub(crate) async fn cli_only_archive_fallback() -> Outcome {
    let target = tier1();
    let dir = tempfile::tempdir().unwrap();
    let files = [(CRATE, b"#!/bin/sh\n".to_vec())];
    let outcome = install_against(release_routes(&files, "0.2.0", target), dir.path()).await;
    assert!(
        matches!(outcome, Outcome::Fallback { .. }),
        "a CLI-only archive falls back: {outcome:?}"
    );
    outcome
}

/// Write a `trusty-summarizer` stub into `dir` that prints
/// `trusty-summarizer <version>` for `--version` and, for `worker`, answers
/// as the real CLI does: `status: ok` naming the converter beside it, or a
/// `worker_missing` error and exit 2 when there is none (#12470).
pub(crate) fn summarizer_stub(dir: &std::path::Path, version: &str) -> std::path::PathBuf {
    let path = dir.join(CRATE);
    let body = format!(
        "#!/bin/sh\n\
         d=$(cd \"$(dirname \"$0\")\" && pwd)\n\
         case \"$1\" in\n\
         --version) echo '{CRATE} {version}' ;;\n\
         worker) if [ -x \"$d/{CONVERTER}\" ]; then\n\
           echo \"{{\\\"status\\\":\\\"ok\\\",\\\"worker\\\":\\\"$d/{CONVERTER}\\\"}}\"\n\
         else\n\
           echo '{{\"status\":\"error\",\"error\":{{\"kind\":\"worker_missing\"}}}}'; exit 2\n\
         fi ;;\n\
         esac\n"
    );
    trusty_common::exec_stub::write_executable(&path, body).expect("write the summarizer stub");
    path
}

/// A converter fixture from the worker's committed set (no author metadata;
/// see `workers/summarizer-convert/tests/fixtures/README.md`).
fn converter_fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../workers/summarizer-convert/tests/fixtures")
        .join(name)
}

/// Run `trusty-summarizer <args>` from the clean PATH, asserting exit 0;
/// returns stdout.
fn run_clean(home: &std::path::Path, path_var: &str, args: &[&str]) -> String {
    let out = std::process::Command::new(CRATE)
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("PATH", path_var)
        .output()
        .expect("trusty-summarizer resolves from the clean PATH");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "`{CRATE} {args:?}` failed: {stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Why (#12262, #12470): after a fresh install `trusty-summarizer --version`
/// must run from PATH, and a PDF and a .docx must convert with no extra step.
/// Only an archive of the real binaries, laid out as release.yml lays them
/// out, proves the asset name, the installer's extraction and the worker
/// lookup agree.
/// What: packages the locally built CLI and converter (see
/// [`local_summarizer_bin`], [`local_converter_bin`]), serves them under
/// `trusty-summarizer-v<version>`, installs into `<empty HOME>/.cargo/bin`
/// with no crates.io and no cargo fallback, asserts both are placed, then with
/// a cleared environment whose PATH starts at that directory runs
/// `--version`, `worker` (finds the placed converter) and `size` and `read`
/// on a PDF and a .docx fixture.
/// Launcher: `scripts/check_summarizer_clean_install.sh`.
/// Test: This is the test.
#[tokio::test]
#[ignore = "needs a built trusty-summarizer and converter: run scripts/check_summarizer_clean_install.sh"]
async fn summarizer_archive_installs_into_a_clean_home() {
    let target = tier1();
    let version = summarizer_version();
    let mut files = Vec::new();
    for (name, bin) in [
        (CRATE, local_summarizer_bin()),
        (CONVERTER, local_converter_bin()),
    ] {
        assert!(bin.is_file(), "build {name} first: {}", bin.display());
        files.push((name, std::fs::read(&bin).expect("read a built binary")));
    }

    let home = tempfile::tempdir().unwrap();
    let bin_dir = home.path().join(".cargo/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let outcome = install_against(release_routes(&files, &version, target), &bin_dir).await;
    let Outcome::Installed {
        paths,
        version: got,
    } = &outcome
    else {
        panic!("the local archive must install without a cargo fallback: {outcome:?}")
    };
    assert_eq!(got, &version);
    let want: Vec<_> = RELEASE_BINARIES.iter().map(|b| bin_dir.join(b)).collect();
    assert_eq!(paths, &want, "both release binaries are placed");

    let path_var = format!("{}:/usr/bin:/bin", bin_dir.display());
    let stdout = run_clean(home.path(), &path_var, &["--version"]);
    assert!(stdout.contains(&version), "{stdout}");

    let check: serde_json::Value =
        serde_json::from_str(run_clean(home.path(), &path_var, &["worker"]).trim())
            .expect("`worker` prints one JSON line");
    assert_eq!(check["status"], "ok", "{check}");
    let found = std::path::Path::new(check["worker"].as_str().unwrap_or_default())
        .canonicalize()
        .expect("the reported worker exists");
    assert_eq!(found, bin_dir.join(CONVERTER).canonicalize().unwrap());

    let pdf = converter_fixture("survey.pdf");
    let docx = converter_fixture("survey.docx");
    let sizes = run_clean(
        home.path(),
        &path_var,
        &["size", pdf.to_str().unwrap(), docx.to_str().unwrap()],
    );
    let sizes: Vec<serde_json::Value> = sizes
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON line per file"))
        .collect();
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    for (size, format) in sizes.iter().zip(["pdf", "docx"]) {
        assert_eq!(size["format"], format, "{size}");
        assert!(size["error"].is_null(), "{size}");
        assert!(size["tokens_est"].as_u64().unwrap_or(0) > 0, "{size}");
    }
    for (doc, size) in [&pdf, &docx].into_iter().zip(&sizes) {
        let lines = format!("1-{}", size["lines"].as_u64().unwrap_or(1));
        let text = run_clean(
            home.path(),
            &path_var,
            &["read", "--lines", &lines, doc.to_str().unwrap()],
        );
        // The fixtures' known text (fixtures/README.md).
        assert!(
            text.contains("forty two lights"),
            "{}: {text}",
            doc.display()
        );
    }
}

/// Why (#12262, #12470): release.yml builds the archive and the installer
/// keeps the binaries it expects from it; a binary list or asset variant that
/// drifts between the two ships an archive the installer drops or never
/// requests. The converter is a separate workspace pinned to 1.98.1 (MSRV
/// 1.94, published as its own crate, #13966), so both binaries build there.
/// What: parses release.yml's trusty-summarizer block; asserts `BINARIES`
/// equals [`RELEASE_BINARIES`] and the installer's `installed_binaries` set,
/// that `CARGO_DIR` is the worker workspace (which pins its own toolchain)
/// and the build step runs cargo there, that `CARGO_FEATURES` turns on the
/// worker's `summarizer-backends` (#13966: without it the shipped CLI has no
/// fastembed or ureq backends), and (#13712) that the AL2023 load-dynamic
/// asset is built while the installer routes the crate to it.
/// Test: This is the test.
#[test]
fn release_yml_summarizer_block_matches_the_installer() {
    let yml = release_yml();
    let block = ReleaseBlock::of(&yml, CRATE);
    let value = |key: &str| block.value(key);
    assert_eq!(value("CARGO_PKG"), CRATE);
    let bins: Vec<String> = value("BINARIES")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert_eq!(bins, RELEASE_BINARIES);
    assert_eq!(bins, trusty_common::bin_resolve::installed_binaries(CRATE));

    let cargo_dir = value("CARGO_DIR");
    assert_eq!(cargo_dir, "workers/summarizer-convert");
    let toolchain = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(&cargo_dir)
        .join("rust-toolchain.toml");
    assert!(
        toolchain.is_file(),
        "{} pins the worker toolchain",
        toolchain.display()
    );
    assert!(
        yml.contains(r#"cd "${{ matrix.cargo_dir }}""#),
        "the build step must run cargo in matrix.cargo_dir"
    );
    // #13966: the worker links trusty-summarizer with default features off.
    assert_eq!(
        value("CARGO_FEATURES"),
        "trusty-summarizer-convert/summarizer-backends"
    );

    // #13712: the AL2023 asset exists, and the installer routes to it.
    assert_eq!(value("AL2023_VARIANT"), "true");
    // #13966: the AL2023 legs build with AL2023_FEATURES alone, so it keeps
    // the backends as well.
    assert_eq!(
        value("AL2023_FEATURES"),
        "trusty-summarizer-convert/summarizer-backends,trusty-summarizer/load-dynamic"
    );
    assert!(
        glibc::ORT_CRATES.contains(&CRATE),
        "the AL2023 asset is built, so a low-glibc host must be routed to it"
    );
}

/// Why (#13712): the installer prints the `ORT_DYLIB_PATH` note from
/// `load_dynamic`; if release.yml builds a crate's arm64 gnu asset another way,
/// a host gets a note it does not need or a binary that will not start. The
/// arm64 gnu leg is load-dynamic for trusty-search only.
/// What: for each ORT crate, reads its block's `AARCH64_GNU_LOAD_DYNAMIC`,
/// asserts the pinned per-crate value, and asserts the installer's arm64
/// choice at glibc 2.39 and unknown reports the same; then asserts the value
/// reaches the arm64 matrix entry's feature choice.
/// Test: This is the test.
#[test]
fn release_yml_arm64_gnu_load_dynamic_matches_installer() {
    use super::platform::TARGET_LINUX_ARM64;
    let yml = release_yml();
    let rows = [
        ("trusty-search", "true"),
        ("trusty-memory", "false"),
        ("trusty-summarizer", "false"),
    ];
    for krate in glibc::ORT_CRATES {
        assert!(rows.iter().any(|(k, _)| *k == krate), "{krate} needs a row");
    }
    for (krate, expected) in rows {
        let value = ReleaseBlock::of(&yml, krate).value("AARCH64_GNU_LOAD_DYNAMIC");
        assert_eq!(value, expected, "{krate} arm64 gnu feature choice");
        assert_eq!(
            glibc::ARM64_GNU_LOAD_DYNAMIC_CRATES.contains(&krate),
            expected == "true",
            "{krate}"
        );
        for host in [Some((2, 39)), None] {
            let choice = glibc::select_asset_suffix(krate, TARGET_LINUX_ARM64, host);
            assert_eq!(choice.suffix, TARGET_LINUX_ARM64, "{krate} {host:?}");
            assert_eq!(choice.load_dynamic, expected == "true", "{krate} {host:?}");
        }
    }
    for wiring in [
        r#"echo "aarch64_gnu_load_dynamic=$AARCH64_GNU_LOAD_DYNAMIC""#,
        "AARCH64_GNU_LOAD_DYNAMIC: ${{ steps.config.outputs.aarch64_gnu_load_dynamic }}",
        r#"arm64_gnu_ld = os.environ["AARCH64_GNU_LOAD_DYNAMIC"] == "true""#,
        r#"native_linux_entry("aarch64-unknown-linux-gnu", use_al2023_features=arm64_gnu_ld)"#,
    ] {
        assert!(yml.contains(wiring), "release.yml lacks `{wiring}`");
    }
}

/// `.github/workflows/release.yml`, read from the workspace.
pub(crate) fn release_yml() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/workflows/release.yml"
    ))
    .expect("read release.yml")
}

/// One crate's `[el]if [[ "$CRATE" == "<crate>" ]]` block of release.yml.
///
/// Why (#13675): the summarizer and browser drift tests read the same block
/// shape; one parser keeps them from drifting apart.
/// What: the text from the crate's `if`/`elif` line to the next `elif` or
/// `else` (#13712: trusty-search's block is the chain's first, an `if`).
pub(crate) struct ReleaseBlock<'a> {
    krate: &'a str,
    text: &'a str,
}

impl<'a> ReleaseBlock<'a> {
    /// The block for `krate`; panics, naming it, when release.yml has none.
    pub(crate) fn of(yml: &'a str, krate: &'a str) -> Self {
        let start = yml
            .find(&format!(r#"if [[ "$CRATE" == "{krate}" ]]; then"#))
            .unwrap_or_else(|| panic!("release.yml has a {krate} block"));
        let block = &yml[start..];
        // The block ends at the next branch of the `if` chain.
        let end = block
            .lines()
            .skip(1)
            .find(|l| l.trim_start().starts_with("elif ") || l.trim() == "else")
            .and_then(|l| block.find(l))
            .unwrap_or_else(|| panic!("the {krate} block ends"));
        Self {
            krate,
            text: &block[..end],
        }
    }

    /// The quoted value of `KEY="…"` in the block; panics when absent.
    pub(crate) fn value(&self, key: &str) -> String {
        self.text
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{key}=\"")))
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or_else(|| panic!("{key} in the {} block", self.krate))
            .to_owned()
    }
}
