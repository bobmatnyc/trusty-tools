//! The user-tier Claude config the daemon writes into (#9999).
//!
//! Why: the daemon's deployment repair named only a home, so with
//! `CLAUDE_CONFIG_DIR` set elsewhere it still wrote
//! `<home>/.claude/settings.json`, a file no session reads (#9846 fixed the CLI
//! repair path only). Split out of `core.rs`, which sits at the SLOC cap.
//! What: [`DaemonState::user_claude_config_dir`], resolved through
//! `session_launch::user_tier_config_dir`. #12077: the resume `statusLine`
//! write this file also held is retired; the launch's `--settings` body
//! carries tm's `statusLine`.
//! Test: `the_daemon_repair_writes_the_user_tier_under_the_config_dir_9999`.

use std::path::PathBuf;

use super::core::DaemonState;

impl DaemonState {
    /// The config dir relocating this daemon's user tier, if any (#9999).
    ///
    /// What: the test pin while [`Self::user_home`] is pinned, otherwise
    /// `CLAUDE_CONFIG_DIR` — see `session_launch::user_tier_config_dir`.
    /// Test: `the_daemon_repair_writes_the_user_tier_under_the_config_dir_9999`.
    pub fn user_claude_config_dir(&self) -> Option<PathBuf> {
        crate::core::session_launch::user_tier_config_dir(
            self.user_home.as_deref(),
            self.user_claude_config_dir.as_deref(),
        )
    }

    /// State under `root` whose user home is pinned to `root/home` (#14905).
    ///
    /// Why: an unpinned home is the real `~`, and a test's `SessionStart`
    /// wrote channel-taint `.seen` markers there. Here, not in `core.rs`,
    /// which sits at the SLOC cap.
    /// What: [`Self::with_root`], then `user_home = root/home`, the pin
    /// `with_root_isolated_managed` also sets.
    /// Test: `session_start_hook_correlates_claude_id`.
    #[cfg(test)]
    pub(super) fn with_root_pinned_home(root: PathBuf) -> Self {
        let mut state = Self::with_root(root.clone());
        state.user_home = Some(root.join("home"));
        state
    }

    /// Pin this state's user home and user-tier config dir (#9999).
    #[cfg(test)]
    pub(crate) fn pin_user_tier(&mut self, home: PathBuf, config_dir: PathBuf) {
        self.user_home = Some(home);
        self.user_claude_config_dir = Some(config_dir);
    }
}
