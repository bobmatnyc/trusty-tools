//! `trusty-installer self-update` — update the installer itself.
//!
//! Why: The installer binary manages the whole stack but has no automated path
//! to update itself; this command closes that gap.
//!
//! What: Attempts a prebuilt download for "trusty-installer" into the canonical
//! cargo bin dir, then runs `--version` on the binary it just placed and
//! cross-checks the version before printing a restart hint (#5807; does NOT
//! re-exec). On fallback, attempts `cargo install trusty-installer --locked` if
//! cargo is on PATH; otherwise prints a manual install hint. Before either
//! attempt, the target directory is probed for writability —
//! `PermissionDenied`, `StorageFull`, and `ReadOnlyFilesystem` all abort
//! up-front with distinct actionable errors (all three predict that the
//! subsequent write into the same directory will also fail); genuinely
//! transient/inconclusive errors fall through to the prebuilt-attempt +
//! cargo-fallback path.
//!
//! Test: `tests` covers the probe tri-state, the Outcome→message mapping,
//! and the cargo-fallback location-divergence warning as pure functions; the live
//! network + cargo paths are side-effecting and gated behind `#[ignore]`.

use std::path::{Path, PathBuf};

use crate::commands::progress_ui::narrator;
use crate::download::installer_floor::{InstallPlace, InstallerFloor};
use crate::download::version_guard::DowngradeRefusal;
use crate::download::{self, installer_cargo, Outcome};

/// Outcome of probing a directory for writability.
///
/// Why: Distinguishes error kinds that PREDICT write failure at the target path
/// (should abort early with an actionable message) from genuinely transient or
/// inconclusive errors (should fall through so the prebuilt + cargo-fallback paths
/// can still succeed). A plain `bool` collapses this distinction and either
/// hard-aborts on transient errors (behavioral regression) or falls through on
/// ENOSPC/RO-FS (wastes network/CPU before failing anyway).
///
/// What: `Writable` — probe succeeded; `PermissionDenied` — EPERM/EACCES;
/// `StorageFull` — ENOSPC (no free space; writes at this path will fail);
/// `ReadOnlyFilesystem` — EROFS (filesystem is read-only; writes will fail);
/// `Other(e)` — any other I/O error (inconclusive; fall through).
///
/// Test: `tests::probe_writable_temp_dir`, `tests::probe_nonwritable_dir` (unix),
///       `tests::classify_storage_full_aborts`,
///       `tests::classify_read_only_filesystem_aborts`,
///       `tests::classify_interrupted_is_other`.
#[derive(Debug)]
pub enum WriteProbe {
    /// The directory accepted a temp-file create; it is writable.
    Writable,
    /// The OS returned `PermissionDenied`; the directory is not writable.
    PermissionDenied,
    /// The filesystem has no free space; writes at this location will fail.
    StorageFull,
    /// The filesystem is mounted read-only; writes at this location will fail.
    ReadOnlyFilesystem,
    /// A different I/O error occurred; writability is inconclusive.
    Other(std::io::Error),
}

/// Classify an `io::Error` from a write probe into the appropriate `WriteProbe`.
///
/// Why: Extracting the mapping from `io::ErrorKind` to `WriteProbe` variant makes
/// the decision logic independently testable without needing to produce rare OS
/// conditions (ENOSPC, read-only filesystem) in tests.
///
/// What: Maps the three "predicts-write-failure" kinds to their named variants;
/// everything else (e.g. `Interrupted`, `NotFound`) → `WriteProbe::Other` so the
/// caller falls through to the prebuilt + cargo-fallback path. Uses only stable
/// `ErrorKind` variants available since Rust 1.83 (well within MSRV 1.94).
///
/// Test: `tests::classify_permission_denied_aborts`,
///       `tests::classify_storage_full_aborts`,
///       `tests::classify_read_only_filesystem_aborts`,
///       `tests::classify_interrupted_is_other`.
pub fn classify_probe_error(e: std::io::Error) -> WriteProbe {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => WriteProbe::PermissionDenied,
        std::io::ErrorKind::StorageFull => WriteProbe::StorageFull,
        std::io::ErrorKind::ReadOnlyFilesystem => WriteProbe::ReadOnlyFilesystem,
        _ => WriteProbe::Other(e),
    }
}

/// Probe whether a directory is writable by creating and immediately removing a temp file.
///
/// Why: Mode-bit checks alone are unreliable (ACLs, immutable flags, cross-user
/// ownership). A create-and-remove probe is the portable, non-destructive way to
/// confirm actual write access on both macOS and Linux.
///
/// What: Calls `tempfile::Builder::new().tempfile_in(dir)`. On success the temp
/// file is removed on drop; returns `WriteProbe::Writable`. On `Err`, delegates
/// to `classify_probe_error` which maps the three "predicts-write-failure" kinds
/// to named abort variants and everything else to `WriteProbe::Other`.
///
/// Test: `tests::probe_writable_temp_dir`, `tests::probe_nonwritable_dir` (unix),
///       `tests::probe_nonexistent_dir_is_other_not_permission_denied`.
pub fn probe_install_dir(dir: &Path) -> WriteProbe {
    match tempfile::Builder::new().tempfile_in(dir) {
        Ok(_) => WriteProbe::Writable,
        Err(e) => classify_probe_error(e),
    }
}

