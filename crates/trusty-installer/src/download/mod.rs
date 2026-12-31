//! Prebuilt-binary download layer for `trusty-installer` (Phase 2, issue #1760).
//!
//! Why: Building from source (`cargo install`) requires a Rust toolchain and takes
//! minutes; prebuilt binaries install in seconds. This module implements the
//! prebuilt-first install strategy: attempt a prebuilt download on Tier-1 targets,
//! fall back to `cargo install` when the target is unsupported, when no matching
//! release asset exists, or when any download/verify/extract step fails.
//!
//! What: Four focused submodules:
//! - [`platform`] — Tier-1 target detection (`aarch64-apple-darwin`,
//!   `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`).
//! - [`glibc`] — host-glibc probing and glibc-aware ORT asset selection so
//!   low-glibc Linux hosts get the portable AL2023 asset instead of a binary
//!   that fails with `GLIBC_2.39 not found` (issue #1992).
//! - [`release`] — GitHub Releases API queries and asset-URL construction.
//! - [`fetch`] — HTTP download, SHA-256 verification, tar.gz extraction, and
//!   atomic binary placement.
//!
//! The public entry point is [`try_install_prebuilt`]: it orchestrates the full
//! download→verify→extract→place pipeline and returns an `Outcome` that tells the
//! caller which path was taken. The caller (`install.rs` / `upgrade.rs` /
//! `self_update.rs`) falls back to `cargo install` on `Outcome::Fallback`, and
//! ABORTS on `Outcome::ChecksumMismatch` (#5518).
//!
//! Test: Each submodule has its own tests (pure + `#[ignore]`-tagged live tests).
//! The orchestrator's fallback decision logic is tested in `tests` below.

// #12278: a resolved release whose archive for this host was not fetched.
mod archive_unavailable;
// #12262: the typed fault behind a fallback that must not read as "no release".
mod prebuilt_failure;
// #9974: a prebuilt that places the launcher takes cargo's record of it over.
// #13842: crate-visible for `tctl uninstall`'s cargo-metadata read.
pub(crate) mod cargo_record;
// #12470: a CLI that needs its companion binary beside it.
mod companions;
// Tools released outside this workspace (tga, trusty-audit) — ruling 2026-09-28.
pub(crate) mod external;
pub mod fetch;
// #6231: the `--version` probe of a just-written binary, retried on ETXTBSY.
pub(crate) mod fresh_exec;
pub mod glibc;
mod glibc_need;
// #14085: the installer is never replaced by an older build, and its cargo
// fallback installs one approved version.
pub(crate) mod installer_cargo;
pub(crate) mod installer_floor;
// #5491: pinned-version, fail-closed install path for consumers that pin exact
// versions — additive; `try_install_prebuilt` below keeps its latest+fallback
// semantics for its existing callers.
pub mod pinned;
pub mod platform;
pub mod release;
// #10584: `tctl install` refuses to replace a newer installed build.
/// Loopback release-server fixtures shared by this module's suite and
/// `pinned::tests` — one server, not two (#5518).
#[cfg(test)]
pub(crate) mod test_fixture;
pub mod version_guard;

use std::path::PathBuf;

use anyhow::Context;
pub use archive_unavailable::ArchiveUnavailable;
pub use cargo_record::CargoRecordError;
pub(crate) use companions::verify_companions;
pub use prebuilt_failure::{PrebuiltFailure, ReleaseListUnavailable};
// #5777: the `DEFAULT_INSTALL_DIR = "~/.local/bin"` const that lived here was
// deleted with the Phase 3 destination flip — no code read it, and the real
// default is `default_install_dir()` below (the shared canonical cargo bin
// dir, which honours `CARGO_HOME` where a literal string cannot).

/// A downloaded artifact whose bytes do not hash to the checksum the release
/// published beside them.
///
/// Why: This is the one condition the checksum exists to detect, so it must
/// survive to the operator as its own fact rather than collapsing into a
/// fallback reason string (#5518). It carries both digests because "they
/// differ" is not actionable and "published X, got Y" is.
///
/// What: A structured record of the failed comparison, plus a `Display` that IS
/// the operator-facing message every caller prints — one text, so `tctl
/// install`, `tctl upgrade`, and `tctl self-update` cannot drift into saying
/// different things about the same event. It implements `std::error::Error` so
/// a caller that has flattened the outcome into an `anyhow::Error` can still
/// recover the fact by downcast, which is how `install::install_all` keeps a
/// mismatch out of its "no prebuilt for this platform" bucket.
///
/// Test: `tests::mismatch_message_names_both_digests_and_never_offers_a_source_build`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ChecksumMismatch {
    /// The crate whose artifact failed verification.
    pub crate_name: String,
    /// The version the download layer resolved and was fetching.
    pub version: String,
    /// The asset filename whose digest was checked.
    pub archive: String,
    /// The URL the bytes came from.
    pub url: String,
    /// Digest from the published `.sha256` sidecar.
    pub expected: String,
    /// Digest actually computed over the downloaded bytes.
    pub actual: String,
}

impl std::fmt::Display for ChecksumMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            crate_name,
            version,
            archive,
            url,
            expected,
            actual,
        } = self;
        write!(
            f,
            "SECURITY: checksum mismatch for {crate_name} {version} — the downloaded \
             artifact is not the one the release published.\n\
             The release publishes SHA-256 {expected} for {archive}, but the bytes \
             served from {url} hash to {actual}.\n\
             Nothing was installed, and the installer will NOT build from source to \
             work around this: a corrupt or tampered download is not the same as \
             'no prebuilt for this platform', and silently substituting a source \
             build would hide it.\n\
             Retry once in case the download was truncated. If it repeats, treat the \
             release as suspect and report it before installing anything. To proceed \
             deliberately anyway, build it yourself: \
             `cargo install {crate_name} --locked`"
        )
    }
}

