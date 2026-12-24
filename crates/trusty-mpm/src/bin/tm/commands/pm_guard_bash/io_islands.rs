//! The disk and process reads the Bash rules make, each off the text clock.
//!
//! Why (#13887): a rule's text work counts toward the deadline's text clock,
//! so a deadline in it refuses. A disk or process read inside the same rule
//! must not count, or a hung disk would refuse every shell call.
//! What: each function is the library read of the same name, run
//! [`outside`] the text stretch. The rules import these instead of the
//! library's, so a new caller in these modules gets the island by default.
//! Test: `every_step_of_every_rule_is_on_the_clock_13887` (no step falls
//! inside one), `an_outside_read_pauses_the_stretch_and_an_unwind_resumes_it_13887`.

use std::path::{Path, PathBuf};

use crate::commands::pm_guard_text_clock::outside;
use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::session_manager::live_roots::Census;

/// `project_aliases::is_main_checkout`, off the text clock.
pub(crate) fn is_main_checkout(path: &Path) -> bool {
    outside(|| trusty_mpm::core::project_aliases::is_main_checkout(path))
}

/// `project_aliases::main_checkout_root`, off the text clock.
pub(crate) fn main_checkout_root(path: &Path) -> Option<PathBuf> {
    outside(|| trusty_mpm::core::project_aliases::main_checkout_root(path))
}

/// `staged_paths::staged_paths`, off the text clock.
pub(crate) fn staged_paths(dir: &Path) -> Option<Vec<String>> {
    outside(|| trusty_mpm::core::staged_paths::staged_paths(dir))
}

/// `uncommitted_changes::has_uncommitted_changes`, off the text clock.
pub(crate) fn has_uncommitted_changes(dir: &Path) -> Option<bool> {
    outside(|| trusty_mpm::core::uncommitted_changes::has_uncommitted_changes(dir))
}

/// `disk_usage_guard::bash_refusal`, off the text clock.
pub(crate) fn disk_usage_refusal(path: &Path) -> Option<String> {
    outside(|| trusty_mpm::core::disk_usage_guard::bash_refusal(path))
}

/// The live-root census under the framework root, off the text clock.
pub(crate) fn live_roots() -> Census {
    outside(|| {
        let root = trusty_mpm::core::config_base::framework_root_dir();
        trusty_mpm::session_manager::live_roots::live_roots(root.as_deref())
    })
}

/// `bin_resolve::is_under_system_temp`, off the text clock.
pub(crate) fn is_under_system_temp(path: &Path) -> bool {
    outside(|| trusty_common::bin_resolve::is_under_system_temp(path))
}

/// The user config, off the text clock.
pub(crate) fn user_config() -> MpmConfig {
    outside(MpmConfig::load_default)
}