/// Handle `trusty-installer self-update`.
///
/// Why: Provides a zero-friction update path for the installer binary itself,
/// leveraging the same prebuilt-first strategy as `tctl install`.
///
/// What: Resolves the install directory from `current_exe()` parent (or the
/// default install dir as fallback), probes the directory with `probe_install_dir`
/// — aborting on `PermissionDenied`, `StorageFull`, and `ReadOnlyFilesystem`
/// (all predict the subsequent write will fail), falling through on other errors —
/// then calls `try_install_prebuilt("trusty-installer", &dir)` and either
/// health-gates what it placed or falls back to cargo with a truthful location
/// message.
///
/// #5518: a `ChecksumMismatch` outcome is the one case that does NOT fall back.
/// It prints the mismatch as an error and exits 1, because a source build here
/// would turn a tamper signal into a slower-but-successful self-update.
///
/// #5807: a successful placement exits 0 only after the placed binary answered
/// `--version` with the version the download layer says it wrote. A failed
/// probe or a version mismatch is an ERROR and exit 1 — never a cargo fallback,
/// which would rebuild over a binary that is already on disk and hide why the
/// prebuilt one did not run.
///
/// Test: `tests::outcome_installed_message`, `tests::probe_nonwritable_dir`,
///       `tests::cargo_updated_different_dir`,
///       `tests::a_checksum_mismatch_aborts_self_update_without_a_cargo_fallback`,
///       `tests::a_binary_that_fails_its_health_check_aborts_the_self_update`.
pub fn run(json: bool) -> i32 {
    let narr = narrator(json);
    let install_dir = resolve_install_dir();

    // Up-front writability probe: abort on the three error kinds that predict
    // write failure at this path. Genuinely transient/inconclusive errors fall
    // through — the prebuilt attempt and cargo fallback already handle failures.
    match probe_install_dir(&install_dir) {
        WriteProbe::Writable => {}
        WriteProbe::PermissionDenied => {
            let _ = narr.error(&unwritable_dir_error(&install_dir));
            return 1;
        }
        WriteProbe::StorageFull => {
            let _ = narr.error(&storage_full_error(&install_dir));
            return 1;
        }
        WriteProbe::ReadOnlyFilesystem => {
            let _ = narr.error(&read_only_fs_error(&install_dir));
            return 1;
        }
        WriteProbe::Other(e) => {
            tracing::warn!(
                dir = %install_dir.display(),
                error = %e,
                "install-dir writability probe inconclusive; proceeding with self-update"
            );
        }
    }

    let cargo_dir = cargo_install_dir();
    let place =
        InstallPlace::production(&install_dir, cargo_dir.as_deref().unwrap_or(&install_dir));
    let bin_dir = place.cargo_bin_dir;
    // `None` when no Rust toolchain is on PATH.
    let cargo_step =
        which::which("cargo")
            .is_ok()
            .then_some(|approved: Option<String>| async move {
                super::standalone_launcher::cargo_install(
                    INSTALLER_BINARY,
                    false,
                    approved.as_deref(),
                    bin_dir,
                )
                .await
            });
    match crate::commands::runtime::block_on(update_in(&place, json, cargo_step)) {
        // #10607: the record must name the build just placed, or the next
        // `stack health` reads this update as drift.
        Updated::Placed { path, version } => record_or_report(&path, version.as_deref(), json),
        Updated::Kept => 0,
        Updated::Failed => 1,
    }
}

/// How one self-update ended (#14085); the message is already narrated.
#[derive(Debug, PartialEq, Eq)]
enum Updated {
    /// A verified build is at `path`; `version` is `None` when cargo placed it.
    Placed {
        /// The placed `trusty-installer`.
        path: PathBuf,
        /// The version it reported.
        version: Option<String>,
    },
    /// The running installer is newer than the newest release and was kept.
    Kept,
    /// The update did not happen.
    Failed,
}

/// The update itself, with its place and cargo step injected (#14085).
///
/// Why: [`run`] writes to the real cargo directory and shells out to cargo, so
/// a test drives the same steps through here.
/// What: prebuilt first, then `cargo_step` on a routine failure; `None` means
/// no cargo is on PATH. Neither may go below the [`InstallerFloor`], and an
/// unreadable installed build fails before any request. Narrates every outcome.
/// Test: `self_update_floor_tests.rs`.
async fn update_in<F>(
    place: &InstallPlace<'_>,
    json: bool,
    cargo_step: Option<impl FnOnce(Option<String>) -> F>,
) -> Updated
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let narr = narrator(json);
    // #14085: read what is installed and running before anything is fetched.
    let floor = match InstallerFloor::read(place).await {
        Ok(floor) => floor,
        Err(e) => return unreadable(&e, json),
    };
    let outcome = download::try_install_prebuilt_no_downgrade(
        &place.endpoints.for_crate(INSTALLER_BINARY),
        INSTALLER_BINARY,
        place.install_dir,
        Some(&floor.build),
    )
    .await;
    if let Outcome::Refused(refusal) = &outcome {
        return refused(&floor, refusal, json);
    }

    match next_step(outcome) {
        // #5807: placing the file is not the update. Probe the exact binary
        // just written and cross-check its reported version before anything
        // narrates success — the gate `install_one` has always run.
        Next::Verify { paths, version } => {
            let path = super::install::select_prebuilt_bin_path(
                &paths,
                INSTALLER_BINARY,
                place.install_dir,
            );
            // #6231: this process just wrote the file — retry an ETXTBSY exec.
            let probed = crate::download::fresh_exec::probe_fresh_binary(&path)
                .await
                .map_err(|e| e.to_string());
            match health_gate_verdict(&path, &version, probed) {
                Ok(msg) => {
                    let _ = narr.info(&msg);
                    Updated::Placed {
                        path,
                        version: Some(version),
                    }
                }
                Err(msg) => {
                    let _ = narr.error(&msg);
                    Updated::Failed
                }
            }
        }
        Next::CargoFallback(msg) => {
            let _ = narr.info(&msg);
            run_cargo_fallback(place, json, cargo_step).await
        }
        Next::Abort(msg) => {
            let _ = narr.error(&msg);
            Updated::Failed
        }
    }
}

