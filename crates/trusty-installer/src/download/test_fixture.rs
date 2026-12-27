//! Loopback release-server fixtures shared by the download-path test suites.
//!
//! Why: `pinned/tests.rs` built a path-routing fixture server so its fail-closed
//! arms could be proved without a live network call. #5518 needs the same thing
//! for `try_install_prebuilt`'s verify step, and a second copy would be two
//! fixture servers to keep in step — the drift risk the crate's duplicate rule
//! exists to avoid. This is that server, extracted, with both suites calling it.
//!
//! What: [`serve_fixture`] answers fixed bodies per request path on loopback;
//! [`fake_tarball`] builds an archive shaped like a real release asset; and
//! [`sha256_hex`] computes the digest a `.sha256` sidecar would carry.
//!
//! Test: Every test in `pinned::tests` and `download::mod_tests`.

use std::collections::HashMap;
use std::sync::Arc;

/// Routes a fixture server answers: path → (status code, body bytes).
pub(crate) type Routes = HashMap<String, (u16, Vec<u8>)>;

/// Serve fixed responses per PATH on loopback, for as long as the test runs.
///
/// Why: Every fail-closed arm must be provable WITHOUT a live network call.
/// The crate's `commands::test_support` stubs answer a fixed SEQUENCE with JSON
/// bodies; these pipelines issue three requests and one of them is a binary
/// tarball, so this needs path routing and byte bodies. Same raw-`TcpListener`
/// vehicle, no new dev-dependency.
///
/// What: Binds an ephemeral loopback port, spawns an accept loop, and answers
/// each request from `routes` (404 for anything unrouted). Returns the base URL.
pub(crate) async fn serve_fixture(routes: Routes) -> String {
    serve_fixture_with(routes, |_| ()).await
}

/// [`serve_fixture`], calling `on_request` with each path before it is answered.
///
/// Why: #14085 — a test must change the destination while a download runs.
async fn serve_fixture_with(
    routes: Routes,
    on_request: impl Fn(&str) + Send + Sync + 'static,
) -> String {
    let routes = Arc::new(routes);
    let on_request = Arc::new(on_request);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let routes = Arc::clone(&routes);
            let on_request = Arc::clone(&on_request);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                // Drain the header block before replying — the split-request
                // flake shape `test_support::serve_fixed` documents.
                let mut acc = Vec::with_capacity(2048);
                let mut chunk = [0u8; 2048];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) => break,
                        Ok(n) => {
                            acc.extend_from_slice(&chunk[..n]);
                            if acc.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let head = String::from_utf8_lossy(&acc);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_owned();
                on_request(&path);
                let (status, body) = match routes.get(&path) {
                    Some((s, b)) => (*s, b.clone()),
                    None => (404, b"not found".to_vec()),
                };
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// A `.tar.gz` holding one executable that prints `version_line`.
///
/// Why: The pinned path probes the staged binary with `--version`, so the
/// fixture must be genuinely executable — a byte blob would prove nothing about
/// the version gate.
///
/// What: One 0755 shell script named `binary`, plus the non-executable
/// `LICENSE` every real release tarball in this workspace also ships (#5495 —
/// without it the suite was green while a multi-tool set collided on
/// `tools/LICENSE` and could never install).
pub(crate) fn fake_tarball(binary: &str, version_line: &str) -> Vec<u8> {
    fake_tarball_bins(&[binary], version_line)
}

/// [`fake_tarball`] with one 0755 script per name in `binaries`.
///
/// Why: `trusty-search` ships three binaries (#9468), so its release asset
/// fixture must carry all three.
pub(crate) fn fake_tarball_bins(binaries: &[&str], version_line: &str) -> Vec<u8> {
    use flate2::{write::GzEncoder, Compression};
    let script = format!("#!/bin/sh\necho '{version_line}'\n");
    let data = script.as_bytes();
    let enc = GzEncoder::new(Vec::new(), Compression::fast());
    let mut ar = tar::Builder::new(enc);
    for binary in binaries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        ar.append_data(&mut header, binary, data).unwrap();
    }

    let license = b"MIT\n";
    let mut doc = tar::Header::new_gnu();
    doc.set_size(license.len() as u64);
    doc.set_mode(0o644);
    doc.set_cksum();
    ar.append_data(&mut doc, "LICENSE", &license[..]).unwrap();

    ar.into_inner().unwrap().finish().unwrap()
}

/// The lowercase hex SHA-256 of `bytes` — what a `.sha256` sidecar carries.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