impl std::error::Error for ChecksumMismatch {}

/// Outcome of a [`try_install_prebuilt`] call.
///
/// Why: The `install`/`upgrade`/`self-update` handlers need to know whether the
/// prebuilt path succeeded (so they can skip `cargo install`), whether it was
/// merely absent (so they can fall back), or whether it FAILED VERIFICATION (so
/// they can abort). Before #5518 the last two shared one variant, which is why
/// a tampered download surfaced to the user as a slower install rather than a
/// warning.
///
/// What: [`Outcome::Installed`] carries the list of binary paths placed on disk;
/// [`Outcome::Fallback`] carries the human-readable reason for the fallback so
/// the caller can print an informative message before running `cargo install`;
/// [`Outcome::ChecksumMismatch`] is terminal and carries the digests. It is NOT
/// a fallback reason — a caller that routes it into `cargo install` has undone
/// the fix.
///
/// `#[non_exhaustive]` so a later variant stays a non-breaking addition, and so
/// an out-of-crate `match` cannot silently absorb one into a catch-all it wrote
/// before the variant existed.
///
/// Test: `tests::fallback_on_unsupported_target`,
/// `tests::a_mismatch_and_an_absent_prebuilt_are_different_outcomes`.
#[derive(Debug)]
#[non_exhaustive]
pub enum Outcome {
    /// Prebuilt binaries were successfully downloaded, verified, and placed.
    Installed {
        /// Paths to the installed binaries.
        paths: Vec<PathBuf>,
        /// The crate version that was installed.
        version: String,
    },
    /// The prebuilt path was skipped; the caller should fall back to `cargo install`.
    Fallback {
        /// Human-readable reason for the fallback.
        reason: String,
        /// #12262, #12278: `Some` when the release list could not be fetched
        /// or a resolved release's archive was not; `None` when no prebuilt
        /// was looked for or the fetched list holds no matching release.
        failure: Option<PrebuiltFailure>,
    },
    /// The artifact downloaded but failed SHA-256 verification. Terminal —
    /// the caller must abort, never fall back (#5518).
    ChecksumMismatch(ChecksumMismatch),
    /// The binaries were placed, but cargo's install metadata still names a
    /// standalone `trusty-embedderd-py` as the launcher's owner and could not
    /// be taken over. Terminal — the caller reports it as a failure (#9974).
    CargoRecord(CargoRecordError),
    /// The resolved release is older than the installed build, or either
    /// version is unreadable. Terminal: nothing was downloaded (#10584), or a
    /// newer or unreadable installer landed during the download (#14085).
    Refused(version_guard::DowngradeRefusal),
}

/// Attempt to install a prebuilt binary for `crate_name` into `install_dir`.
///
/// Why: Prebuilt-first gives users a fast, toolchain-free install experience on
/// Tier-1 platforms. Cargo fallback ensures correctness on every other platform.
///
/// What: Determines the host target triple; returns [`Outcome::Fallback`] for
/// non-Tier-1 targets. On Tier-1, queries the GitHub Releases API for the latest
/// stable tag, builds the download URL, downloads + verifies + extracts the
/// tarball, and atomically places all binaries into `install_dir`.
///
/// Returns [`Outcome::Fallback`] on a routine failure (network, 404, I/O) so the
/// caller can proceed via `cargo install`, and [`Outcome::ChecksumMismatch`] —
/// which is NOT a fallback — when the artifact downloads but fails verification
/// (#5518).
///
/// Test: `tests::fallback_on_unsupported_target`; end-to-end against a loopback
/// fixture in `tests::a_checksum_mismatch_is_reported_as_a_checksum_mismatch`;
/// the live path by the `#[ignore]`-tagged integration test.
pub async fn try_install_prebuilt(crate_name: &str, install_dir: &std::path::Path) -> Outcome {
    try_install_prebuilt_with_floor(crate_name, install_dir, None).await
}

/// [`try_install_prebuilt`], refusing any release not newer than `floor`.
///
/// Why (#8642): `tctl upgrade` read "10.0.0 available" from crates.io, the
/// prebuilt path found only 8.0.0, placed it over 8.0.0, and reported an
/// upgrade. An upgrade must never place a release that does not advance the
/// installed version. The floor is the INSTALLED version, not crates.io's
/// latest: prebuilt uploads lag publishes (#6164), so a release newer than
/// installed but older than latest is still a real upgrade.
///
/// What: resolves the crate's own release repo ([`release::release_repo_for`])
/// and, when `floor` is `Some` and the newest release is not strictly newer,
/// returns [`Outcome::Fallback`] naming both versions before any download.
/// `None` is [`try_install_prebuilt`].
///
/// Test: `mod_tests::a_release_not_newer_than_the_floor_falls_back_before_download`,
/// `mod_tests::floor_reason_names_both_versions`.
pub async fn try_install_prebuilt_with_floor(
    crate_name: &str,
    install_dir: &std::path::Path,
    floor: Option<&str>,
) -> Outcome {
    try_install_prebuilt_at(
        &http_client(),
        // #8642: each crate's own release repo, not one hardcoded repo.
        &pinned::Endpoints::for_crate(crate_name),
        crate_name,
        install_dir,
        floor,
    )
    .await
}

/// Why a resolved release must not be installed over `floor`, if it must not.
///
/// Why (#8642): the pure half of the floor check, so the decision is testable
/// without a server.
/// What: `Some(reason)` when both parse as semver and `resolved <= floor`;
/// `None` otherwise. An unparseable floor proves nothing, so it does not block;
/// the caller's post-install version check still catches a non-advance.
/// Test: `mod_tests::floor_reason_names_both_versions`.
fn floor_fallback_reason(crate_name: &str, resolved: &str, floor: Option<&str>) -> Option<String> {
    let floor = floor?;
    let (Ok(have), Ok(got)) = (
        semver::Version::parse(floor),
        semver::Version::parse(resolved),
    ) else {
        return None;
    };
    (got <= have).then(|| {
        format!(
            "newest {crate_name} prebuilt release is {resolved}, not newer than installed \
             {floor}; falling back to cargo install"
        )
    })
}