/// Narrate an installed build whose version could not be read.
///
/// Test: `floor_tests::a_self_update_that_cannot_prove_the_version_writes_nothing`.
fn unreadable(e: &DowngradeRefusal, json: bool) -> Updated {
    let _ = narrator(json).error(&format!("self-update aborted: {e}"));
    Updated::Failed
}

/// Narrate a floor refusal: the running build kept, or a failed update.
///
/// Test: `floor_tests::a_self_update_that_cannot_prove_the_version_writes_nothing`.
fn refused(floor: &InstallerFloor, refusal: &DowngradeRefusal, json: bool) -> Updated {
    let narr = narrator(json);
    match floor.kept_message(refusal) {
        Some(msg) => {
            let _ = narr.info(&msg);
            Updated::Kept
        }
        None => {
            let _ = narr.error(&format!("self-update aborted: {refusal}"));
            Updated::Failed
        }
    }
}

/// What `run` does after the prebuilt attempt finishes.
///
/// Why: The abort-vs-fall-back choice is the whole of #5518 at this call site,
/// and `run` itself cannot be unit-tested — it writes to the real install
/// directory and shells out to cargo. Separating the DECISION from the effect
/// makes "a checksum mismatch never reaches `cargo install`" a claim a test can
/// check rather than one a reader has to take on trust.
///
/// What: A placement hands off to the health gate; a routine failure narrates
/// and falls back; a checksum mismatch narrates AS AN ERROR and stops.
///
/// #5807 removed the `Done` variant. It was the terminal success `Installed`
/// mapped straight to, and keeping it would leave a way to report an update
/// without probing the binary.
enum Next {
    /// Files were placed. Health-gate them before reporting anything (#5807).
    Verify {
        /// Every path the download layer reports having written.
        paths: Vec<PathBuf>,
        /// The version that layer believes it placed.
        version: String,
    },
    /// Prebuilt genuinely unavailable. Narrate at info level, then run cargo.
    CargoFallback(String),
    /// Terminal. Narrate at ERROR level, exit 1, never run cargo.
    Abort(String),
}

/// Records the installer build just placed, returning the exit code (#10607).
///
/// Why: a self-update that leaves the record naming the old build reads as drift
/// on the next `stack health`, and an unrecorded placement must not exit 0.
/// What: `version` is the verified version, or read from `path` when `None`.
/// Test: `deployment_record::tests::a_repeat_install_writes_the_same_record`
/// covers the record; this call site is side-effecting.
fn record_or_report(path: &Path, version: Option<&str>, json: bool) -> i32 {
    use crate::commands::deployment_record::{read_version, record_one, Placement};
    let version = version.map(str::to_owned).or_else(|| read_version(path));
    let recorded = version
        .ok_or_else(|| format!("could not read the version of {}", path.display()))
        .and_then(|v| record_one(&Placement::new("trusty-installer", path, &v)));
    match recorded {
        Ok(()) => 0,
        Err(why) => {
            let _ = narrator(json).error(&format!("could not record the update: {why}"));
            1
        }
    }
}

/// Decide what follows a finished prebuilt self-update attempt.
///
/// # Postconditions
/// A [`Outcome::ChecksumMismatch`] always yields [`Next::Abort`] — never
/// [`Next::CargoFallback`]. A source build would leave the operator with a
/// working `tctl` and no reason to look at why the prebuilt failed.
///
/// [`Outcome::Installed`] yields [`Next::Verify`], never a success verdict
/// (#5807). Only [`health_gate_verdict`] can report an update, and only after
/// the placed binary has answered `--version`.
///
/// Test: `tests::a_checksum_mismatch_aborts_self_update_without_a_cargo_fallback`,
/// `tests::an_absent_prebuilt_still_falls_back_to_cargo`,
/// `tests::an_installed_prebuilt_is_not_reported_done_before_it_is_health_gated`.
fn next_step(outcome: Outcome) -> Next {
    match outcome {
        // #5807: a placement is a claim, not a result. The verdict waits for
        // the probe.
        Outcome::Installed { paths, version } => Next::Verify { paths, version },
        Outcome::Fallback { reason, .. } => {
            tracing::info!(%reason, "prebuilt self-update unavailable");
            Next::CargoFallback(format!("prebuilt unavailable: {reason}"))
        }
        // #5518: a failed checksum is terminal — no cargo fallback, nonzero exit.
        Outcome::ChecksumMismatch(mismatch) => Next::Abort(mismatch.to_string()),
        // #9974: unreachable for tctl itself (it ships no launcher), but terminal.
        Outcome::CargoRecord(e) => Next::Abort(e.to_string()),
        // #14085: `update_in` settles a refusal first; terminal if one arrives.
        Outcome::Refused(e) => Next::Abort(e.to_string()),
    }
}

