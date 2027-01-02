//! Per-member install for `tctl install`: place one stable-set member,
//! prebuilt-first with a `cargo install` fallback, and health-gate it.
//!
//! Why: moved out of `install.rs` unchanged to keep it under the SLOC cap;
//! `install.rs` drives the run, this module installs one member.
//! What: [`install_one`] and its pure path/error helpers
//! ([`select_prebuilt_bin_path`], [`cargo_fallback_bin_path`],
//! [`existed_before_at_both`], [`fallback_error`], [`is_integrity_failure`]),
//! plus [`binary_size`] for the component row.
//! Test: `install_tests.rs` (`select_prebuilt_bin_path_*`,
//! `is_integrity_failure_*`, `binary_size_*`).

use std::path::{Path, PathBuf};

use crate::commands::stable_set::StableMember;
use crate::download::installer_cargo;
use crate::download::installer_floor::{InstallPlace, InstallerFloor, INSTALLER};

/// A just-installed binary's resolved location + health-gated version
/// (#3554) — [`install_one`]'s return value.
///
/// Why: `install_all` needs the CONCRETE path (never re-derived by name) for
/// two downstream steps that #3554 identified as PATH-shadowable: the
/// trusty-mpm supervisor bootstrap's candidate-version comparison, and the
/// post-install shadow-detection warning. Threading the path through as data
/// (rather than each downstream step re-resolving it) is what makes both
/// immune to PATH order. `existed_before` (#3846 code-critic MEDIUM fix)
/// exists for a third downstream step, the FDA/App-Data TCC guidance: it
/// must be observed at the SAME concrete path per the SAME outcome branch
/// (`install_dir` for the prebuilt path, the cargo bin dir for the
/// `cargo install` fallback) — a caller re-deriving "did a binary already
/// exist here" against a single fixed directory guesses wrong whenever the
/// fallback branch fires, since that branch's real destination is a
/// different directory.
pub(super) struct InstalledBinary {
    /// The concrete path the binary was health-gated at (never a bare name).
    pub(super) path: PathBuf,
    /// The version that exact binary reported via `--version`.
    pub(super) version: String,
    /// Whether a file already existed at `path` immediately before THIS
    /// call wrote to it — the "first install vs. reinstall" signal for the
    /// TCC guidance. Captured before any write on the branch actually
    /// taken (see [`install_one`]).
    pub(super) existed_before: bool,
    /// #13675: the version installed before this run, `None` when absent.
    pub(super) previous: Option<String>,
}

impl InstalledBinary {
    /// #13675: whether this run placed a build other than the one installed
    /// before it; the trusty-browser broker restarts only then.
    pub(super) fn placed_new(&self) -> bool {
        self.previous.as_deref() != Some(self.version.as_str())
    }
}

/// Whether an install failure is a failed integrity check rather than a routine
/// "this component did not install".
///
/// Why: `install_all`'s graceful-degrade branch reports an OPTIONAL member's
/// failure as `skipped (optional, no prebuilt for this platform)` at info level
/// and lets the run exit 0. That is right for a 404 and wrong for a tampered
/// artifact, so the two have to be told apart HERE as well — separating them in
/// `download::Outcome` alone would leave the conflation intact one layer up
/// (#5518).
///
/// What: Walks the error's source chain for a `download::ChecksumMismatch` or
/// a `version_guard::DowngradeRefusal` (#10584) other than `NotPublished`
/// (#12341) and `RunningNewer` (#14085). The chain, not just the head, because
/// a caller may add context above it.
///
/// Test: `tests::is_integrity_failure_spots_a_checksum_mismatch_through_context`,
/// `tests::is_integrity_failure_ignores_a_routine_failure`,
/// `tests::is_integrity_failure_spots_a_downgrade_refusal`,
/// `tests::optional_member_with_no_archive_or_crate_is_skipped_when_installed`.
pub(super) fn is_integrity_failure(e: &anyhow::Error) -> bool {
    use crate::download::version_guard::DowngradeRefusal;
    // #10584: a downgrade refusal must not render as an optional skip either.
    e.chain().any(|c| {
        c.is::<crate::download::ChecksumMismatch>()
            // #12341: no archive and no crate means nothing could replace the
            // installed build — a routine failure, so an optional member skips.
            // #14085: so is a running installer newer than every release.
            || c.downcast_ref::<DowngradeRefusal>().is_some_and(|r| {
                !matches!(
                    r,
                    DowngradeRefusal::NotPublished { .. } | DowngradeRefusal::RunningNewer { .. }
                )
            })
    })
}

