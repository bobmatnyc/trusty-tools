//! One member's `tctl upgrade`, with its place and cargo step injected.
//!
//! Why: moved out of `upgrade.rs` to keep it under the SLOC cap (#14085); a
//! test drives the same placement without the network or a real cargo.
//! What: [`upgrade_one_in`] places the prebuilt or runs the cargo step, checks
//! what landed, and hands it to `finish_member`; [`upgrade_via_cargo`] is its
//! cargo branch.
//! Test: `upgrade_tests.rs`.

use super::upgrade_finish::finish_member;
use super::upgrade_verify::{placed_state_error, verify_applied};
use super::{Signer, UpdateCandidate, UpgradeDetail};
use crate::download::installer_floor::{InstallPlace, InstallerFloor, INSTALLER};
use crate::download::{self, version_guard, Outcome};

/// [`super::upgrade_one`] with its place and cargo step injected (#14085).
///
/// What: see [`super::upgrade_one`]. #14085: for the installer, both branches
/// are guarded by an [`InstallerFloor`] read here, whatever the listing said;
/// an unreadable installed build is an error before any request.
/// Test: `tests::an_upgrade_never_replaces_a_newer_installer_at_tctl`,
/// `tests::an_upgrade_that_cannot_prove_the_version_writes_nothing`,
/// `tests::a_final_release_still_upgrades_its_own_candidate_at_tctl`.
pub(super) async fn upgrade_one_in<F>(
    c: &UpdateCandidate,
    path_env: &std::ffi::OsStr,
    signer: &mut Signer,
    place: &InstallPlace<'_>,
    cargo_step: impl FnOnce(Option<String>) -> F,
) -> anyhow::Result<UpgradeDetail>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let install_dir = place.install_dir;
    // #14085: the listing's version can come from another copy, so the floor is
    // read at the paths this upgrade writes to.
    let floor = if c.crate_name == INSTALLER {
        Some(InstallerFloor::read(place).await?)
    } else {
        None
    };
    let least = floor.as_ref().map(|f| &f.build);

    // #8642: the installed version is the floor — a prebuilt that would not
    // advance it falls back before anything is placed.
    let outcome = download::try_install_prebuilt_guarded_at(
        &download::http_client(),
        &place.endpoints.for_crate(&c.crate_name),
        &c.crate_name,
        install_dir,
        least.map_or(c.installed.as_deref(), |b| Some(b.version.as_str())),
        least,
    )
    .await;

    match outcome {
        Outcome::Installed { paths, version } => {
            tracing::info!(crate_name = %c.crate_name, %version, "upgraded from prebuilt");
            // #3554: health-gate the CONCRETE just-placed binary — the
            // exact path `download::try_install_prebuilt` reports having
            // written — never a name re-resolved afterward (mirrors
            // `install::install_one`'s fix for the same bug class). #4964
            // extends this to the daemon branch, which used to health-gate by
            // NAME inside `upgrade_and_restart`.
            let bin_path = paths
                .iter()
                .find(|p| p.file_name().and_then(|f| f.to_str()) == Some(c.binary.as_str()))
                .cloned()
                .unwrap_or_else(|| install_dir.join(&c.binary));
            // #6231: this process just wrote the file — retry an ETXTBSY exec.
            let reported = crate::download::fresh_exec::probe_fresh_binary(&bin_path).await?;
            // #8642: the placed binary must report the tag's version and advance.
            // #4964: no `cargo install` on this branch — only activation.
            let applied = verify_applied(c, Some(&version), &reported)
                .map_err(|e| placed_state_error(e, &bin_path, &reported))?;
            // #12470: the CLI alone is not a working trusty-summarizer.
            download::verify_companions(&c.crate_name, &bin_path).await?;
            finish_member(c, applied, bin_path, path_env, signer).await
        }
        // #5518: verification failed — abort this candidate instead of
        // upgrading it from source. `apply_all`'s Err arm already renders this
        // via `narr.error` and sets `ok: false`, so the mismatch reaches both
        // the terminal and the exit code.
        Outcome::ChecksumMismatch(mismatch) => Err(anyhow::Error::new(mismatch)),
        // #9974: binaries placed, cargo's launcher record not taken over.
        Outcome::CargoRecord(e) => Err(anyhow::Error::new(e)),
        // #14085: only the installer passes the no-downgrade guard; terminal.
        Outcome::Refused(e) => Err(anyhow::Error::new(match &floor {
            Some(floor) => floor.explain(e),
            None => e,
        })),
        Outcome::Fallback { reason, .. } => {
            tracing::info!(crate_name = %c.crate_name, %reason, "prebuilt unavailable; using cargo install");
            // #14085: `cargo install` places crates.io's newest — same floor.
            if let Some(floor) = &floor {
                version_guard::guard_cargo_fallback(
                    place.crates_io_api,
                    INSTALLER,
                    Some(&floor.build),
                )
                .await
                .map_err(|e| floor.explain(e))?;
            }
            let bin_path = place.cargo_bin_dir.join(&c.binary);
            let applied = upgrade_via_cargo(c, &bin_path, cargo_step(None)).await?;
            finish_member(c, applied, bin_path, path_env, signer).await
        }
    }
}

/// The cargo-fallback branch of [`upgrade_one_in`]: run `cargo_step`, then check
/// the binary it placed at `bin_path`.
///
/// Why (#12470): the step is injected so a test can stand in a `cargo install`
/// that succeeds without running cargo.
/// What: awaits `cargo_step`, probes `bin_path` with `--version`, requires
/// that version to advance the install (#8642), then runs
/// [`crate::download::verify_companions`]. Returns the applied version.
/// Test: `tests::a_cli_only_cargo_fallback_fails_the_upgrade_naming_the_converter`.
pub(super) async fn upgrade_via_cargo(
    c: &UpdateCandidate,
    bin_path: &std::path::Path,
    cargo_step: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<String> {
    cargo_step.await?;
    let reported = trusty_common::update::verify_installed_binary_at_path(bin_path).await?;
    // #8642: cargo could not advance it either → an error, not "ok".
    let applied = verify_applied(c, None, &reported)
        .map_err(|e| placed_state_error(e, bin_path, &reported))?;
    // #12470: `cargo install trusty-summarizer` builds the CLI only.
    crate::download::verify_companions(&c.crate_name, bin_path).await?;
    Ok(applied)
}
