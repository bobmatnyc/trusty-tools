//! trusty-mpm's install paths, resolved read-only for the user tier (#12707).
//!
//! Why: tcode must see the user-level agents and skills trusty-mpm deploys
//! into its managed config folder. Outside a tm session tcode reads MPM's
//! config only (owner ruling D3g, #12779): a Claude Code user dir joins the
//! tier only when `CLAUDE_CONFIG_DIR` or the install file's
//! `claude_config_dir` names one, never by an implicit `~/.claude` default.
//! Both locations resolve through the same `trusty_common::install_paths`
//! chain trusty-mpm uses, never a second copy of that chain.
//! What: [`MpmPaths`] holds the optional Claude user dir, the MPM config
//! folder and the MPM home; [`MpmPaths::resolve_with`] is the hermetic form,
//! [`install_process_user_tier`] resolves once per process for the binary, and
//! [`user_tier_dirs`] answers the ordered user-tier directories for one entry.
//! Nothing in this module writes; every path it names is an input only.
//! Test: `paths::mpm_tests::*`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use trusty_common::install_paths::{InstallPaths, InstallPathsError, PathOverrides};

/// trusty-mpm's directory under `<config_dir>/.trusty-tools`.
///
/// Why: `trusty_common::crate_config` keys every crate's tree by crate name.
/// What: `"trusty-mpm"`. Mirrors `trusty_mpm::core::trusty_tools_config::CRATE_NAME`.
pub const MPM_CRATE_DIR: &str = "trusty-mpm";

/// trusty-mpm's managed Claude config folder under its crate tree.
///
/// Why: trusty-mpm deploys its agents and skills there (`deploy_agents_and_skills`).
/// What: `"claude-config"`. Mirrors
/// `trusty_mpm::core::trusty_tools_config::MANAGED_CLAUDE_CONFIG_SUBDIR`;
/// tcode cannot depend on trusty-mpm.
pub const MPM_CONFIG_SUBDIR: &str = "claude-config";

/// The trusty-mpm and Claude Code user-level locations tcode reads.
///
/// Why: one value carries every user-tier root, so the agent and skill lookups
/// apply one order.
/// What: absolute paths; none is created or written by tcode.
/// Test: `paths::mpm_tests::defaults_follow_home`,
/// `paths::mpm_tests::install_file_relocates_every_mpm_path`,
/// `paths::mpm_tests::claude_config_dir_env_is_the_claude_tier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MpmPaths {
    /// Claude Code's user config dir: `CLAUDE_CONFIG_DIR`, else the install
    /// file's `claude_config_dir`, else `None` (no Claude tier, #12779).
    pub claude_user_dir: Option<PathBuf>,
    /// trusty-mpm's managed config folder:
    /// `<config_dir>/.trusty-tools/trusty-mpm/claude-config`.
    pub mpm_config_dir: PathBuf,
    /// trusty-mpm's home: `<config_dir>/.trusty-mpm`.
    pub mpm_home: PathBuf,
}

impl MpmPaths {
    /// Derive the MPM paths from a resolved install.
    ///
    /// What: an unset `claude_config_dir` means no Claude tier.
    /// Test: `paths::mpm_tests::defaults_follow_home`.
    pub fn from_install(install: &InstallPaths) -> Self {
        // #12779 (D3g): no implicit `<home>/.claude`; only an explicit value.
        let claude_user_dir = install.claude_config_dir.as_ref().map(|r| r.path.clone());
        Self {
            claude_user_dir,
            mpm_config_dir: install
                .tools_dir()
                .join(MPM_CRATE_DIR)
                .join(MPM_CONFIG_SUBDIR),
            mpm_home: install.mpm_dir(),
        }
    }

    /// Resolve against an injected env lookup and home (hermetic).
    ///
    /// Why: tests must never read the real `~` or mutate the process env.
    /// What: `InstallPaths::resolve_with` (flag > env > install file >
    /// default), then [`Self::from_install`]. Errors on a broken install file.
    /// Test: `paths::mpm_tests::install_file_relocates_every_mpm_path`,
    /// `paths::mpm_tests::env_beats_install_file`.
    pub fn resolve_with(
        env: impl Fn(&str) -> Option<String>,
        home: &Path,
    ) -> Result<Self, InstallPathsError> {
        let install = InstallPaths::resolve_with(env, home, &PathOverrides::default())?;
        Ok(Self::from_install(&install))
    }

    /// Resolve from the process env and `$HOME`.
    ///
    /// What: `None`, logged at `warn`, when home is unknown or the install file
    /// is broken; the user tier is then empty, never guessed.
    /// Test: covered through [`Self::resolve_with`].
    pub fn resolve() -> Option<Self> {
        let Some(home) = dirs::home_dir() else {
            tracing::warn!("no home directory; tcode reads no user-level agents or skills");
            return None;
        };
        Self::resolve_with(|n| std::env::var(n).ok(), &home)
            .inspect_err(|e| {
                tracing::warn!(error = %e, "install paths unresolved; tcode reads no user-level agents or skills");
            })
            .ok()
    }

    /// The user-tier directories for `relative` (`"agents"`, `"skills"`),
    /// highest precedence first.
    ///
    /// What: `<claude_user_dir>/<relative>` when a Claude dir is set, then
    /// `<mpm_config_dir>/<relative>`; the second is dropped when both name one
    /// directory (a tcode run inside a trusty-mpm session, whose
    /// `CLAUDE_CONFIG_DIR` is the managed folder).
    /// Test: `paths::mpm_tests::user_tier_dirs_order_and_dedupe`,
    /// `paths::mpm_tests::no_claude_dir_means_mpm_tier_only`.
    pub fn user_tier_dirs(&self, relative: &str) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .claude_user_dir
            .iter()
            .map(|d| d.join(relative))
            .collect();
        let mpm = self.mpm_config_dir.join(relative);
        if !dirs.contains(&mpm) {
            dirs.push(mpm);
        }
        dirs
    }
}

/// The process's user tier, set once by the binary.
static PROCESS_USER_TIER: OnceLock<Option<MpmPaths>> = OnceLock::new();

/// Resolve the user tier for this process, once.
///
/// Why: the binary opts in at startup. A library test that never calls this
/// reads no user tier, so no lib test depends on the real `~`.
/// What: [`MpmPaths::resolve`] stored in a `OnceLock`; a second call is a no-op.
/// Test: the binary's integration tests run with an injected `HOME`.
pub fn install_process_user_tier() {
    PROCESS_USER_TIER.get_or_init(MpmPaths::resolve);
}

/// The process's user-tier directories for `relative`; empty when
/// [`install_process_user_tier`] was not called or resolved nothing.
///
/// Test: `paths::mpm_tests::uninstalled_process_tier_is_empty`.
pub fn user_tier_dirs(relative: &str) -> Vec<PathBuf> {
    PROCESS_USER_TIER
        .get()
        .and_then(Option::as_ref)
        .map(|p| p.user_tier_dirs(relative))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "mpm_tests.rs"]
mod mpm_tests;