/// Select the concrete path for `binary` from a prebuilt placement's
/// reported `paths` (#3554 review — MEDIUM).
///
/// Why: this — plus [`cargo_fallback_bin_path`] — is the exact glue that TWO
/// of the three original #3554 bugs lived in (picking the wrong file after
/// an otherwise-correct install/verify split). It cannot be exercised via a
/// real `install_one` call in tests without a network round-trip
/// (`download::try_install_prebuilt` hits GitHub Releases), so it is
/// extracted as a pure function specifically to make it independently
/// unit-testable without one.
/// What: returns the first entry in `paths` whose file name exactly equals
/// `binary`, or `install_dir.join(binary)` when none match (a defensive
/// fallback — `download::try_install_prebuilt` always places the requested
/// crate's binaries under `install_dir`, so this arm should not be reachable
/// in practice, but must never panic if it is).
/// Test: `tests::select_prebuilt_bin_path_matches_by_filename`,
/// `tests::select_prebuilt_bin_path_falls_back_when_no_match`,
/// `tests::select_prebuilt_bin_path_does_not_substring_match`.
// #5807: `pub(in crate::commands)` so `self_update` health-gates the binary it placed
// through the SAME path selection this one does, rather than a second copy.
pub(in crate::commands) fn select_prebuilt_bin_path(
    paths: &[PathBuf],
    binary: &str,
    install_dir: &Path,
) -> PathBuf {
    paths
        .iter()
        .find(|p| p.file_name().and_then(|f| f.to_str()) == Some(binary))
        .cloned()
        .unwrap_or_else(|| install_dir.join(binary))
}

/// Resolve the concrete `cargo install` destination for `binary` (#3554
/// review — MEDIUM, see [`select_prebuilt_bin_path`]'s doc for why this is
/// extracted as a pure function).
/// What: `cargo_bin_dir().unwrap_or(install_dir).join(binary)`.
/// Test: `tests::cargo_fallback_bin_path_joins_binary_onto_cargo_bin_dir`.
pub(super) fn cargo_fallback_bin_path(binary: &str, install_dir: &Path) -> PathBuf {
    cargo_bin_dir()
        .unwrap_or_else(|| install_dir.to_owned())
        .join(binary)
}

/// Pre-check "did a binary already exist" at BOTH candidate install
/// destinations (#3846 code-critic MEDIUM fix).
///
/// Why: `install_one` cannot know which `Outcome` branch will fire — prebuilt
/// (writes to `preferred_bin_path`, inside `install_dir`) or cargo-install
/// fallback (writes to `cargo_bin_path`, inside the cargo bin dir) — until
/// AFTER `download::try_install_prebuilt` returns. Both directories can
/// differ (they always do unless `install_dir` itself happens to equal the
/// cargo bin dir), so re-deriving "existed before" from a single fixed
/// directory after the fact silently picks the wrong answer whenever the
/// fallback branch fires. Checking both concrete destinations up front — a
/// cheap, side-effect-free `.exists()` each, before either write path can
/// run — means the right answer for whichever branch actually fires is
/// always on hand. Extracted as a pure function of two already-resolved
/// paths (never touches `CARGO_HOME`/env itself) so it is directly
/// unit-testable with tempdirs standing in for both destinations.
///
/// Test: `tests::existed_before_at_both_distinguishes_preferred_from_cargo_bin_dir`.
pub(super) fn existed_before_at_both(
    preferred_bin_path: &Path,
    cargo_bin_path: &Path,
) -> (bool, bool) {
    (preferred_bin_path.exists(), cargo_bin_path.exists())
}