/// [`try_install_prebuilt`], against caller-supplied endpoints and client.
///
/// Why: The seam that lets the checksum-mismatch outcome be proved offline
/// against a loopback fixture — the same injection `pinned::install_pinned_set_at`
/// and `release::resolve_latest_tag_from_url` already established. Without it,
/// the only way to reach the verify step is a live GitHub download, which is why
/// the #5518 defect survived: the arm that conflated a mismatch with an absent
/// asset was never executed by a test.
///
/// What: The real implementation; [`try_install_prebuilt`] is this with the
/// production endpoints and client.
///
/// Test: `tests::a_checksum_mismatch_is_reported_as_a_checksum_mismatch`,
/// `tests::a_missing_asset_still_falls_back`.
pub(crate) async fn try_install_prebuilt_at(
    client: &reqwest::Client,
    endpoints: &pinned::Endpoints<'_>,
    crate_name: &str,
    install_dir: &std::path::Path,
    floor: Option<&str>,
) -> Outcome {
    try_install_prebuilt_guarded_at(client, endpoints, crate_name, install_dir, floor, None).await
}

/// [`try_install_prebuilt`], refusing a release older than `installed`.
///
/// Why (#10584): `tctl install` must never replace a newer dev build with an
/// older `latest`.
/// What: `endpoints` (#14016: injected so a test drives `install_one_in`);
/// `installed` is the build already at the destination (`None` when nothing
/// is installed).
/// Test: `mod_tests::a_release_older_than_the_installed_build_is_refused_before_download`.
pub(crate) async fn try_install_prebuilt_no_downgrade(
    endpoints: &pinned::Endpoints<'_>,
    crate_name: &str,
    install_dir: &std::path::Path,
    installed: Option<&version_guard::InstalledBuild>,
) -> Outcome {
    try_install_prebuilt_guarded_at(
        &http_client(),
        endpoints,
        crate_name,
        install_dir,
        None,
        installed,
    )
    .await
}

/// The prebuilt pipeline behind every entry point above.
///
/// What: resolve, apply the `floor` (#8642) and `installed` (#10584) guards,
/// then download, verify and place.
/// Test: `mod_tests::a_release_older_than_the_installed_build_is_refused_before_download`.
pub(crate) async fn try_install_prebuilt_guarded_at(
    client: &reqwest::Client,
    endpoints: &pinned::Endpoints<'_>,
    crate_name: &str,
    install_dir: &std::path::Path,
    floor: Option<&str>,
    installed: Option<&version_guard::InstalledBuild>,
) -> Outcome {
    // Step 1: Check Tier-1 target.
    let target = match platform::current_target() {
        Some(t) => t,
        None => {
            let os = std::env::consts::OS;
            let arch = std::env::consts::ARCH;
            return Outcome::Fallback {
                reason: format!(
                    "prebuilt binaries are not available for {arch}-{os}; \
                     building from source with cargo install"
                ),
                failure: None,
            };
        }
    };

    // Step 2: Resolve the latest release tag. #12262: an unfetchable release
    // list is a typed fault, never "no release published".
    let releases = match release::fetch_release_list(client, endpoints.releases_url).await {
        Ok(r) => r,
        Err(e) => {
            return Outcome::Fallback {
                reason: format!(
                    "could not fetch the {crate_name} release list: {e:#}; \
                     falling back to cargo install"
                ),
                failure: Some(PrebuiltFailure::ReleaseList(ReleaseListUnavailable {
                    crate_name: crate_name.to_owned(),
                    url: endpoints.releases_url.to_owned(),
                    cause: format!("{e:#}"),
                })),
            };
        }
    };
    let resolved = match release::select_highest_semver(&releases, crate_name) {
        Ok(r) => r,
        Err(e) => {
            return Outcome::Fallback {
                reason: format!(
                    "could not resolve latest {crate_name} release: {e}; \
                     falling back to cargo install"
                ),
                failure: None,
            };
        }
    };

    // #8642: refuse a release that would not advance the installed version,
    // before a single byte is downloaded or placed.
    if let Some(reason) = floor_fallback_reason(crate_name, &resolved.version, floor) {
        tracing::info!(crate_name, version = %resolved.version, ?floor, "prebuilt not newer");
        return Outcome::Fallback {
            reason,
            failure: None,
        };
    }
    // #10584: never place a release older than the installed build.
    if let Some(build) = installed {
        if let Err(refusal) =
            version_guard::check_no_downgrade(crate_name, build, &resolved.version)
        {
            return Outcome::Refused(refusal);
        }
    }

    // Step 3: Pick the glibc-aware asset suffix. On a low-glibc Linux host the
    // native ORT asset would crash with `GLIBC_2.39 not found`, so an ORT crate
    // is routed to the portable AL2023 load-dynamic asset for its architecture
    // instead — `x86_64-linux-al2023` (issue #1992) or, since the #2533
    // follow-up to PR #4822, `aarch64-linux-al2023`. Non-ORT crates and adequate
    // hosts keep the native target suffix.
    let choice = glibc::select_asset_suffix(crate_name, target, glibc::host_glibc_version());
    let suffix = choice.suffix.as_str();

    // Step 4: Build URLs from the chosen suffix.
    let archive_name = release::asset_filename(crate_name, &resolved.version, suffix);
    let tarball_url = release::asset_url_at_base(
        endpoints.download_base,
        &resolved.tag,
        crate_name,
        &resolved.version,
        suffix,
    );
    let sha_url = format!("{tarball_url}.sha256");

    // Step 5: Download into a temp dir, verify, extract, place — atomically.
    let result = install_from_urls(
        client,
        crate_name,
        &resolved.version,
        &archive_name,
        &tarball_url,
        &sha_url,
        install_dir,
    )
    .await;

    let outcome = classify(
        crate_name,
        &resolved.version,
        &archive_name,
        &tarball_url,
        result,
    );
    // #9974: placing the launcher also takes cargo's record of it over, or the
    // install fails naming the metadata file.
    let outcome = match outcome {
        Outcome::Installed { paths, version } => {
            match cargo_record::take_over_launcher(crate_name, &version, install_dir, &paths) {
                Ok(()) => Outcome::Installed { paths, version },
                Err(e) => Outcome::CargoRecord(e),
            }
        }
        other => other,
    };

    // A load-dynamic asset dlopen()s libonnxruntime.so at startup and will not
    // run until ORT_DYLIB_PATH is set — surface the setup steps rather than
    // leaving a binary that silently fails to start.
    if matches!(outcome, Outcome::Installed { .. }) && choice.load_dynamic {
        tracing::warn!(
            crate_name,
            asset = suffix,
            "{}",
            glibc::ort_dylib_instructions(target)
        );
    }
    outcome
}

