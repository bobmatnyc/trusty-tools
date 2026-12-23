//! Where an install, upgrade or self-update reads from and writes to (#14085).
//!
//! Why: `tctl install`, `tctl upgrade` and `tctl self-update` each resolved
//! their directories, release endpoints and running version in place, so no
//! test could drive them without the network or the real cargo directory.
//! What: [`InstallPlace`] carries those inputs; [`InstallPlace::production`]
//! is the live value.
//! Test: `install_self_tests.rs`, `self_update_floor_tests.rs`,
//! `upgrade_tests.rs`.

use std::path::Path;

use super::release::EndpointSource;
use super::version_guard;

/// The destinations, endpoints and running version of one placement run.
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
    #[allow(dead_code)] // #14085: read by the installer's floor.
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