/// Install + health-gate a single member, prebuilt-first with cargo fallback.
///
/// Why: Prebuilt binaries install in seconds without requiring a Rust toolchain;
/// the cargo path is the universal fallback for unsupported platforms and failures.
///
/// #4964: this doc used to claim `~/.local/bin` was preferred "to avoid cdhash
/// issues on macOS". It is not. What keeps the macOS cdhash cache consistent is
/// the atomic `rename` in `crate::download::fetch` — writing a temp file beside
/// the destination and renaming over it, so the kernel never sees a
/// partially-overwritten inode. That property holds in ANY directory; the
/// destination has nothing to do with it. Since #5777 the default is the
/// canonical `$CARGO_HOME/bin`, the same directory `install.sh` and a
/// hand-typed `cargo install` write to.
///
/// That atomic-rename property is also what makes trusty-installer safe as a
/// member of its own stable set (#5805): installing it replaces a binary that
/// may be the running process, and `rename(2)` leaves the running image's open
/// inode intact. Neither write path ever `cp`s over an on-PATH binary, which is
/// the macOS cdhash hazard CLAUDE.md warns about.
///
/// What: Resolves the install directory (`crate::download::default_install_dir`,
/// since #5777 the canonical `$CARGO_HOME/bin`; falls back to cargo path via
/// `perform_upgrade_captured` when prebuilt fails). Calls `crate::download::try_install_prebuilt`; on
/// `Outcome::Fallback` — which fires on ANY prebuilt-download failure (network
/// blip, 404, rate-limit, SHA mismatch), not just an unsupported platform, so
/// this path is reachable even on a Tier-1 machine — emits a narration line
/// and delegates to `perform_upgrade_captured` (#3830: this call runs inside
/// `install_all`'s per-component loop, which may still have an interactive
/// `LiveChecklist` actively animating OTHER rows; the `_captured` variant
/// never lets `cargo install`'s own output touch the terminal directly, the
/// same class of fix as `service_bootstrap::run_captured`). In BOTH cases,
/// health-gates the CONCRETE just-installed path (#3554) via
/// `trusty_common::update::verify_installed_binary_at_path` (the prebuilt
/// branch via `download::fresh_exec::probe_fresh_binary`, #6231) — never a
/// name-based lookup a stale earlier-PATH/earlier-priority-directory binary
/// could shadow; the path itself is resolved by the pure
/// [`select_prebuilt_bin_path`] / [`cargo_fallback_bin_path`] helpers above.
/// For the prebuilt path, additionally cross-checks the reported version
/// against the version the download layer resolved
/// (`Outcome::Installed::version`); a mismatch is a HARD error (#3554
/// requirement: never a silent pass) rather than a successful report,
/// because it means the binary being health-gated is provably not the one
/// that was just placed.
///
/// #10584: before either branch writes, the build already at the destination
/// is probed; a release (or crates.io version) older than it, or an installed
/// binary whose version cannot be read, is a `DowngradeRefusal` — see
/// `crate::download::version_guard`.
///
///
/// #14016: the running installer, as its own member, is kept rather than
/// refused or replaced — see `super::install_self::SelfPin`.
///
/// Test: Side-effecting; the fallback routing and shaping are unit-tested in
/// `crate::download::tests`. The #3554 shape (health gate immune to a
/// PATH-shadowing stale binary) is covered at the `verify_installed_binary_at_path`
/// layer (`trusty-common`) and the `shadow_check`/`plist_bootstrap` layers; the
/// path-selection glue specifically is covered by `select_prebuilt_bin_path`'s
/// and `cargo_fallback_bin_path`'s own tests (see above).
pub(super) async fn install_one(m: &StableMember) -> anyhow::Result<InstalledBinary> {
    // Resolve the install directory — the canonical cargo bin dir (#5777:
    // `default_install_dir()` delegates to the shared `canonical_bin_dir()`,
    // so prebuilt and cargo-fallback branches write ONE directory).
    let install_dir = crate::download::install_dir_or_fallback();
    let cargo_bin_path = cargo_fallback_bin_path(&m.binary, &install_dir);
    let place = MemberPlace {
        install_dir: &install_dir,
        cargo_bin_path: &cargo_bin_path,
        endpoints: crate::download::pinned::EndpointSource::PerCrate,
    };
    install_one_in(m, &place, &super::install_self::SelfPin::from_env()).await
}

/// Where [`install_one_in`] writes and which release endpoints it reads (#14016).
pub(super) struct MemberPlace<'a> {
    /// The prebuilt destination directory.
    pub(super) install_dir: &'a Path,
    /// The path `cargo install` would write the member's binary to.
    pub(super) cargo_bin_path: &'a Path,
    /// The release endpoints; tests pass a loopback fixture.
    pub(super) endpoints: crate::download::pinned::EndpointSource<'a>,
}