/// Turn a finished download attempt into the outcome its caller acts on.
///
/// Why: This is where the abort-vs-fall-back decision is made, so it is a pure
/// function of the attempt's result rather than three lines buried in an async
/// orchestrator that only a live network call can reach. #5518 is exactly a
/// defect in this mapping, and a defect in a mapping wants a test on the
/// mapping.
///
/// What: `Ok` → [`Outcome::Installed`]. A [`fetch::DownloadError::ChecksumMismatch`]
/// → [`Outcome::ChecksumMismatch`], logged at ERROR because it is a security
/// event and `info` is below the installer's default filter. #14085: a
/// [`version_guard::DowngradeRefusal`] → [`Outcome::Refused`]. Every other error
/// → [`Outcome::Fallback`], logged at INFO because a 404 on an unbuilt platform
/// is routine.
///
/// Test: `tests::a_mismatch_and_an_absent_prebuilt_are_different_outcomes`.
fn classify(
    crate_name: &str,
    version: &str,
    archive_name: &str,
    tarball_url: &str,
    result: Result<Vec<PathBuf>, fetch::DownloadError>,
) -> Outcome {
    match result {
        Ok(paths) => Outcome::Installed {
            paths,
            version: version.to_owned(),
        },
        // #5518: the checksum's whole purpose is to detect this, so it must not
        // be flattened into a fallback reason the caller prints as "prebuilt
        // unavailable".
        Err(fetch::DownloadError::ChecksumMismatch {
            archive,
            expected,
            actual,
        }) => {
            let mismatch = ChecksumMismatch {
                crate_name: crate_name.to_owned(),
                version: version.to_owned(),
                archive,
                url: tarball_url.to_owned(),
                expected,
                actual,
            };
            tracing::error!(
                crate_name,
                version,
                expected = %mismatch.expected,
                actual = %mismatch.actual,
                url = tarball_url,
                "prebuilt artifact failed SHA-256 verification; refusing to install"
            );
            Outcome::ChecksumMismatch(mismatch)
        }
        Err(fetch::DownloadError::Other(e)) => {
            // #14085: a refusal to replace the installer is terminal, no fallback.
            let e = match e.downcast::<version_guard::DowngradeRefusal>() {
                Ok(refusal) => return Outcome::Refused(refusal),
                Err(e) => e,
            };
            tracing::info!(crate_name, version, archive_name, error = %e, "prebuilt unavailable");
            Outcome::Fallback {
                reason: format!(
                    "prebuilt archive {archive_name} download failed ({e}); \
                     falling back to cargo install"
                ),
                // #12278: the release resolved, so this names a real file.
                failure: Some(PrebuiltFailure::Archive(ArchiveUnavailable {
                    crate_name: crate_name.to_owned(),
                    version: version.to_owned(),
                    archive: archive_name.to_owned(),
                    url: tarball_url.to_owned(),
                    cause: e.to_string(),
                })),
            }
        }
    }
}

/// Build the client every download in this crate runs over.
///
/// Why: A single client reuses the underlying connection pool across the two
/// downloads (`.sha256` and the tarball) within one install operation. It is
/// PUBLIC because [`pinned::install_pinned_set`] takes a `&reqwest::Client` and
/// its out-of-crate caller (`trusty-audit`, #5495) must not answer "how is this
/// workspace's download client built?" for a second time — CLAUDE.md's
/// common-entry-point rule puts that answer here, in the crate that owns
/// downloading, and a consumer that calls this needs no `reqwest` dependency of
/// its own.
///
/// Note this is NOT `commands::ensure::daemon::build_client`, which is a
/// short-timeout client for daemon health probes. Downloads and health probes
/// want different timeouts, so they are deliberately two clients.
///
/// What: Returns a default `reqwest::Client` with `rustls-tls` (the workspace
/// reqwest is configured with `rustls-tls`).
///
/// Test: Exercised by every `pinned::tests` case, which passes a client built
/// this way to the fixture server.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::new()
}