/// The binary whose `--version` proves a self-update took effect.
///
/// The tarball also ships the `tctl` alias; this is the name the stable set
/// health-probes for the same crate (`stable_set`'s trusty-installer row).
const INSTALLER_BINARY: &str = "trusty-installer";

/// Decide what a self-update reports about the binary it just placed.
///
/// Why (#5807): `run` used to narrate `trusty-installer updated to X` the
/// moment [`Outcome::Installed`] came back, so a placement that produced an
/// unrunnable or wrong-version binary still exited 0. `install_one` has always
/// gated the same claim; this is that gate, kept pure so the decision is
/// testable without a real download.
///
/// # Preconditions
/// `probed` is the outcome of running `--version` on `bin_path` itself —
/// never a name re-resolved through `$PATH`, which a stale earlier copy could
/// answer for.
///
/// # Postconditions
/// `Ok` only when the binary at `bin_path` ran AND reported exactly
/// `expected_version`. Every other input yields `Err` with a message that names
/// the path and never carries the restart hint, so an abort can never be read
/// as a completed update.
///
/// Test: `tests::a_binary_that_fails_its_health_check_aborts_the_self_update`,
/// `tests::a_version_mismatch_after_placement_aborts_the_self_update`,
/// `tests::a_verified_binary_reports_the_update`.
fn health_gate_verdict(
    bin_path: &Path,
    expected_version: &str,
    probed: Result<String, String>,
) -> Result<String, String> {
    let reported_line = probed.map_err(|e| {
        format!(
            "self-update aborted: the binary just placed at `{}` did not answer \
             `--version`: {e}. The update was NOT verified — retry \
             `tctl self-update`, or install manually: \
             `cargo install trusty-installer --locked`",
            bin_path.display()
        )
    })?;
    let reported = crate::commands::update_engine::extract_version_from_line(&reported_line);
    if reported.as_deref() != Some(expected_version) {
        return Err(format!(
            "self-update aborted: version {expected_version} was placed at `{}`, but that \
             exact binary reports {reported:?} (raw `--version` output: {reported_line:?}) — \
             refusing to report success",
            bin_path.display()
        ));
    }
    Ok(installed_message(expected_version))
}

/// Resolve the directory into which to place the updated binary.
///
/// Why (#5777, Phase 3 of #4964): self-update used to target the directory
/// `current_exe()` lives in, which perpetuated whatever split destination an
/// old installer had chosen — a `~/.local/bin` copy kept refreshing itself
/// there while `cargo install` wrote elsewhere. Targeting the canonical
/// cargo bin dir converges every write path on one directory; the shadow
/// warning in `cargo_updated_message` covers a legacy copy earlier on PATH.
///
/// What: the canonical cargo bin dir (`download::default_install_dir()`,
/// which delegates to the shared `canonical_bin_dir()`); falls back to the
/// running binary's parent directory, then `/usr/local/bin`, when no home /
/// `CARGO_HOME` is resolvable.
///
/// Test: `tests::resolve_install_dir_returns_path`,
/// `tests::resolve_install_dir_is_canonical_not_current_exe_parent`.
fn resolve_install_dir() -> PathBuf {
    // #5777: canonical destination first — never the running copy's own dir.
    if let Some(canonical) = download::default_install_dir() {
        return canonical;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent != Path::new("") {
                return parent.to_owned();
            }
        }
    }
    PathBuf::from("/usr/local/bin")
}

/// Format the error message for a permission-denied install directory.
///
/// Why: Separating message text from the I/O path lets unit tests verify the
/// string without needing a real non-writable directory on the filesystem.
///
/// What: Returns an actionable error string naming `dir` and suggesting two fixes.
///
/// Test: `tests::unwritable_dir_error_names_path`.
pub fn unwritable_dir_error(dir: &Path) -> String {
    format!(
        "self-update aborted: install directory `{}` is not writable.\n\
         Fix: run with elevated permissions (e.g. `sudo tctl self-update`), or\n\
         install manually: `cargo install trusty-installer --locked`",
        dir.display()
    )
}

/// Format the error message when the install directory's filesystem is full.
///
/// Why: Separated from I/O so unit tests can verify the message text without
/// actually filling a disk.
///
/// What: Returns an actionable error string naming `dir` and the disk-full cause.
///
/// Test: `tests::storage_full_error_names_path`.
pub fn storage_full_error(dir: &Path) -> String {
    format!(
        "self-update aborted: not enough free space in `{}`.\n\
         Free up disk space, then retry: `tctl self-update`",
        dir.display()
    )
}

/// Format the error message when the install directory is on a read-only filesystem.
///
/// Why: Separated from I/O so unit tests can verify the message text without
/// needing a real read-only filesystem mount.
///
/// What: Returns an actionable error string naming `dir` and the RO-filesystem cause.
///
/// Test: `tests::read_only_fs_error_names_path`.
pub fn read_only_fs_error(dir: &Path) -> String {
    format!(
        "self-update aborted: `{}` is on a read-only filesystem.\n\
         Remount read-write or install manually: `cargo install trusty-installer --locked`",
        dir.display()
    )
}