/// [`install_one`] with its destinations, endpoints and installer pin injected.
///
/// What: [`install_one_with`] over crates.io and the real `cargo install`.
/// Test: `install_self_tests::an_rc_only_at_tctl_is_kept_over_an_older_stable_release`.
pub(super) async fn install_one_in(
    m: &StableMember,
    place: &MemberPlace<'_>,
    self_pin: &super::install_self::SelfPin,
) -> anyhow::Result<InstalledBinary> {
    let place = InstallPlace {
        install_dir: place.install_dir,
        cargo_bin_dir: place.cargo_bin_path.parent().unwrap_or(place.install_dir),
        endpoints: place.endpoints,
        crates_io_api: crate::download::version_guard::CRATES_IO_API,
        running: self_pin.running(),
    };
    let bin_dir = place.cargo_bin_dir;
    let cargo_step = |approved: Option<String>| async move {
        // Verify cargo is available before attempting the fallback.
        which::which("cargo").map_err(|_| {
            anyhow::anyhow!(
                "no Rust toolchain found on PATH (cargo not available); \
                 cannot fall back to `cargo install {}`",
                m.crate_name
            )
        })?;
        // #3830: `_captured` (never `perform_upgrade`) — this call runs
        // inside `install_all`'s per-component loop, which may still have
        // an interactive `LiveChecklist` actively animating other rows;
        // `Outcome::Fallback` fires on ANY prebuilt-download failure, not
        // just an unsupported platform, so this is reachable on a Tier-1
        // machine too (traced by code-critic on PR #3834).
        // #9974: --force over a standalone trusty-embedderd-py launcher record.
        crate::commands::standalone_launcher::cargo_install(
            &m.crate_name,
            true,
            approved.as_deref(),
            bin_dir,
        )
        .await
    };
    install_one_with(m, &place, self_pin, cargo_step).await
}