/// Inner impl: download, verify, extract, and place into `install_dir`.
///
/// Why: Extracted from `try_install_prebuilt` so errors propagate cleanly with
/// `?` and the outcome wrapping is done once, in [`classify`].
///
/// What: Creates a system temp dir scoped to this call (auto-cleaned on drop),
/// calls `fetch::download_and_verify`, then `fetch::extract_binaries`, then
/// `fetch::place_binaries`. #5518: returns `fetch::DownloadError` rather than a
/// bare `anyhow::Error`, so the checksum verdict survives this hop — a
/// `.context()` wrap here is what used to erase it. #14085: the installer goes
/// through [`installer_floor::place_archive`] instead of `place_binaries`.
///
/// Test: `tests::a_checksum_mismatch_is_reported_as_a_checksum_mismatch` drives
/// it through the orchestrator against a fixture server; the live path is
/// exercised by the `#[ignore]`-tagged integration test.
async fn install_from_urls(
    client: &reqwest::Client,
    crate_name: &str,
    version: &str,
    archive_name: &str,
    tarball_url: &str,
    sha_url: &str,
    install_dir: &std::path::Path,
) -> Result<Vec<PathBuf>, fetch::DownloadError> {
    // Create a temp dir; it is cleaned up on drop even on error.
    let tmp = tempfile::tempdir().context("creating temp directory for prebuilt download")?;
    let tmp_path = tmp.path();

    // Download and verify integrity. No `.context()` — it would re-wrap the
    // typed mismatch into an opaque `Other` and undo #5518.
    let tarball =
        fetch::download_and_verify(client, tarball_url, sha_url, archive_name, tmp_path).await?;

    // Extract all regular files from the archive (into the temp dir only).
    let extract_dir = tmp_path.join("extracted");
    std::fs::create_dir_all(&extract_dir).context("creating extraction directory")?;
    let extracted = fetch::extract_binaries(&tarball, &extract_dir)
        .context("extracting binaries from tarball")?;

    // #5777: place ONLY the crate's expected binaries. Release tarballs also
    // ship `LICENSE`/`README.md` (mode 0755), which used to be installed into
    // the bin dir as if they were binaries.
    let binary_names = expected_binaries_among(crate_name, &extract_dir, &extracted);

    if binary_names.is_empty() {
        return Err(anyhow::anyhow!(
            "tarball contained none of {crate_name}'s expected binaries \
             (found: {extracted:?})"
        )
        .into());
    }

    // #12470: a crate that cannot work without every table binary refuses a
    // partial archive instead of placing what it has.
    let missing = companions::missing_required_binaries(crate_name, &binary_names);
    if !missing.is_empty() {
        return Err(anyhow::anyhow!(
            "{archive_name} lacks {missing:?}, which {crate_name} needs beside \
             its CLI; refusing a partial install"
        )
        .into());
    }

    // #13712: refuse a binary this host's glibc cannot run, before it is placed
    // and before the health gate; the caller falls back to a source build.
    let host_glibc = glibc::host_glibc_version();
    for name in &binary_names {
        glibc_need::check_binary(crate_name, &extract_dir.join(name), host_glibc)
            .map_err(anyhow::Error::from)?;
    }

    // #14085: the installer reads its destination again before each rename.
    if crate_name == installer_floor::INSTALLER {
        let placed =
            installer_floor::place_archive(&extract_dir, install_dir, &binary_names, version);
        return Ok(placed.await?);
    }

    // Atomically place into the install directory.
    let placed = fetch::place_binaries(&extract_dir, install_dir, &binary_names)
        .context("placing binaries into install directory")?;

    Ok(placed)
}

/// Narrow an extracted archive's file list to `crate_name`'s expected binaries.
///
/// Why (#5777): `fetch::extract_binaries` returns every regular file in the
/// tarball, and release tarballs ship `LICENSE`/`README.md` at mode 0755 — an
/// execute-bit filter cannot tell them from binaries, which is how they ended
/// up in bin dirs on real installs. An expected-name allowlist can.
/// What: keeps, in extraction order, the names that appear in the shared
/// [`trusty_common::bin_resolve::installed_binaries`] set for `crate_name`.
/// A dropped file that carries the execute bit (checked against its copy in
/// `extract_dir`) and is not an obvious documentation file is named in a
/// `tracing::warn!` before being skipped — table drift used to produce a
/// half-install with no trace at all (#5778 review).
/// Test: `tests::expected_binaries_among_drops_documentation_files`,
/// `tests::expected_binaries_among_keeps_multi_binary_sets`,
/// `tests::drop_warn_fires_only_for_unexpected_executables`.
fn expected_binaries_among(
    crate_name: &str,
    extract_dir: &std::path::Path,
    extracted: &[String],
) -> Vec<String> {
    let expected = trusty_common::bin_resolve::installed_binaries(crate_name);
    let mut kept: Vec<String> = Vec::new();
    for name in extracted {
        if expected.iter().any(|e| e == name) {
            kept.push(name.clone());
        } else {
            warn_dropped_executable(crate_name, name, &extract_dir.join(name));
        }
    }
    warn_unshipped_binaries(crate_name, &expected, &kept);
    kept
}

/// Warn about a binary the shared table promises but the tarball did not ship.
///
/// Why (#5805): the mirror of [`warn_dropped_executable`], and the half that
/// had no check at all. `--dry-run` now advertises every name from the shared
/// table — `trusty-installer` AND `tctl` — so an operator is told two files
/// will be replaced. If the tarball ships only one, `place_binaries` places one
/// and nothing anywhere says so: the preview over-promised and the install
/// under-delivered, silently.
///
/// Not an error: a release that legitimately drops an alias on some platform
/// would then fail the whole install rather than place what it has, and the
/// binary the operator asked for is the one that IS there. The mismatch is a
/// release-tooling defect, so it is reported where a release-tooling defect can
/// be seen, at the same level as its mirror.
///
/// Test: `tests::unshipped_expected_binary_is_reported`.
fn warn_unshipped_binaries(crate_name: &str, expected: &[String], kept: &[String]) -> Vec<String> {
    let missing: Vec<String> = expected
        .iter()
        .filter(|e| !kept.iter().any(|k| k == *e))
        .cloned()
        .collect();
    if !missing.is_empty() {
        tracing::warn!(
            crate_name,
            missing = ?missing,
            "the shared installed_binaries table lists binaries this tarball did \
             not ship; they will NOT be placed even though the install preview \
             named them (#5805)"
        );
    }
    missing
}

