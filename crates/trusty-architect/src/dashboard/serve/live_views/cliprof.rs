//! `GET /api/cli-profiles`: the CLI Profiles view over the profiles port
//! (#12717 PR3a-1).
//!
//! Why: `profiles::SnapshotCache` already builds the `/api/cli-profiles` body
//! (#12285), but nothing fed it its inputs; the console route answered 404.
//! What: [`CliSources`] holds those inputs (the table file, the projects
//! roots, `$HOME`, the checks' base environment, the runner and the check
//! TTL); [`CliProfiles::get`] calls `SnapshotCache::snapshot` with them. A
//! `ProfileError::Usage` (an unreadable or malformed table) is the route's
//! 500 `cli_profiles_unreadable`, as the Python's `except ProfileError`; an
//! `ProfileError::Os` is an uncaught `OSError` there, a last-resort 500.
//! Test: `cli_profiles_unreadable_table_is_the_route_500`,
//! `cli_profiles_answers_the_snapshot_shape`,
//! `live_cli_profiles_view_matches_the_python_snapshot_golden`
//! (tests/dashboard_live_views_pr3a1.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::EnvFn;
use crate::clock::Clock;
use crate::dashboard::serve::seam::ViewError;
use crate::profiles::{
    ProfileError, Runner, SnapshotArgs, SnapshotCache, SystemRunner, expand_user,
};

/// The auth checks stay fresh this many seconds (the script's `ttl`).
pub const CHECK_TTL_S: u32 = 60;

/// Everything one snapshot reads besides the clock.
#[derive(Clone)]
pub struct CliSources {
    /// The profile table (`local/cli-profiles.json`).
    pub file: PathBuf,
    /// The projects roots the owner guess searches.
    pub roots: Vec<PathBuf>,
    /// `$HOME`.
    pub home: Option<String>,
    /// The checks' base environment.
    pub env: Vec<(String, String)>,
    /// Runs git and the auth checks.
    pub runner: Arc<dyn Runner + Send + Sync>,
    /// Seconds a check result stays fresh.
    pub ttl: u32,
}

impl CliSources {
    /// The production inputs for `checkout`: its `local/cli-profiles.json`,
    /// `projects_root` (with `~` expanded against `$HOME`), the process
    /// environment and the real runner.
    pub fn from_checkout(checkout: &Path, projects_root: &str, env: &EnvFn) -> Self {
        let home = env("HOME").filter(|h| !h.is_empty());
        let root = expand_user(projects_root, home.as_deref());
        Self {
            file: checkout.join("local").join("cli-profiles.json"),
            roots: vec![PathBuf::from(root)],
            home,
            env: std::env::vars().collect(),
            runner: Arc::new(SystemRunner),
            ttl: CHECK_TTL_S,
        }
    }
}

/// The CLI Profiles view: the inputs and the snapshot cache.
///
/// Why: the checks call the network, so [`SnapshotCache`] keeps them `ttl`
/// seconds; the table is re-read on every call.
/// Test: `cli_profiles_unreadable_table_is_the_route_500`.
pub struct CliProfiles {
    src: CliSources,
    cache: SnapshotCache,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl CliProfiles {
    /// A view over `src`, reading time from `clock`.
    pub fn new(src: CliSources, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            src,
            cache: SnapshotCache::default(),
            clock,
        }
    }

    /// The body, or the `ProfileError` text the route answers as a 500;
    /// `refresh` ignores the check cache.
    ///
    /// # Errors
    /// An OS error of the snapshot, as the server's last-resort 500.
    pub fn get(&self, refresh: bool) -> Result<Result<String, String>, ViewError> {
        let args = SnapshotArgs {
            path: &self.src.file,
            ttl: self.src.ttl,
            now: self.clock.now_unix(),
            refresh,
            roots: &self.src.roots,
            runner: &*self.src.runner,
            env: &self.src.env,
            home: self.src.home.as_deref(),
        };
        match self.cache.snapshot(&args) {
            Ok(body) => Ok(Ok(body)),
            Err(ProfileError::Usage(m)) => Ok(Err(m)),
            Err(ProfileError::Os(m)) => Err(ViewError::Failed(m)),
        }
    }
}

#[cfg(test)]
#[path = "cliprof_tests.rs"]
mod tests;