/// [`install_one_in`] with crates.io and the cargo step injected too (#14085).
///
/// Why (#14016): the self-member decision sits between the probe of the
/// installed build and the guard's refusal; a test drives both through here.
/// What: see [`install_one`]; `self_pin` keeps the running installer before
/// any fetch when pinned, and settles a refusal to replace it. #14085: for the
/// installer, both branches are guarded by [`InstallerFloor`], and a kept
/// installer logs the refused release at `warn`.
/// Test: `install_self_tests::an_rc_installer_keeps_itself_over_an_older_stable_release`,
/// `install_self_tests::a_pinned_install_keeps_the_running_installer_over_a_newer_stable_release`.
pub(super) async fn install_one_with<F>(
    m: &StableMember,
    place: &InstallPlace<'_>,
    self_pin: &super::install_self::SelfPin,
    cargo_step: impl FnOnce(Option<String>) -> F,
) -> anyhow::Result<InstalledBinary>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    use crate::download::{self, version_guard as vg, Outcome};
    let install_dir = place.install_dir.to_owned();

    // #3846 code-critic MEDIUM fix: capture "did a binary already exist" at
    // BOTH candidate destinations before EITHER write path below can run —
    // see `existed_before_at_both`'s doc for why a single fixed directory
    // guessed wrong whenever the cargo-install fallback fired.
    let preferred_bin_path = install_dir.join(&m.binary);
    let cargo_bin_path = place.cargo_bin_dir.join(&m.binary);
    let (existed_at_preferred, existed_at_cargo_bin) =
        existed_before_at_both(&preferred_bin_path, &cargo_bin_path);

    // #10584: read the build already installed before anything is fetched; a
    // newer one is never replaced, and an unreadable one is refused.
    let dests = [preferred_bin_path.as_path(), cargo_bin_path.as_path()];
    // #14085: the installer reads both of its names and the running version.
    let floor = if m.crate_name == INSTALLER {
        Some(InstallerFloor::read(place).await?)
    } else {
        None
    };
    let have = match &floor {
        Some(floor) => floor.installed.clone(),
        None => vg::probe_installed_build(&m.crate_name, &dests).await?,
    };
    // #14016: a pinned install keeps the running installer; nothing is fetched.
    if let Some(kept) = self_pin.keep_pinned(&m.crate_name, have.as_ref()) {
        return Ok(kept);
    }
    // #14979: an unchanged browser stays, so its running broker stays current.
    let macos = cfg!(target_os = "macos");
    if let Some(kept) = super::install_keep::keep_current(macos, m, place, have.as_ref()).await {
        return Ok(kept);
    }
    let seen = have.clone();
    // #14085: what no placement may go below.
    let least = floor.as_ref().map(|f| &f.build).or(have.as_ref());
    let endpoints = place.endpoints.for_crate(&m.crate_name);
    let outcome =
        download::try_install_prebuilt_no_downgrade(&endpoints, &m.crate_name, &install_dir, least)
            .await;
    let result: anyhow::Result<InstalledBinary> = async { match outcome {
        Outcome::Installed { paths, version } => {
            tracing::info!(crate_name = %m.crate_name, %version, "installed from prebuilt");
            // #3554: health-gate the CONCRETE just-placed binary — the exact
            // path `download::try_install_prebuilt` reports having written —
            // never a name re-resolved afterward.
            let bin_path = select_prebuilt_bin_path(&paths, &m.binary, &install_dir);
            // #6231: this process just wrote the file — retry an ETXTBSY exec.
            let reported = crate::download::fresh_exec::probe_fresh_binary(&bin_path)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "health gate failed for {} at {}: {e}",
                        m.crate_name,
                        bin_path.display()
                    )
                })?;
            // #3554: the health gate passing is not enough on its own — cross
            // check that the exact binary we just probed reports the SAME
            // version the download layer believes it placed. A mismatch here
            // means `bin_path` is provably NOT the binary just installed
            // (e.g. an unexpected pre-existing file at that exact path), and
            // must be a hard error, never a silently "passed" health gate.
            let reported_version =
                crate::commands::update_engine::extract_version_from_line(&reported);
            if reported_version.as_deref() != Some(version.as_str()) {
                anyhow::bail!(
                    "health gate mismatch for {}: installer believes it just installed \
                     version {version} to {}, but that exact binary reports {reported_version:?} \
                     (raw `--version` output: {reported:?}) — refusing to report success",
                    m.crate_name,
                    bin_path.display(),
                );
            }
            // #12470: the CLI alone is not a working trusty-summarizer.
            download::verify_companions(&m.crate_name, &bin_path).await?;
            Ok(InstalledBinary {
                path: bin_path,
                version,
                existed_before: existed_at_preferred,
                previous: have.map(|b| b.version),
            })
        }
        // #5518: verification failed — abort this member rather than building
        // it from source, and hand `install_all` the TYPED fact so it cannot
        // file this under "no prebuilt for this platform".
        Outcome::ChecksumMismatch(mismatch) => Err(anyhow::Error::new(mismatch)),
        // #9974: binaries placed, cargo's launcher record not taken over.
        Outcome::CargoRecord(e) => Err(anyhow::Error::new(e)),
        Outcome::Refused(e) => Err(anyhow::Error::new(match &floor {
            Some(floor) => floor.explain(e),
            None => e,
        })),
        Outcome::Fallback { ref reason, .. } => {
            tracing::info!(crate_name = %m.crate_name, %reason, "prebuilt unavailable; using cargo install");
            let guarded_step = async {
                // #14085: the installer's step gets the version its floor approved.
                if floor.is_some() {
                    return installer_cargo::run_approved(place, cargo_step).await;
                }
                // #10584: `cargo install` places crates.io's newest — same guard.
                vg::guard_cargo_fallback(place.crates_io_api, &m.crate_name, seen.as_ref())
                    .await?;
                cargo_step(None).await
            };
            // #3554: `cargo install` always lands in the cargo bin dir
            // (`$CARGO_HOME/bin`, falling back to `~/.cargo/bin`) — resolve
            // that CONCRETE destination directly rather than a name lookup.
            install_via_cargo(&m.crate_name, cargo_bin_path, existed_at_cargo_bin, guarded_step)
                .await
                // #13675: the build installed before, for `placed_new`.
                .map(|b| InstalledBinary {
                    previous: have.map(|h| h.version),
                    ..b
                })
                .map_err(|e| fallback_error(&outcome, e))
        }
    } }
    .await;
    // #14085: a kept installer reports success, so say what was refused.
    let refused = floor.as_ref().zip(result.as_ref().err());
    let notice = refused.and_then(|(floor, e)| {
        e.chain()
            .find_map(|c| floor.kept_message(c.downcast_ref::<vg::DowngradeRefusal>()?))
    });
    // #14016: a refusal to replace the running installer keeps it.
    let settled = self_pin.settle(&m.crate_name, seen.as_ref(), result);
    if let (Ok(_), Some(floor), Some(notice)) = (&settled, &floor, notice) {
        let older_left = floor.older_left(place).await;
        // `warn` is the default level in `main`; stdout stays JSON.
        tracing::warn!("{notice}{older_left}");
    }
    settled
}

