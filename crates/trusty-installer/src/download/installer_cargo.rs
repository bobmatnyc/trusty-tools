//! `cargo install` of the installer at one approved version (#14085).
//!
//! Why: the floor approves a version it reads from the crates.io API, but an
//! unpinned `cargo install` resolves again; a lagging mirror, an offline index
//! or a yank could then place an older build over the running one.
//! What: [`install_approved`] runs an exact `--version` into a private root,
//! checks both binaries there, and only then places them. [`run_approved`] is
//! the whole fallback for `tctl install` and `tctl upgrade`, and
//! [`verify_landed`] checks what a cargo step left behind. Cargo's own record
//! is not written, exactly as for a prebuilt archive.
//! Test: `installer_cargo_tests.rs`; the three commands by
//! `install_self_tests.rs`, `self_update_floor_tests.rs`, `upgrade_tests.rs`.

use std::path::Path;
use std::process::Stdio;

use anyhow::Context;

use super::installer_floor::{InstallPlace, InstallerFloor, INSTALLER};
use super::version_guard::DowngradeRefusal;

/// Install exactly `approved` of the installer into `bin_dir`.
///
/// What: [`install_approved_with`] over the cargo on PATH. `captured` keeps
/// cargo's output off a live terminal display (#3830).
/// Test: `installer_cargo_tests.rs`.
pub(crate) async fn install_approved(
    approved: &str,
    bin_dir: &Path,
    captured: bool,
) -> anyhow::Result<()> {
    install_approved_with(Path::new("cargo"), approved, bin_dir, captured).await
}

/// [`install_approved`] with the cargo program injected.
///
/// # Errors
/// Cargo's failure, including an index without `approved`, or a build that is
/// not `approved`. Both leave every file in `bin_dir` as it was. A placement
/// failure is [`place_both`]'s.
///
/// Test: `installer_cargo_tests::cargo_is_asked_for_exactly_the_approved_version`,
/// `installer_cargo_tests::a_failed_or_wrong_cargo_build_replaces_nothing`.
async fn install_approved_with(
    cargo: &Path,
    approved: &str,
    bin_dir: &Path,
    captured: bool,
) -> anyhow::Result<()> {
    let root = tempfile::tempdir().context("creating a private cargo install root")?;
    let mut cmd = tokio::process::Command::new(cargo);
    cmd.args(["install", INSTALLER, "--version", &format!("={approved}")])
        .args(["--locked", "--root"])
        .arg(root.path());
    if captured {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let label = format!("`cargo install {INSTALLER} --version ={approved} --locked`");
    tracing::info!("running: {label}");
    let out = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {label}"))?
        .wait_with_output()
        .await
        .with_context(|| format!("waiting for {label}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("{label} exited with {}: {}", out.status, stderr.trim());
    }
    let built = root.path().join("bin");
    verify_landed(&built, approved).await?;
    place_both(&built, bin_dir)
}

/// Move both installer binaries from `built` into `bin_dir`.
///
/// What: copies both next to their destination first, so a full disk fails
/// before either name is replaced, then renames each.
///
/// # Errors
/// `PartlyReplaced` when a rename fails after an earlier name was replaced; any
/// other failure replaced nothing.
///
/// Test: `installer_cargo_tests::cargo_is_asked_for_exactly_the_approved_version`,
/// `install_self_tests::a_second_name_that_cannot_be_replaced_is_an_integrity_failure`.
pub(crate) fn place_both(built: &Path, bin_dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(bin_dir)
        .with_context(|| format!("creating install dir {}", bin_dir.display()))?;
    let staging = tempfile::tempdir_in(bin_dir)
        .with_context(|| format!("staging in {}", bin_dir.display()))?;
    let mut staged = Vec::new();
    for name in trusty_common::bin_resolve::installed_binaries(INSTALLER) {
        let copy = super::fetch::stage_binary(built, staging.path(), &name)?
            .with_context(|| format!("cargo built no `{name}`"))?;
        staged.push((copy, bin_dir.join(&name)));
    }
    for (done, (copy, dest)) in staged.into_iter().enumerate() {
        let Err(e) = std::fs::rename(&copy, &dest) else {
            continue;
        };
        if done == 0 {
            return Err(e).with_context(|| format!("replacing {}", dest.display()));
        }
        // #14085: typed, so a bulk install cannot report this as a skip.
        return Err(anyhow::Error::new(DowngradeRefusal::PartlyReplaced {
            crate_name: INSTALLER.to_owned(),
            path: dest,
            reason: e.to_string(),
        }));
    }
    Ok(())
}

/// Require both installer names in `bin_dir` to report `approved`.
///
/// # Errors
/// `WrongVersion` naming the first path that reports another version, or none.
///
/// Test: `install_self_tests::an_install_that_lands_another_version_is_an_integrity_failure`.
pub(crate) async fn verify_landed(bin_dir: &Path, approved: &str) -> Result<(), DowngradeRefusal> {
    for name in trusty_common::bin_resolve::installed_binaries(INSTALLER) {
        let path = bin_dir.join(name);
        // #6231: the file may be fresh from this process — retry an ETXTBSY.
        let reported = match super::fresh_exec::probe_fresh_binary(&path).await {
            Ok(line) => crate::commands::update_engine::extract_version_from_line(&line)
                .unwrap_or_else(|| format!("{line:?}")),
            Err(e) => format!("no version ({e})"),
        };
        if reported != approved {
            return Err(DowngradeRefusal::WrongVersion {
                crate_name: INSTALLER.to_owned(),
                path,
                reported,
                approved: approved.to_owned(),
            });
        }
    }
    Ok(())
}

/// The installer's cargo fallback: approve a version, install it, check it.
///
/// Why: the step must receive the version the floor approved, never re-derive
/// it; with no approved version there is no step.
/// What: [`InstallerFloor::approve_cargo`] on a floor read here, because a
/// failed archive may have replaced one name already; then `cargo_step` with
/// that version, then [`verify_landed`] at `place.cargo_bin_dir`.
/// Test: `install_self_tests::the_approved_version_reaches_the_cargo_step_of_an_install`,
/// `install_self_tests::a_half_placed_archive_is_not_replaced_by_an_older_crates_io_release`,
/// `tests::an_upgrade_by_cargo_places_only_the_approved_version`.
pub(crate) async fn run_approved<F>(
    place: &InstallPlace<'_>,
    cargo_step: impl FnOnce(Option<String>) -> F,
) -> anyhow::Result<()>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let floor = InstallerFloor::read(place).await?;
    let approved = floor.approve_cargo(place.crates_io_api).await?;
    cargo_step(Some(approved.clone())).await?;
    verify_landed(place.cargo_bin_dir, &approved).await?;
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "installer_cargo_tests.rs"]
mod installer_cargo_tests;
