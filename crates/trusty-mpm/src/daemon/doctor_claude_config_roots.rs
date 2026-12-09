//! The claude-config ROOT modes the `claude_json_secrets` row judges (#11195).
//!
//! Why: a 0700 root keeps every other user out of everything below it, so the
//! row and `tm doctor --fix` judge and tighten the root directories only. The
//! current root (`~/.trusty-tools/trusty-mpm/claude-config`) was covered; the
//! legacy standalone root (`~/.trusty-mpm/claude-config`) still holds a
//! `.claude.json` and was not.
//! What: [`legacy_claude_config_dir`] resolves the legacy root, [`loose_root`]
//! reports a root that exists and is not 0700, and [`tighten_root`] plans or
//! applies `chmod 700` on it. Nothing inside a root is read or chmod-ed.
//! Test: `doctor_claude_json_secrets_tests.rs`.

use std::path::{Path, PathBuf};

use super::CHECK_NAME;
use crate::core::doctor_repair::{RepairMode, RepairStep, StepStatus};
use crate::core::paths::FrameworkPaths;
use crate::core::trusty_tools_config::MANAGED_CLAUDE_CONFIG_SUBDIR;

/// The mode every claude-config root must have.
const ROOT_MODE: u32 = 0o700;

/// A claude-config root that exists and is not 0700.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LooseRoot {
    /// The root directory.
    pub path: PathBuf,
    /// Its permission bits; `None` when they could not be read.
    pub mode: Option<u32>,
}

impl LooseRoot {
    /// `<path> is mode 0755, not 0700`, for the row.
    pub(crate) fn describe(&self) -> String {
        match self.mode {
            Some(m) => format!("{} is mode {m:04o}, not 0700", self.path.display()),
            None => format!(
                "{} exists but its mode could not be read",
                self.path.display()
            ),
        }
    }
}

/// The legacy standalone `CLAUDE_CONFIG_DIR`, `~/.trusty-mpm/claude-config`.
///
/// What: the standalone driver's default managed root
/// ([`FrameworkPaths::root`], as `tm run` resolves it) joined with
/// [`MANAGED_CLAUDE_CONFIG_SUBDIR`]. `None` when the config dir cannot be
/// resolved (a broken `install.toml`).
/// Test: `legacy_root_is_claude_config_under_the_framework_root`.
pub fn legacy_claude_config_dir() -> Option<PathBuf> {
    FrameworkPaths::try_default()
        .ok()
        .map(|fw| legacy_claude_config_dir_in(&fw))
}

/// [`legacy_claude_config_dir`] for an explicit layout (hermetic).
pub(crate) fn legacy_claude_config_dir_in(fw: &FrameworkPaths) -> PathBuf {
    fw.root.join(MANAGED_CLAUDE_CONFIG_SUBDIR)
}

/// `Some` when `root` exists and is not 0700; `None` when it is 0700 or absent.
///
/// What: one `stat` of the root, following a symlink so the directory that
/// actually gates access is judged. An absent root is no finding.
/// Test: `row_fails_on_a_wide_legacy_root`, `row_ignores_a_missing_legacy_root`,
/// `row_passes_a_0700_legacy_root`.
pub(crate) fn loose_root(root: &Path) -> Option<LooseRoot> {
    match std::fs::metadata(root) {
        Ok(meta) => {
            let mode = permission_bits(&meta);
            (mode != Some(ROOT_MODE)).then(|| LooseRoot {
                path: root.to_path_buf(),
                mode,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(LooseRoot {
            path: root.to_path_buf(),
            mode: None,
        }),
    }
}

/// Unix permission bits, or `None` off Unix.
fn permission_bits(meta: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Plan or apply `chmod 700` on one root directory.
///
/// What: a failed chmod is a `Failed` step naming the error kind, never a
/// silent pass.
/// Test: `fix_tightens_a_wide_config_dir`, `fix_tightens_a_wide_legacy_root`,
/// `fix_reports_a_failed_root_chmod`.
pub(crate) fn tighten_root(dir: &Path, mode: RepairMode) -> RepairStep {
    let what = "tighten the directory to 0700".to_string();
    let status = if mode == RepairMode::DryRun {
        StepStatus::Planned
    } else {
        match set_root_mode(dir) {
            Ok(()) => StepStatus::Applied { backup: None },
            Err(e) => StepStatus::Failed(format!("chmod failed: {}", e.kind())),
        }
    };
    RepairStep {
        check: CHECK_NAME,
        path: dir.to_path_buf(),
        what,
        status,
    }
}

/// `chmod 700`; a no-op off Unix.
fn set_root_mode(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(ROOT_MODE))
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}
