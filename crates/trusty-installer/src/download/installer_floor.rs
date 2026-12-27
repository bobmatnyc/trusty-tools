//! The version the installer must never be replaced below (#14085).
//!
//! Why: trusty-installer ships two names, `trusty-installer` and `tctl`. The
//! no-downgrade guard (#10584) read only the first, so a release candidate at
//! `tctl` was invisible and an older stable release replaced both names.
//! What: [`InstallPlace`] says where a run writes and which endpoints it
//! reads; [`InstallerFloor::read`] takes the highest of the running version
//! and every build at either name in both destination directories. `tctl
//! install`, `tctl upgrade` and `tctl self-update` all guard with it. A build
//! that cannot be read is an error, never an older build.
//! Test: `installer_floor_tests.rs`; the three commands by
//! `install_self_tests.rs`, `self_update_floor_tests.rs`, `upgrade_tests.rs`.

use std::path::{Path, PathBuf};

use super::release::EndpointSource;
use super::version_guard::{self, DowngradeRefusal, InstalledBuild};

/// The crate this floor protects, and its primary binary.
pub(crate) const INSTALLER: &str = "trusty-installer";

/// The destinations, endpoints and running version of one placement run.
///
/// Why: a test drives install, upgrade and self-update through these without
/// the network or the real cargo directory.
pub(crate) struct InstallPlace<'a> {
    /// The prebuilt destination directory.
    pub(crate) install_dir: &'a Path,
    /// The directory `cargo install` writes to.
    pub(crate) cargo_bin_dir: &'a Path,
    /// The release endpoints; tests pass a loopback fixture.
    pub(crate) endpoints: EndpointSource<'a>,
    /// The crates.io API root the cargo fallback's guard reads.
    pub(crate) crates_io_api: &'a str,
    /// The version of the installer doing the work.
    pub(crate) running: &'a str,
}

impl<'a> InstallPlace<'a> {
    /// The live endpoints and this build's version, writing to the given dirs.
    pub(crate) fn production(install_dir: &'a Path, cargo_bin_dir: &'a Path) -> Self {
        Self {
            install_dir,
            cargo_bin_dir,
            endpoints: EndpointSource::PerCrate,
            crates_io_api: version_guard::CRATES_IO_API,
            running: env!("CARGO_PKG_VERSION"),
        }
    }
}

/// The installed and running installer builds, reduced to one lower bound.
#[derive(Debug)]
pub(crate) struct InstallerFloor {
    /// The highest build at a destination, `None` when none exists.
    pub(crate) installed: Option<InstalledBuild>,
    /// The highest of `installed` and the running build.
    pub(crate) build: InstalledBuild,
    /// Whether `build` is the running version.
    is_running: bool,
}

impl InstallerFloor {
    /// Read every installer build `place` could overwrite, and the running one.
    ///
    /// # Postconditions
    /// On `Ok`, no build at a destination and not the running version is newer
    /// than `build`. On a tie `build` is the installed one.
    ///
    /// # Errors
    /// `UnreadableInstalled` when a destination exists, or may exist, and its
    /// version cannot be read (fail closed); a dangling link counts as one.
    ///
    /// Test: `install_self_tests::an_unreadable_tctl_fails_the_install_and_writes_nothing`,
    /// `install_self_tests::a_running_rc_outside_the_destination_writes_nothing_and_says_so`.
    pub(crate) async fn read(place: &InstallPlace<'_>) -> Result<Self, DowngradeRefusal> {
        let paths: Vec<PathBuf> = trusty_common::bin_resolve::installed_binaries(INSTALLER)
            .iter()
            .flat_map(|name| [place.install_dir.join(name), place.cargo_bin_dir.join(name)])
            .collect();
        for path in &paths {
            require_readable_or_absent(path)?;
        }
        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let installed = version_guard::probe_installed_build(INSTALLER, &refs).await?;
        let running = InstalledBuild {
            path: std::env::current_exe().unwrap_or_else(|_| PathBuf::from(INSTALLER)),
            version: place.running.to_owned(),
        };
        let build = match &installed {
            None => running,
            Some(have) => {
                match version_guard::check_no_downgrade(INSTALLER, &running, &have.version) {
                    Ok(()) => have.clone(),
                    Err(DowngradeRefusal::NewerInstalled { .. }) => running,
                    Err(e) => return Err(e),
                }
            }
        };
        let is_running =
            version_guard::check_no_downgrade(INSTALLER, &build, place.running).is_ok();
        Ok(Self {
            installed,
            build,
            is_running,
        })
    }

    /// `refusal`, naming the running build when that is what set the floor.
    ///
    /// Why: `NewerInstalled` tells the operator to remove the installed file;
    /// that advice is wrong when no installed file is the newer build.
    pub(crate) fn explain(&self, refusal: DowngradeRefusal) -> DowngradeRefusal {
        match refusal {
            DowngradeRefusal::NewerInstalled {
                crate_name,
                installed,
                target,
                ..
            } if self.installed.as_ref() != Some(&self.build) => DowngradeRefusal::RunningNewer {
                crate_name,
                running: installed,
                target,
            },
            other => other,
        }
    }

    /// The version crates.io offers, once it is known not to be below the floor.
    ///
    /// # Errors
    /// The guard's refusal, through [`Self::explain`]. An unknown version is
    /// `UnknownTarget`, so no cargo step can run without an approved one.
    ///
    /// Test: `install_self_tests::unreachable_sources_run_no_cargo_install_over_the_floor`,
    /// `install_self_tests::the_cargo_fallback_obeys_the_floor_at_tctl`.
    pub(crate) async fn approve_cargo(
        &self,
        crates_io_api: &str,
    ) -> Result<String, DowngradeRefusal> {
        version_guard::approve_crates_io(crates_io_api, INSTALLER, &self.build)
            .await
            .map_err(|e| self.explain(e))
    }

    /// The message for keeping the running build, when `refusal` means that.
    ///
    /// What: `Some` only when the refused target is older than the floor and
    /// the floor is the running version; a newer foreign build, an unreadable
    /// one and an unknown target are `None` and stay failures.
    /// Test: `floor_tests::a_self_update_keeps_a_running_rc_at_tctl`,
    /// `floor_tests::a_self_update_that_cannot_prove_the_version_writes_nothing`.
    pub(crate) fn kept_message(&self, refusal: &DowngradeRefusal) -> Option<String> {
        match refusal {
            DowngradeRefusal::NewerInstalled { target, .. }
            | DowngradeRefusal::RunningNewer { target, .. }
                if self.is_running =>
            {
                Some(format!(
                    "kept {INSTALLER} {}: the newest release, {target}, is older; nothing was \
                     written",
                    self.build.version
                ))
            }
            _ => None,
        }
    }
}

/// Refuse a path that exists, or may exist, but that `exists()` reads as absent.
///
/// Why: `probe_installed_build` skips a path `Path::exists` denies, which a
/// dangling link and an unsearchable directory both are.
fn require_readable_or_absent(path: &Path) -> Result<(), DowngradeRefusal> {
    let reason = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => e.to_string(),
        Ok(_) => match path.metadata() {
            Ok(_) => return Ok(()),
            Err(e) => e.to_string(),
        },
    };
    Err(DowngradeRefusal::UnreadableInstalled {
        crate_name: INSTALLER.to_owned(),
        path: path.to_path_buf(),
        reason,
    })
}

#[cfg(all(test, unix))]
#[path = "installer_floor_tests.rs"]
mod installer_floor_tests;
