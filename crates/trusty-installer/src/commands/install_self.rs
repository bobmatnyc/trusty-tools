//! The running installer as a member of its own bulk install (#14016).
//!
//! Why: `tctl install` installs trusty-installer last (#5805) and resolves it
//! to the newest STABLE release. A prerelease installer that install.sh placed
//! for `TRUSTY_VERSION=0.19.0-rc.2` is newer than that release, so the
//! no-downgrade guard (#10584) refused to replace it and the run exited 2. And
//! once a stable release newer than the pin exists, the install would replace
//! the pinned installer with it.
//! What: [`SelfPin`] decides when the build already at the destination is the
//! running installer and stays in place: before any fetch, when the pin names
//! the running version; and after a `NewerInstalled` refusal whose installed
//! build is the running one. Nothing is written in either case. Every other
//! member, every other refusal and every other installed build keeps its
//! existing path, so the guard still refuses everything else. The build found
//! at the destination is `InstallerFloor::installed`, so an rc only at `tctl`
//! is seen too (#14085).
//! Test: `an_rc_installer_keeps_itself_over_an_older_stable_release`,
//! `a_pinned_install_keeps_the_running_installer_over_a_newer_stable_release`,
//! `settle_keeps_every_other_refusal` (sibling `install_self_tests.rs`).

use crate::download::installer_floor::INSTALLER;
use crate::download::version_guard::{DowngradeRefusal, InstalledBuild};

use super::install_member::InstalledBinary;

/// The crate whose running build this module keeps.
pub(super) const SELF_CRATE: &str = INSTALLER;

/// The variable install.sh sets to the installer version it placed.
pub(super) const PIN_ENV: &str = "TRUSTY_VERSION";

/// The running installer's version and the version the install was pinned to.
///
/// Why: both decisions compare the installed build against these two values;
/// holding them in one value lets a test supply them instead of the process.
/// What: `running` is this build's version; `pin` is the normalised
/// `TRUSTY_VERSION`, `None` when unset or not a semver version.
/// Test: `install_self_tests::a_pin_is_normalised_or_dropped`.
#[derive(Clone, Debug)]
pub(super) struct SelfPin {
    running: String,
    pin: Option<String>,
}

impl SelfPin {
    /// This process: its own version and `TRUSTY_VERSION` from the environment.
    pub(super) fn from_env() -> Self {
        let pin = std::env::var(PIN_ENV).ok();
        Self::new(env!("CARGO_PKG_VERSION"), pin.as_deref())
    }

    /// A pin for `running`, with `pin` normalised as install.sh does.
    ///
    /// What: strips a `trusty-installer-v` or `v` prefix; a value that is not
    /// then a semver version is dropped, which leaves only the guarded path.
    pub(super) fn new(running: &str, pin: Option<&str>) -> Self {
        let pin = pin.and_then(|raw| {
            let v = raw.trim();
            let v = v.strip_prefix("trusty-installer-v").unwrap_or(v);
            let v = v.strip_prefix('v').unwrap_or(v);
            semver::Version::parse(v).ok().map(|_| v.to_owned())
        });
        Self {
            running: running.to_owned(),
            pin,
        }
    }

    /// The running installer's version.
    pub(super) fn running(&self) -> &str {
        &self.running
    }

    /// Whether `have` is the running installer's own build.
    fn is_running(&self, crate_name: &str, have: &InstalledBuild) -> bool {
        crate_name == SELF_CRATE && same_version(&have.version, &self.running)
    }

    /// The kept build when the pin names the running installer, before any fetch.
    ///
    /// Why: with a pin, the version to keep is known before the release list is
    /// read, so a newer stable release cannot replace the pinned installer.
    /// What: `Some` iff `crate_name` is trusty-installer, the destination holds
    /// the running version, and the pin names that same version.
    /// Test: `install_self_tests::a_pinned_install_keeps_the_running_installer_over_a_newer_stable_release`,
    /// `install_self_tests::keep_pinned_needs_the_installer_its_version_and_a_matching_pin`.
    pub(super) fn keep_pinned(
        &self,
        crate_name: &str,
        have: Option<&InstalledBuild>,
    ) -> Option<InstalledBinary> {
        let have = have?;
        let pin = self.pin.as_deref()?;
        (self.is_running(crate_name, have) && same_version(pin, &self.running)).then(|| kept(have))
    }

    /// `result`, or the kept build when it refused to replace the running installer.
    ///
    /// Why: unpinned, `tctl install` from an installer newer than every stable
    /// release resolves an older release and the guard refuses it. The build it
    /// refused to replace is the one doing the install, so keeping it is the
    /// right end state, not a failure.
    /// What: an `Err` whose chain carries `DowngradeRefusal::NewerInstalled` for
    /// `have`'s path, where `have` is the running installer, becomes `Ok` with
    /// `have` unchanged. Any other result is returned as it is.
    /// Test: `install_self_tests::an_rc_installer_keeps_itself_over_an_older_stable_release`,
    /// `install_self_tests::settle_keeps_every_other_refusal`.
    pub(super) fn settle(
        &self,
        crate_name: &str,
        have: Option<&InstalledBuild>,
        result: anyhow::Result<InstalledBinary>,
    ) -> anyhow::Result<InstalledBinary> {
        let (Err(e), Some(have)) = (&result, have) else {
            return result;
        };
        if !self.is_running(crate_name, have) {
            return result;
        }
        let refused_over_running = e.chain().any(|c| {
            matches!(
                c.downcast_ref::<DowngradeRefusal>(),
                Some(DowngradeRefusal::NewerInstalled { installed, path, .. })
                    if *path == have.path && same_version(installed, &self.running)
            )
        });
        if !refused_over_running {
            return result;
        }
        tracing::info!(
            version = %have.version,
            path = %have.path.display(),
            "kept the running trusty-installer; the newest release is older"
        );
        Ok(kept(have))
    }
}

/// Whether two versions are equal by semver precedence; unparseable is unequal.
fn same_version(a: &str, b: &str) -> bool {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a.cmp_precedence(&b).is_eq(),
        _ => false,
    }
}

/// The install result for a build left in place.
fn kept(have: &InstalledBuild) -> InstalledBinary {
    InstalledBinary {
        path: have.path.clone(),
        version: have.version.clone(),
        existed_before: true,
        previous: Some(have.version.clone()),
    }
}

#[cfg(test)]
#[path = "install_self_tests.rs"]
mod tests;