/// Warn about a dropped tarball entry that looks like a real binary.
///
/// Why (#5778): a silently-dropped executable is a half-install in the
/// making — the fix is a CRATE_BINARIES row, and nobody can add one for a
/// file they never heard about. Split from [`expected_binaries_among`], with
/// the fired/not-fired decision returned, so tests can assert it against
/// real on-disk files — the prior fixtures created no files, so
/// `has_exec_bit` always saw a metadata `Err` and the warn arm was dead in
/// every test run (#5778 verifier round).
/// What: fires (and returns `true`) only for a non-documentation name whose
/// extracted copy carries the execute bit; returns `false` otherwise.
/// Test: `tests::drop_warn_fires_only_for_unexpected_executables`.
fn warn_dropped_executable(crate_name: &str, name: &str, path: &std::path::Path) -> bool {
    if is_documentation_file(name) || !has_exec_bit(path) {
        return false;
    }
    tracing::warn!(
        crate_name,
        file = %name,
        "tarball shipped an executable not in the shared \
         installed_binaries table; NOT installing it — if this is a \
         real binary, add it to trusty-common's CRATE_BINARIES (#5778)"
    );
    true
}

/// Whether `name` is an obvious documentation file release tarballs ship.
///
/// Why (#5778): the allowlist drop-warn above must stay silent for the
/// `LICENSE`/`README.md`/`CHANGELOG.md` files every release tarball carries
/// at mode 0755 — those are the expected, boring drops.
/// What: case-insensitive prefix match on LICENSE / README / CHANGELOG.
/// Test: `tests::documentation_files_are_recognised`.
fn is_documentation_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["LICENSE", "README", "CHANGELOG"]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// Whether the file at `path` looks runnable — execute bit on Unix, plain
/// existence elsewhere (no portable execute concept).
///
/// Why (#5778): the drop-warn should fire only for files that LOOK like
/// binaries; a plain data file the table ignores is not a half-install risk.
/// What: on Unix, any `0o111` bit in the file's mode; a missing or unreadable
/// file is `false` (nothing to install, nothing to warn about).
/// Test: `tests::drop_warn_fires_only_for_unexpected_executables` (real
/// on-disk fixtures with and without the execute bit); also exercised via
/// the `tests::expected_binaries_among_*` fixtures.
fn has_exec_bit(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Resolve the default install directory — the canonical cargo bin dir
/// (`$CARGO_HOME/bin`, falling back to `~/.cargo/bin`), or `None` if neither
/// `CARGO_HOME` nor the home directory can be determined.
///
/// Why (#5777, Phase 3 of #4964): prebuilt downloads used to land in
/// `~/.local/bin` while `cargo install` wrote `$CARGO_HOME/bin`, so PATH
/// order decided which copy ran — the stale-daemon mechanism behind #2386.
/// Every write path this project controls now converges on the one directory
/// a hand-typed `cargo install` also writes to.
///
/// What: delegates to the shared
/// [`trusty_common::bin_resolve::canonical_bin_dir`] — pure path arithmetic,
/// never spawns `cargo`, so a machine with no Rust toolchain still resolves
/// it. `install.sh` applies the same `${CARGO_HOME:-$HOME/.cargo}/bin` rule.
///
/// Test: `tests::default_install_dir_resolves` asserts the returned path is
/// the canonical cargo bin dir;
/// `tests::install_dir_is_some_whenever_cargo_home_is_set` pins that this is
/// `Some` whenever `CARGO_HOME` is set, even with an unresolvable home.
pub fn default_install_dir() -> Option<PathBuf> {
    trusty_common::bin_resolve::canonical_bin_dir()
}

/// The install destination, with the last-resort fallback applied.
///
/// Why (#5805): three call sites wrote
/// `default_install_dir().unwrap_or_else(|| "/usr/local/bin".into())` by hand —
/// `install_all`, `install_one`, and now the `--dry-run` preview. A preview
/// that names a different directory than the install writes to is worse than
/// no preview, and three copies of one expression is how that drift starts.
///
/// What: [`default_install_dir`], falling back to `/usr/local/bin` only when
/// neither `CARGO_HOME` nor the home directory resolves — an invariant pinned
/// by `tests::install_dir_is_some_whenever_cargo_home_is_set`.
///
/// Test: `tests::install_dir_or_fallback_matches_default_when_resolvable`.
pub fn install_dir_or_fallback() -> PathBuf {
    default_install_dir().unwrap_or_else(|| PathBuf::from("/usr/local/bin"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: On a non-Tier-1 target the orchestrator must immediately return
    /// `Fallback` without any network activity.
    /// What: The test runner may or may not be on a Tier-1 target; we synthesise
    /// the fallback decision by calling `platform::is_tier1_target` directly —
    /// the function under test is `platform::current_target()` returning `None`
    /// when not Tier-1, which `try_install_prebuilt` converts to `Fallback`.
    /// Test: This is the test.
    #[test]
    fn fallback_on_unsupported_target() {
        // A non-Tier-1 triple must never reach the network.
        assert!(!platform::is_tier1_target("x86_64-apple-darwin"));
        assert!(!platform::is_tier1_target("aarch64-unknown-linux-musl"));
        assert!(!platform::is_tier1_target("wasm32-unknown-unknown"));
    }

    /// Why (#5777, Phase 3 of #4964): the default install dir IS the canonical
    /// cargo bin dir — a `~/.local/bin` default is the two-directory split this
    /// change closes, so this test FAILS against the pre-flip resolver.
    /// What: asserts `default_install_dir()` equals the shared
    /// `canonical_bin_dir()` and never ends in `.local/bin`.
    /// Test: This is the test.
    #[test]
    fn default_install_dir_resolves() {
        assert_eq!(
            default_install_dir(),
            trusty_common::bin_resolve::canonical_bin_dir(),
            "default install dir must be the shared canonical cargo bin dir (#5777)"
        );
        if let Some(p) = default_install_dir() {
            assert!(
                !p.ends_with(std::path::Path::new(".local").join("bin")),
                "~/.local/bin is no longer a write destination (#5777): {}",
                p.display()
            );
        }
    }

    /// Why (#5805): `install_all`, `install_one`, and the `--dry-run` preview
    /// all need the destination, and three hand-written copies of
    /// `default_install_dir().unwrap_or_else(…)` is how a preview starts
    /// naming a directory the install does not write to.
    /// What: asserts the helper equals [`default_install_dir`] whenever that
    /// resolves, and only substitutes `/usr/local/bin` when it does not.
    /// Test: This is the test.
    #[test]
    fn install_dir_or_fallback_matches_default_when_resolvable() {
        match default_install_dir() {
            Some(p) => assert_eq!(install_dir_or_fallback(), p),
            None => assert_eq!(
                install_dir_or_fallback(),
                PathBuf::from("/usr/local/bin"),
                "the fallback is reachable only with no CARGO_HOME and no home"
            ),
        }
    }

    /// Why (#5777): mode-0755 `LICENSE`/`README.md` in release tarballs were
    /// installed into bin dirs as if they were binaries — an exec-bit filter
    /// cannot exclude them, only an expected-name allowlist can. This test
    /// FAILS against the pre-#5777 place-everything behaviour (which this
    /// helper now gates).
    /// What: extends the crate's OWN expected set — taken live from the
    /// shared `installed_binaries` table, so a future table edit cannot
    /// silently change what this test asserts (#5778 review) — with the two
    /// doc files, all created on disk at mode 0755 so `has_exec_bit` reads
    /// real metadata (#5778 verifier round — the prior fixture created no
    /// files), and asserts exactly the doc files are dropped.
    #[test]
    fn expected_binaries_among_drops_documentation_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bins = trusty_common::bin_resolve::installed_binaries("trusty-search");
        let mut extracted = bins.clone();
        extracted.push("LICENSE".to_owned());
        extracted.push("README.md".to_owned());
        for name in &extracted {
            write_mode(dir.path(), name, 0o755);
        }
        assert_eq!(
            expected_binaries_among("trusty-search", dir.path(), &extracted),
            bins,
            "LICENSE/README must be dropped; the crate's own binary set survives (#5777)"
        );
    }

    /// Why: the allowlist must not regress alias/multi-binary crates — the
    /// exact failure mode the shared `installed_binaries` table exists to
    /// prevent.
    /// What: `trusty-installer`'s tarball keeps both `trusty-installer` and
    /// the `tctl` alias; an unknown crate falls back to its own name. All
    /// fixture files exist on disk at mode 0755 (#5778 verifier round).
    #[test]
    fn expected_binaries_among_keeps_multi_binary_sets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let extracted = vec![
            "trusty-installer".to_owned(),
            "tctl".to_owned(),
            "LICENSE".to_owned(),
        ];
        for name in extracted
            .iter()
            .map(String::as_str)
            .chain(["tga", "README.md"])
        {
            write_mode(dir.path(), name, 0o755);
        }
        assert_eq!(
            expected_binaries_among("trusty-installer", dir.path(), &extracted),
            vec!["trusty-installer".to_owned(), "tctl".to_owned()]
        );
        assert_eq!(
            expected_binaries_among(
                "tga",
                dir.path(),
                &["tga".to_owned(), "README.md".to_owned()]
            ),
            vec!["tga".to_owned()]
        );
    }

    /// Why (#5805): `--dry-run` advertises every name from the shared table, so
    /// a tarball shipping only some of them means the preview over-promised and
    /// the install under-delivered with nothing said. `place_binaries` cannot
    /// see it — its input is already the intersection — so the check belongs
    /// here, where both lists exist.
    /// What: a tarball with `trusty-installer` but no `tctl` keeps the one it
    /// shipped and reports `tctl` as unshipped; a complete tarball reports
    /// nothing.
    /// Test: This is the test.
    #[test]
    fn unshipped_expected_binary_is_reported() {
        let expected = trusty_common::bin_resolve::installed_binaries("trusty-installer");
        assert!(
            expected.contains(&"tctl".to_owned()),
            "the fixture depends on the table listing both binaries: {expected:?}"
        );

        let kept = vec!["trusty-installer".to_owned()];
        assert_eq!(
            warn_unshipped_binaries("trusty-installer", &expected, &kept),
            vec!["tctl".to_owned()]
        );
        assert!(warn_unshipped_binaries("trusty-installer", &expected, &expected).is_empty());
    }

    /// Write `dir/<name>` with `mode` so `has_exec_bit` sees real metadata.
    fn write_mode(dir: &std::path::Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, name).expect("write fixture");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
        #[cfg(not(unix))]
        let _ = mode;
        path
    }

    /// Why (#5778 verifier round): the drop-warn tests used to pass a
    /// directory with no files in it, so `has_exec_bit` always returned
    /// `false` and the warn arm never ran — they would have passed with the
    /// exec-bit check replaced by `|| false`. This test creates real files
    /// and asserts the warn decision fires exactly for an exec-bit
    /// executable outside the expected set.
    /// What: a mode-0755 `rogue-tool` fires the warn; a mode-0755 `LICENSE`
    /// (doc file) and a mode-0644 data file do not; and the full allowlist
    /// drops the rogue from the kept set while warning about it.
    #[cfg(unix)]
    #[test]
    fn drop_warn_fires_only_for_unexpected_executables() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rogue = write_mode(dir.path(), "rogue-tool", 0o755);
        let license = write_mode(dir.path(), "LICENSE", 0o755);
        let data = write_mode(dir.path(), "notes.txt", 0o644);

        assert!(
            warn_dropped_executable("trusty-search", "rogue-tool", &rogue),
            "an exec-bit executable outside the expected set must be warned about (#5778)"
        );
        assert!(
            !warn_dropped_executable("trusty-search", "LICENSE", &license),
            "mode-0755 doc files are the expected, boring drops"
        );
        assert!(
            !warn_dropped_executable("trusty-search", "notes.txt", &data),
            "a plain data file is not a half-install risk"
        );

        // Through the full allowlist: the rogue is dropped, never kept.
        write_mode(dir.path(), "trusty-search", 0o755);
        assert_eq!(
            expected_binaries_among(
                "trusty-search",
                dir.path(),
                &["trusty-search".to_owned(), "rogue-tool".to_owned()]
            ),
            vec!["trusty-search".to_owned()]
        );
    }

    /// Why (#5777, twice-raised trusty-review finding on `install.rs`):
    /// dropping the `.or_else(canonical_bin_dir)` leg at the install-dir
    /// selector cannot make a `CARGO_HOME` machine fall through to
    /// `/usr/local/bin`, because `default_install_dir()` is `Some` whenever
    /// `CARGO_HOME` is set and non-empty — regardless of home resolvability.
    /// This pins that invariant so the finding stays refuted.
    /// What: drives the pure resolver behind `default_install_dir()` with
    /// `CARGO_HOME` set and NO resolvable home and asserts `Some`
    /// (`default_install_dir_resolves` above pins the delegation); when the
    /// live environment has `CARGO_HOME` set, also asserts the real
    /// `default_install_dir()` agrees. No env mutation — the resolver is
    /// parameterised precisely so tests stay safe under the parallel harness.
    #[test]
    fn install_dir_is_some_whenever_cargo_home_is_set() {
        assert_eq!(
            trusty_common::bin_resolve::canonical_bin_dir_from(None, Some("/opt/cargo")),
            Some(PathBuf::from("/opt/cargo").join("bin")),
            "CARGO_HOME set with an unresolvable home must still resolve (#5777)"
        );
        if std::env::var("CARGO_HOME").is_ok_and(|v| !v.is_empty()) {
            assert!(
                default_install_dir().is_some(),
                "default_install_dir() must be Some while CARGO_HOME is set (#5777)"
            );
        }
    }

    /// Why (#5778): the allowlist drop-warn must stay silent for the doc
    /// files every tarball ships and remain armed for anything binary-shaped.
    /// What: LICENSE/README/CHANGELOG variants are recognised in any case and
    /// with suffixes; binary-like names are not.
    #[test]
    fn documentation_files_are_recognised() {
        for doc in [
            "LICENSE",
            "LICENSE-MIT",
            "README.md",
            "readme.txt",
            "CHANGELOG.md",
        ] {
            assert!(is_documentation_file(doc), "{doc} is a doc file");
        }
        for bin in ["trusty-search", "tctl", "libonnxruntime.so"] {
            assert!(!is_documentation_file(bin), "{bin} is not a doc file");
        }
    }

    /// Why: An `Installed` outcome must expose the version string and non-empty
    /// paths list; a `Fallback` outcome must expose a non-empty reason.
    /// What: Constructs each variant; asserts the fields are accessible.
    /// Test: This is the test.
    #[test]
    fn outcome_variants_accessible() {
        let inst = Outcome::Installed {
            paths: vec![PathBuf::from("/usr/local/bin/trusty-search")],
            version: "0.25.0".to_owned(),
        };
        match inst {
            Outcome::Installed { paths, version } => {
                assert!(!paths.is_empty());
                assert_eq!(version, "0.25.0");
            }
            other => panic!("expected Installed, got {other:?}"),
        }

        let fb = Outcome::Fallback {
            reason: "no asset".to_owned(),
            failure: None,
        };
        match fb {
            Outcome::Fallback { reason, .. } => assert!(!reason.is_empty()),
            other => panic!("expected Fallback, got {other:?}"),
        }
    }

    /// Why: Live integration proof that the full prebuilt path works end-to-end
    /// on a Tier-1 target. Gated behind `#[ignore]` to keep CI offline-deterministic.
    /// What: Calls `try_install_prebuilt` for `trusty-installer` into a temp dir;
    /// asserts `Outcome::Installed` (on a Tier-1 host) or `Outcome::Fallback` (on
    /// a non-Tier-1 host).
    /// Test: `cargo test -p trusty-installer -- --include-ignored try_install_prebuilt_live`.
    #[tokio::test]
    #[ignore = "performs a live GitHub download; run with --include-ignored"]
    async fn try_install_prebuilt_live() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = try_install_prebuilt("trusty-installer", dir.path()).await;
        match outcome {
            Outcome::Installed { paths, version } => {
                assert!(!paths.is_empty());
                assert!(!version.is_empty());
            }
            Outcome::Fallback { reason, .. } => {
                // Acceptable on non-Tier-1 hosts (e.g. Intel Mac CI).
                eprintln!("fallback (expected on non-Tier-1): {reason}");
            }
            Outcome::ChecksumMismatch(m) => {
                panic!("a real GitHub release must verify against its own checksum: {m}")
            }
            Outcome::CargoRecord(e) => panic!("a temp dir holds no cargo metadata: {e}"),
            Outcome::Refused(e) => panic!("no guard is passed on this path: {e}"),
        }
    }
}

// The #5518 checksum-mismatch suite lives in its own file: it carries a
// loopback fixture server and would push this module past the 500-SLOC
// production cap (only the bare `#[cfg(test)] mod x { … }` shape is excluded,
// per #5153). `mod_tests.rs` is classified test-file by basename.
#[cfg(test)]
mod mod_tests;

// #9974: the prebuilt path's cargo-record takeover, end to end.
#[cfg(test)]
mod cargo_record_tests;

// #12262, #12278: the trusty-summarizer archive path, incl. the clean-HOME check.
#[cfg(test)]
pub(crate) mod summarizer_release_tests;

// #13675: release.yml's trusty-browser block against the installer.
#[cfg(test)]
mod browser_release_tests;