/// Resolve the directory where `cargo install` places binaries.
///
/// Why: Needed to compare with the current binary location so the cargo fallback
/// can warn when it installs to a different directory than the original binary,
/// which would leave the binary on PATH unmodified (the misleading-success bug).
///
/// What: #4964 — delegates to the shared
/// [`trusty_common::bin_resolve::canonical_bin_dir`]. The local copy this
/// replaces treated `CARGO_HOME=""` (how a shell exports a variable it never
/// assigned) as a real value and resolved the RELATIVE path `bin`, which the
/// shared helper rejects as unset.
///
/// Test: `tests::cargo_install_dir_ends_in_bin`; the rule itself is covered by
/// `trusty_common::bin_resolve::tests::canonical_bin_dir_from_*`.
pub fn cargo_install_dir() -> Option<PathBuf> {
    trusty_common::bin_resolve::canonical_bin_dir()
}

/// Format the post-cargo-install success message, warning when the install
/// location differs from the original binary's directory.
///
/// Why: Truthful messaging — if cargo installs to `~/.cargo/bin` but the binary
/// the user normally runs lives at `/usr/local/bin`, they must know the in-PATH
/// binary was NOT replaced and what they need to do about it.
///
/// What: If `cargo_dir` is `Some` and differs from `original_dir`, returns a
/// warning message naming both paths. If they are the same, or `cargo_dir` is
/// `None`, returns the plain "Restart to apply" message.
///
/// Test: `tests::cargo_updated_same_dir`, `tests::cargo_updated_different_dir`,
///       `tests::cargo_updated_none_dir`.
pub fn cargo_updated_message(cargo_dir: Option<&Path>, original_dir: &Path) -> String {
    match cargo_dir {
        Some(cd) if cd != original_dir => format!(
            "trusty-installer updated via cargo to `{}`.\n\
             WARNING: the binary at `{}` was NOT replaced.\n\
             The update takes effect only if `{}` appears on your PATH \
             before `{}`.",
            cd.display(),
            original_dir.display(),
            cd.display(),
            original_dir.display()
        ),
        _ => "trusty-installer updated via cargo. Restart to apply.".to_owned(),
    }
}

/// Fall back to `cargo install trusty-installer --locked` when the prebuilt path fails.
///
/// Why: Cargo is the universal fallback; if it is present the user always has a
/// path to get the latest installer regardless of platform or network issues.
///
/// What: #14085: reads the floor again, because a failed archive may have
/// replaced one name already, and refuses a crates.io release below it or one
/// whose version cannot be read. With a `cargo_step`, runs it for the approved version,
/// checks that both names report that version, and prints the actual install
/// location, warning when it differs from `place.install_dir`. `None` means cargo is absent and
/// prints the manual-install hint.
///
/// Test: `tests::no_cargo_hint_contains_install_cmd`,
/// `floor_tests::a_self_update_that_cannot_prove_the_version_writes_nothing`,
/// `floor_tests::a_self_update_by_cargo_places_only_the_approved_version`,
/// `floor_tests::a_half_placed_self_update_is_not_replaced_by_an_older_crates_io_release`.
async fn run_cargo_fallback<F>(
    place: &InstallPlace<'_>,
    json: bool,
    cargo_step: Option<impl FnOnce(Option<String>) -> F>,
) -> Updated
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    // #14085: `cargo install` places crates.io's newest — same guard.
    let floor = match InstallerFloor::read(place).await {
        Ok(floor) => floor,
        Err(e) => return unreadable(&e, json),
    };
    let approved = match floor.approve_cargo(place.crates_io_api).await {
        Ok(approved) => approved,
        Err(refusal) => return refused(&floor, &refusal, json),
    };
    let narr = narrator(json);
    let Some(cargo_step) = cargo_step else {
        let _ = narr.info(no_cargo_hint());
        return Updated::Failed;
    };
    let _ = narr.info(&format!(
        "cargo found; running `cargo install trusty-installer --version ={approved} --locked`"
    ));
    let placed = async {
        cargo_step(Some(approved.clone())).await?;
        // #14085: a build other than the approved one is a failed update.
        installer_cargo::verify_landed(place.cargo_bin_dir, &approved).await?;
        anyhow::Ok(())
    };
    match placed.await {
        Ok(()) => {
            let msg = cargo_updated_message(Some(place.cargo_bin_dir), place.install_dir);
            let _ = narr.info(&msg);
            // #10607: as in the prebuilt branch.
            Updated::Placed {
                path: place.cargo_bin_dir.join(INSTALLER_BINARY),
                version: None,
            }
        }
        Err(e) => {
            let _ = narr.error(&format!("cargo install failed: {e}"));
            Updated::Failed
        }
    }
}

/// Pure helper: format the installed-version message (for tests).
///
/// Why: Separating the message from the I/O side-effect allows unit tests to
/// verify the text without a real download.
///
/// What: Returns the restart-hint string for a given version.
///
/// Test: `tests::outcome_installed_message`.
pub fn installed_message(version: &str) -> String {
    format!("trusty-installer updated to {version}. Restart to apply.")
}