/// The cargo-fallback branch of [`install_one`]: run `cargo_step`, then gate
/// the binary it placed at `bin_path`.
///
/// Why (#12470): the step is injected so a test can stand in a `cargo install`
/// that succeeds without running cargo.
/// What: awaits `cargo_step`, health-gates `bin_path` with `--version` and
/// [`crate::download::verify_companions`], and returns the [`InstalledBinary`]
/// it reports.
/// Test: `tests::a_cli_only_cargo_fallback_fails_the_install_naming_the_converter`.
pub(super) async fn install_via_cargo(
    crate_name: &str,
    bin_path: PathBuf,
    existed_before: bool,
    cargo_step: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<InstalledBinary> {
    cargo_step.await?;
    let reported = trusty_common::update::verify_installed_binary_at_path(&bin_path)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "health gate failed for {crate_name} at {}: {e}",
                bin_path.display()
            )
        })?;
    // #12470: `cargo install trusty-summarizer` builds the CLI only.
    crate::download::verify_companions(crate_name, &bin_path).await?;
    let version = crate::commands::update_engine::extract_version_from_line(&reported)
        .unwrap_or_else(|| reported.trim().to_owned());
    Ok(InstalledBinary {
        path: bin_path,
        version,
        existed_before,
        previous: None,
    })
}

/// The error `install_one` returns when the cargo fallback after a prebuilt
/// [`crate::download::Outcome::Fallback`] fails.
///
/// Why: `install_all` classifies this error into an error row or an optional
/// skip, so the facts the prebuilt path learned must reach it (#12278), and
/// both lines must name the real cause, not only cargo's error (#12262).
/// What: a [`crate::download::PrebuiltFailure`] is attached as its typed fact;
/// any other fallback attaches its `reason` as text.
/// Test: `tests::install_one_attaches_the_missing_archive_to_the_cargo_failure`,
/// `tests::a_release_list_403_fails_the_install_naming_it`,
/// `tests::an_empty_release_list_skips_naming_the_missing_release`.
pub(super) fn fallback_error(
    fallback: &crate::download::Outcome,
    e: anyhow::Error,
) -> anyhow::Error {
    use crate::download::{Outcome, PrebuiltFailure};
    match fallback {
        Outcome::Fallback {
            failure: Some(PrebuiltFailure::Archive(missing)),
            ..
        } => e.context(missing.clone()),
        Outcome::Fallback {
            failure: Some(PrebuiltFailure::ReleaseList(unfetched)),
            ..
        } => e.context(unfetched.clone()),
        Outcome::Fallback { reason, .. } => e.context(reason.clone()),
        _ => e,
    }
}

/// Best-effort on-disk size of a just-installed binary (for the component row).
///
/// Why (#4964): this took a bare binary NAME and joined it onto the cargo bin
/// dir, while `install_one` wrote to `install_dir` (`~/.local/bin` on the
/// prebuilt branch, before #5777 converged the two). The two disagreed, so the
/// size column reported a stale
/// copy's bytes — or 0 when no cargo copy existed at all — for the binary that
/// had just been placed somewhere else. Taking the CONCRETE path
/// `install_one` reports makes the divergence structurally impossible rather
/// than merely fixed, on either branch and under any future destination.
/// What: returns `path`'s byte length, or 0 when it cannot be stat'ed (the row
/// still renders).
/// Test: `tests::binary_size_reads_the_concrete_path`,
/// `tests::binary_size_is_zero_for_a_missing_path`.
pub(in crate::commands) fn binary_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|md| md.len()).unwrap_or(0)
}

/// Resolve the cargo binary install directory.
///
/// Why (#4964): a thin alias for the shared
/// [`trusty_common::bin_resolve::canonical_bin_dir`] — this file used to carry
/// its own `CARGO_HOME` read, one of five copies of the same rule.
/// What: `$CARGO_HOME/bin`, falling back to `~/.cargo/bin`.
fn cargo_bin_dir() -> Option<std::path::PathBuf> {
    trusty_common::bin_resolve::canonical_bin_dir()
}