/// Write a 0755 shell script at `dir/name` whose body is `body` (#10584).
///
/// Why: the no-downgrade guard reads an installed binary's `--version`, so its
/// tests need a stand-in installed build that prints, or fails, on demand.
#[cfg(unix)]
pub(crate) fn write_fake_binary(
    dir: &std::path::Path,
    name: &str,
    body: &str,
) -> std::path::PathBuf {
    let path = dir.join(name);
    // #10248: no write fd to the stub in this process.
    trusty_common::exec_stub::write_executable(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    path
}

/// Routes for one stable trusty-installer release whose archive holds BOTH
/// `trusty-installer` and `tctl` (#14085).
///
/// Why: the installer's no-downgrade tests must reach a placement in the code
/// they guard against; a release with no archive would fall through to cargo.
/// What: `/releases` lists `version`, `/dl/...` serves its archive and
/// checksum; every placed stub prints `trusty-installer <version>`.
pub(crate) fn installer_release_routes(version: &str) -> Routes {
    use super::{glibc, platform, release};
    let name = "trusty-installer";
    let target = platform::current_target().expect("this test needs a Tier-1 host");
    let suffix = glibc::select_asset_suffix(name, target, glibc::host_glibc_version()).suffix;
    let archive = release::asset_filename(name, version, &suffix);
    let tarball = fake_tarball_bins(&[name, "tctl"], &format!("{name} {version}"));
    let digest = sha256_hex(&tarball);
    let list = format!(r#"[{{"tag_name":"{name}-v{version}","prerelease":false}}]"#);
    let key = format!("/dl/{name}-v{version}/{archive}");
    [
        ("/releases".to_owned(), (200, list.into_bytes())),
        (
            format!("{key}.sha256"),
            (200, format!("{digest}  {archive}\n").into_bytes()),
        ),
        (key, (200, tarball)),
    ]
    .into_iter()
    .collect()
}

/// Every file in `dirs` with its bytes, for a "nothing was written" assertion.
pub(crate) fn dir_snapshot(
    dirs: &[&std::path::Path],
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    dirs.iter()
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

/// A loopback GitHub and crates.io for trusty-installer (#14085).
///
/// Why: install, upgrade and self-update must be driven end to end with no
/// request leaving the host, including with either source unreachable.
/// What: [`InstallerFixture::serve`] publishes `release` with a valid archive
/// and `crates_io` as crates.io's newest version; `None` answers 500.
pub(crate) struct InstallerFixture {
    releases_url: String,
    download_base: String,
    crates_io_api: String,
}

impl InstallerFixture {
    /// Serve the given versions until the test's runtime ends.
    pub(crate) async fn serve(release: Option<&str>, crates_io: Option<&str>) -> Self {
        Self::serve_during(release, crates_io, || ()).await
    }

    /// [`Self::serve`], running `during` when the archive itself is requested,
    /// which is after the installer read its floor.
    pub(crate) async fn serve_during(
        release: Option<&str>,
        crates_io: Option<&str>,
        during: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let unreachable = || (500, b"unreachable".to_vec());
        let mut routes = release.map_or_else(
            || Routes::from([("/releases".to_owned(), unreachable())]),
            installer_release_routes,
        );
        let newest = crates_io.map_or_else(unreachable, |v| {
            let body = format!(r#"{{"crate":{{"max_stable_version":"{v}"}}}}"#);
            (200, body.into_bytes())
        });
        routes.insert("/crates/trusty-installer".to_owned(), newest);
        let on_request = move |path: &str| {
            if path.ends_with(".tar.gz") {
                during();
            }
        };
        let base = serve_fixture_with(routes, on_request).await;
        Self {
            releases_url: format!("{base}/releases"),
            download_base: format!("{base}/dl"),
            crates_io_api: format!("{base}/crates"),
        }
    }

    /// A run of the `running` installer writing to `dir`.
    pub(crate) fn place<'a>(
        &'a self,
        dir: &'a std::path::Path,
        running: &'a str,
    ) -> super::installer_floor::InstallPlace<'a> {
        super::installer_floor::InstallPlace {
            install_dir: dir,
            cargo_bin_dir: dir,
            endpoints: super::release::EndpointSource::Fixed(super::release::Endpoints {
                releases_url: &self.releases_url,
                download_base: &self.download_base,
            }),
            crates_io_api: &self.crates_io_api,
            running,
        }
    }
}

/// Place a stand-in installer build of `version` at each of `names` in `dir`.
#[cfg(unix)]
pub(crate) fn place_installer(dir: &std::path::Path, names: &[&str], version: &str) {
    for name in names {
        write_fake_binary(dir, name, &format!("echo 'trusty-installer {version}'"));
    }
}

/// A `cargo install trusty-installer` that writes both names and sets `ran`.
#[cfg(unix)]
pub(crate) async fn fake_cargo_install(
    dir: &std::path::Path,
    version: &str,
    ran: &std::cell::Cell<bool>,
) -> anyhow::Result<()> {
    ran.set(true);
    place_installer(dir, &["trusty-installer", "tctl"], version);
    Ok(())
}

/// A `cargo install trusty-installer` whose index can only serve `available`.
///
/// Why: #14085 — a mirror or an offline index can lag the crates.io API the
/// guard reads, and cargo resolves a second time.
/// What: with no approved version it places `available`, as an unpinned cargo
/// does; with one, it places that version or fails having written nothing.
#[cfg(unix)]
pub(crate) async fn lagging_cargo_install(
    dir: &std::path::Path,
    approved: Option<String>,
    available: &str,
) -> anyhow::Result<()> {
    if let Some(want) = approved.filter(|want| want != available) {
        anyhow::bail!("could not find `trusty-installer` with version `={want}`");
    }
    place_installer(dir, &["trusty-installer", "tctl"], available);
    Ok(())
}

/// Make placing `name` in `dir` fail while the names before it are replaced.
///
/// Why: #14085 — a half-placed archive needs a failure after the first rename.
/// What: a directory at the staging path `fetch::stage_binary` copies to.
#[cfg(unix)]
pub(crate) fn block_staging(dir: &std::path::Path, name: &str) {
    let staging = format!(".{name}.tmp.{}", std::process::id());
    std::fs::create_dir(dir.join(staging)).unwrap();
}