/// Pure helper: format the no-cargo fallback hint (for tests).
///
/// Why: Same testability rationale as `installed_message`.
///
/// What: Returns the manual-install hint string.
///
/// Test: `tests::no_cargo_hint_contains_install_cmd`.
pub fn no_cargo_hint() -> &'static str {
    "No Rust toolchain found on PATH. To update manually, run:\n  \
     cargo install trusty-installer --locked"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: The restart hint must include the version and the "Restart to apply" phrase.
    /// What: Calls `installed_message` with a synthetic version and checks both.
    /// Test: This is the test.
    #[test]
    fn outcome_installed_message() {
        let msg = installed_message("1.2.3");
        assert!(msg.contains("1.2.3"), "should contain version");
        assert!(
            msg.contains("Restart to apply"),
            "should contain restart hint"
        );
    }

    /// Why: #5518 — `tctl self-update` used to print a checksum mismatch as
    /// `prebuilt unavailable: …` at INFO level and then quietly build from
    /// source, exiting 0. The operator saw a slow update, not a warning.
    /// What: Feeds a mismatch to `next_step`; asserts it aborts (never the
    /// cargo branch) and that the text it hands the narrator names the
    /// condition and both digests.
    /// Test: This is the test.
    #[test]
    fn a_checksum_mismatch_aborts_self_update_without_a_cargo_fallback() {
        let outcome = Outcome::ChecksumMismatch(crate::download::ChecksumMismatch {
            crate_name: "trusty-installer".to_owned(),
            version: "0.8.0".to_owned(),
            archive: "trusty-installer-0.8.0.tar.gz".to_owned(),
            url: "https://example.invalid/asset.tar.gz".to_owned(),
            expected: "a".repeat(64),
            actual: "b".repeat(64),
        });

        let Next::Abort(msg) = next_step(outcome) else {
            panic!("a failed checksum must never route into `cargo install`")
        };
        assert!(msg.contains("checksum mismatch"), "{msg}");
        assert!(msg.contains(&"a".repeat(64)), "{msg}");
        assert!(msg.contains(&"b".repeat(64)), "{msg}");
        assert!(
            !msg.contains("prebuilt unavailable"),
            "must not read as a routine absence: {msg}"
        );
    }

    /// Why (#5807): placing a file is not evidence that the tool it stands for
    /// works. `next_step` used to answer `Outcome::Installed` with a terminal
    /// `Next::Done("trusty-installer updated to X. Restart to apply.")`, so a
    /// self-update reported success for a binary nothing had run — the same
    /// failure shape `install_one`'s health gate exists to catch. Against that
    /// code this test read `!matches!(…, Next::Done(_))` and failed; `Done` is
    /// gone now, because a variant that reports an update without a probe is
    /// the defect itself.
    /// What: Asserts an installed prebuilt routes to the health gate rather
    /// than to any verdict. `health_gate_verdict` is the only producer of a
    /// success message, and it runs the binary first.
    /// Test: This is the test.
    #[test]
    fn an_installed_prebuilt_is_not_reported_done_before_it_is_health_gated() {
        let outcome = Outcome::Installed {
            paths: vec![PathBuf::from("/nonexistent/bin/trusty-installer")],
            version: "0.8.0".to_owned(),
        };
        assert!(
            matches!(next_step(outcome), Next::Verify { .. }),
            "self-update must not report success before health-gating the \
             binary it just placed (#5807)"
        );
    }

    /// Why (#5807): a `--version` that cannot run at all is the loudest form of
    /// "placed but not working"; it must abort, never narrate an update.
    /// What: Feeds a probe error to `health_gate_verdict`; asserts the message
    /// names the path and does not read as a completed update.
    /// Test: This is the test.
    #[test]
    fn a_binary_that_fails_its_health_check_aborts_the_self_update() {
        let path = PathBuf::from("/opt/bin/trusty-installer");
        let msg = health_gate_verdict(&path, "0.8.0", Err("exec format error".to_owned()))
            .expect_err("a failed health check must abort");
        assert!(msg.contains("/opt/bin/trusty-installer"), "{msg}");
        assert!(msg.contains("exec format error"), "{msg}");
        assert!(
            !msg.contains("Restart to apply"),
            "must not read as done: {msg}"
        );
    }

    /// Why (#5807): the health check passing is not enough on its own — a
    /// pre-existing file at the destination can run and report another version,
    /// which proves the probed binary is not the one just placed.
    /// What: Feeds a `--version` line naming a different version; asserts the
    /// abort names both versions.
    /// Test: This is the test.
    #[test]
    fn a_version_mismatch_after_placement_aborts_the_self_update() {
        let path = PathBuf::from("/opt/bin/trusty-installer");
        let msg = health_gate_verdict(&path, "0.8.0", Ok("trusty-installer 0.7.1".to_owned()))
            .expect_err("a version mismatch must abort");
        assert!(msg.contains("0.8.0"), "{msg}");
        assert!(msg.contains("0.7.1"), "{msg}");
        assert!(
            !msg.contains("Restart to apply"),
            "must not read as done: {msg}"
        );
    }

    /// Why (#5807): the gate must still let a genuine update through.
    /// What: Feeds a matching `--version` line; asserts the restart hint.
    /// Test: This is the test.
    #[test]
    fn a_verified_binary_reports_the_update() {
        let path = PathBuf::from("/opt/bin/trusty-installer");
        let msg = health_gate_verdict(&path, "0.8.0", Ok("trusty-installer 0.8.0".to_owned()))
            .expect("a matching version must report success");
        assert_eq!(msg, installed_message("0.8.0"));
    }

    /// Why: The abort must be specific to a failed checksum — a 404 on an
    /// unbuilt platform is still a routine fallback.
    /// What: Feeds a `Fallback` to `next_step`; asserts the cargo branch.
    /// Test: This is the test.
    #[test]
    fn an_absent_prebuilt_still_falls_back_to_cargo() {
        let outcome = Outcome::Fallback {
            reason: "prebuilt binaries are not available for x86_64-freebsd".to_owned(),
            failure: None,
        };
        assert!(matches!(next_step(outcome), Next::CargoFallback(_)));
    }

    /// Why: When cargo is absent, the fallback must give an actionable manual hint.
    /// What: Asserts the hint string contains `cargo install trusty-installer`.
    /// Test: This is the test.
    #[test]
    fn no_cargo_hint_contains_install_cmd() {
        let hint = no_cargo_hint();
        assert!(hint.contains("cargo install trusty-installer"));
    }

    /// Why: `resolve_install_dir` must always return a non-empty path.
    /// What: Calls it and asserts the result is non-empty.
    /// Test: This is the test.
    #[test]
    fn resolve_install_dir_returns_path() {
        let p = resolve_install_dir();
        assert!(!p.as_os_str().is_empty());
    }

    /// Why (#5777, Phase 3 of #4964): self-update must place into the ONE
    /// canonical destination, not wherever the running copy happens to live —
    /// the `current_exe().parent()` rule is what kept a stray `~/.local/bin`
    /// copy refreshing itself forever. This test FAILS against the pre-#5777
    /// resolver whenever the test binary does not live in the cargo bin dir
    /// (it lives under `target/`, so it never does).
    /// What: with a resolvable canonical dir, `resolve_install_dir` returns
    /// it. Pinning equality with the canonical dir IS the whole contract; a
    /// separate not-`current_exe().parent()` assertion is either implied by
    /// it or wrong — a CI host may legitimately run tooling FROM the cargo
    /// bin dir, where the two coincide — so none is made (#5778 review).
    #[test]
    fn resolve_install_dir_is_canonical_not_current_exe_parent() {
        let Some(canonical) = crate::download::default_install_dir() else {
            return; // no home/CARGO_HOME in this environment — fallback path
        };
        assert_eq!(
            resolve_install_dir(),
            canonical,
            "self-update must target the canonical cargo bin dir (#5777)"
        );
    }

    /// Why: A writable directory must yield `WriteProbe::Writable` so the up-front
    ///      check in `run()` does not block installs into user-owned directories.
    /// What: Creates a temp dir (always writable by the process owner), calls
    ///       `probe_install_dir`, asserts `Writable`.
    /// Test: This is the test.
    #[test]
    fn probe_writable_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            matches!(probe_install_dir(dir.path()), WriteProbe::Writable),
            "temp dir must be Writable"
        );
    }

    /// Why: A read-only directory must yield `WriteProbe::PermissionDenied` so
    ///      `run()` aborts with an actionable error before attempting any download.
    /// What: Creates a temp dir, removes write permission (0o555), calls
    ///       `probe_install_dir`, asserts `PermissionDenied`. Restores permissions
    ///       before asserting so temp-dir cleanup succeeds.
    /// Test: This is the test. Unix-only — Windows read-only-dir semantics differ.
    #[test]
    #[cfg(unix)]
    fn probe_nonwritable_dir_is_permission_denied() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ro = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(dir.path(), ro).unwrap();
        let result = probe_install_dir(dir.path());
        // Restore before asserting so tempdir cleanup does not fail.
        let rw = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(dir.path(), rw).unwrap();
        assert!(
            matches!(result, WriteProbe::PermissionDenied),
            "read-only dir must yield PermissionDenied"
        );
    }

    /// Why: A transient / non-permission I/O error must NOT hard-abort the
    ///      self-update — it must fall through so the prebuilt-attempt and cargo-
    ///      fallback paths can still succeed. This guards against the behavioral
    ///      regression where ENOSPC or a missing path caused an unnecessary abort.
    /// What: Probes a nonexistent path; the OS returns `NotFound` (not
    ///       `PermissionDenied`). Asserts `WriteProbe::Other` is returned,
    ///       which the `run()` match arm falls through rather than aborting.
    /// Test: This is the test.
    #[test]
    fn probe_nonexistent_dir_is_other_not_permission_denied() {
        let result = probe_install_dir(std::path::Path::new("/nonexistent/path/that/cannot/exist"));
        assert!(
            matches!(result, WriteProbe::Other(_)),
            "nonexistent path must yield WriteProbe::Other, not PermissionDenied"
        );
    }

    /// Why: `classify_probe_error` must map `PermissionDenied` → abort, so the
    ///      pure classification logic is verifiable without a read-only directory.
    /// What: Constructs a synthetic `PermissionDenied` error, calls
    ///       `classify_probe_error`, asserts `WriteProbe::PermissionDenied`.
    /// Test: This is the test.
    #[test]
    fn classify_permission_denied_aborts() {
        let e = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        assert!(matches!(
            classify_probe_error(e),
            WriteProbe::PermissionDenied
        ));
    }

    /// Why: `StorageFull` (ENOSPC) predicts that the subsequent prebuilt write and
    ///      cargo install into the SAME directory will also fail, so falling through
    ///      wastes work. The classifier must map it to an abort variant.
    /// What: Constructs a synthetic `StorageFull` error, calls `classify_probe_error`,
    ///       asserts `WriteProbe::StorageFull`.
    /// Test: This is the test (does NOT fill a real disk).
    #[test]
    fn classify_storage_full_aborts() {
        let e = std::io::Error::new(std::io::ErrorKind::StorageFull, "no space");
        assert!(matches!(classify_probe_error(e), WriteProbe::StorageFull));
    }

    /// Why: `ReadOnlyFilesystem` (EROFS) predicts the same write-failure as
    ///      StorageFull and PermissionDenied; the classifier must abort, not fall through.
    /// What: Constructs a synthetic `ReadOnlyFilesystem` error, calls
    ///       `classify_probe_error`, asserts `WriteProbe::ReadOnlyFilesystem`.
    /// Test: This is the test (does NOT need a real RO mount).
    #[test]
    fn classify_read_only_filesystem_aborts() {
        let e = std::io::Error::new(std::io::ErrorKind::ReadOnlyFilesystem, "ro");
        assert!(matches!(
            classify_probe_error(e),
            WriteProbe::ReadOnlyFilesystem
        ));
    }

    /// Why: Transient errors (e.g. `Interrupted`) must NOT abort the self-update;
    ///      they must fall through so the prebuilt/cargo path can still succeed.
    /// What: Constructs a synthetic `Interrupted` error, calls `classify_probe_error`,
    ///       asserts `WriteProbe::Other` (fall-through decision).
    /// Test: This is the test.
    #[test]
    fn classify_interrupted_is_other() {
        let e = std::io::Error::new(std::io::ErrorKind::Interrupted, "signal");
        assert!(matches!(classify_probe_error(e), WriteProbe::Other(_)));
    }

    /// Why: The storage-full error must name the directory so the user knows
    ///      exactly where free space is needed.
    /// What: Calls `storage_full_error` with a synthetic path; asserts the path appears.
    /// Test: This is the test.
    #[test]
    fn storage_full_error_names_path() {
        let path = PathBuf::from("/usr/local/bin");
        let msg = storage_full_error(&path);
        assert!(msg.contains("/usr/local/bin"), "error must name the dir");
    }

    /// Why: The read-only filesystem error must name the directory and suggest a fix.
    /// What: Calls `read_only_fs_error` with a synthetic path; asserts both.
    /// Test: This is the test.
    #[test]
    fn read_only_fs_error_names_path() {
        let path = PathBuf::from("/usr/local/bin");
        let msg = read_only_fs_error(&path);
        assert!(msg.contains("/usr/local/bin"), "error must name the dir");
        assert!(msg.contains("read-only"), "error must mention read-only");
    }

    /// Why: The unwritable-dir error must name the directory so the user knows
    ///      exactly which path requires elevated permissions.
    /// What: Calls `unwritable_dir_error` with a synthetic path; asserts both the
    ///       path and a fix hint appear.
    /// Test: This is the test.
    #[test]
    fn unwritable_dir_error_names_path() {
        let path = PathBuf::from("/usr/local/bin");
        let msg = unwritable_dir_error(&path);
        assert!(msg.contains("/usr/local/bin"), "error must name the dir");
        assert!(msg.contains("cargo install"), "error must suggest fix");
    }

    /// Why: When cargo installs to a DIFFERENT directory than the original binary,
    ///      the success message must warn the user that the binary they normally
    ///      run was NOT replaced (core of the misleading-success fix).
    /// What: Calls `cargo_updated_message` with two different paths; asserts both
    ///       appear and the WARNING keyword + "NOT replaced" phrase are present.
    /// Test: This is the test.
    #[test]
    fn cargo_updated_different_dir() {
        let original = PathBuf::from("/usr/local/bin");
        let cargo = PathBuf::from("/home/user/.cargo/bin");
        let msg = cargo_updated_message(Some(&cargo), &original);
        assert!(msg.contains("/usr/local/bin"), "must name original dir");
        assert!(msg.contains("/home/user/.cargo/bin"), "must name cargo dir");
        assert!(msg.contains("WARNING"), "must include WARNING");
        assert!(msg.contains("NOT replaced"), "must state what was not done");
    }

    /// Why: When cargo installs to the SAME directory as the original binary, no
    ///      warning is needed — the update is truthfully complete.
    /// What: Calls `cargo_updated_message` with identical paths; asserts no WARNING.
    /// Test: This is the test.
    #[test]
    fn cargo_updated_same_dir() {
        let dir = PathBuf::from("/usr/local/bin");
        let msg = cargo_updated_message(Some(&dir), &dir);
        assert!(!msg.contains("WARNING"), "same dir must not warn");
        assert!(
            msg.contains("Restart to apply"),
            "must contain restart hint"
        );
    }

    /// Why: When `cargo_install_dir()` returns `None` (no home dir), the fallback
    ///      message must be the plain success message, not a spurious warning.
    /// What: Calls `cargo_updated_message(None, ...)` and asserts no WARNING.
    /// Test: This is the test.
    #[test]
    fn cargo_updated_none_dir() {
        let original = PathBuf::from("/usr/local/bin");
        let msg = cargo_updated_message(None, &original);
        assert!(!msg.contains("WARNING"), "None cargo dir must not warn");
        assert!(msg.contains("Restart to apply"));
    }

    /// Why: `cargo_install_dir()` must return a path ending in `bin`, consistent
    ///      with where `cargo install` places binaries, so the comparison in
    ///      `cargo_updated_message` is meaningful.
    /// What: Calls `cargo_install_dir()` and asserts the last component is `bin`.
    /// Test: This is the test.
    #[test]
    fn cargo_install_dir_ends_in_bin() {
        if let Some(p) = cargo_install_dir() {
            assert_eq!(
                p.file_name().and_then(|n| n.to_str()),
                Some("bin"),
                "cargo install dir must end in `bin`, got `{}`",
                p.display()
            );
        }
        // If None (no home dir), there is nothing to assert.
    }
}

// #14085: self-update never places a build older than the installer's floor.
#[cfg(all(test, unix))]
#[path = "self_update_floor_tests.rs"]
mod floor_tests;
