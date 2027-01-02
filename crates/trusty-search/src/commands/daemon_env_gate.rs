//! Run the `daemon.env` preflight before a path that spawns or stops a daemon.
//!
//! Why (#14541): auto-start and the Linux `restart` spawn the daemon with its
//! stderr on `/dev/null`, so the daemon's `daemon.env` refusal named neither
//! the file nor the cause to anyone, and `restart` stopped the running daemon
//! before its replacement refused.
//! What: [`spawn_after_preflight`] and [`restart_after_preflight`] run their
//! action only once the preflight for the given `daemon.env` passes; a refusal
//! is returned to the caller naming the file and the cause.
//! Test: `auto_start_with_a_bad_daemon_env_names_it_and_spawns_nothing`,
//! `restart_with_a_bad_daemon_env_stops_nothing_and_returns_the_error`.

use std::future::Future;
use std::path::Path;

use anyhow::Result;
use trusty_search::service::{preflight_daemon_env_at, DaemonEnvSaveError};

/// The `daemon.env` preflight for `daemon_env`, logged and returned on refusal.
///
/// Why: the caller's output and the log must both carry the refusal.
/// What: creates the file's directory (as the daemon's own data-dir
/// resolution does), runs `preflight_daemon_env_at`, and on refusal emits a
/// `tracing::error!` and returns the error naming the file and the cause.
/// `None` (no resolvable data dir) is refused as the save would refuse it.
/// Test: `auto_start_with_a_bad_daemon_env_names_it_and_spawns_nothing`.
pub(crate) fn check(daemon_env: Option<&Path>) -> Result<()> {
    let result = match daemon_env {
        Some(path) => {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                // A create failure surfaces as the preflight's write error.
                let _ = std::fs::create_dir_all(dir);
            }
            preflight_daemon_env_at(path)
        }
        None => Err(DaemonEnvSaveError::NoPath),
    };
    result.map_err(|e| {
        tracing::error!("could not persist settings to daemon.env: {e}");
        anyhow::Error::new(e).context("could not persist settings to daemon.env")
    })
}

/// Run `spawn` (the auto-start's spawn) only after the `daemon.env` preflight.
///
/// Test: `auto_start_with_a_bad_daemon_env_names_it_and_spawns_nothing`.
pub(crate) fn spawn_after_preflight<T>(
    daemon_env: Option<&Path>,
    spawn: impl FnOnce() -> Result<T>,
) -> Result<T> {
    check(daemon_env)?;
    spawn()
}

/// Run `restart` (its stop, then its start) only after the `daemon.env`
/// preflight, so a refusal leaves the running daemon untouched.
///
/// Test: `restart_with_a_bad_daemon_env_stops_nothing_and_returns_the_error`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) async fn restart_after_preflight<T, F>(
    daemon_env: Option<&Path>,
    restart: impl FnOnce() -> F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    check(daemon_env)?;
    restart().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A scratch dir whose `daemon.env` is a directory: present, unreadable.
    fn bad_daemon_env() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("daemon.env");
        std::fs::create_dir(&file).expect("make daemon.env unreadable");
        (dir, file)
    }

    /// #14541: the refusal names the file and the cause.
    fn assert_names_file_and_cause(err: &anyhow::Error, file: &Path) {
        let shown = format!("{err:#}");
        assert!(shown.contains(&file.display().to_string()), "{shown}");
        assert!(shown.contains("could not read"), "{shown}");
    }

    /// #14541: auto-start with a bad `daemon.env` spawns nothing and returns
    /// the refusal, naming the file and the cause.
    #[test]
    fn auto_start_with_a_bad_daemon_env_names_it_and_spawns_nothing() {
        let (_dir, file) = bad_daemon_env();
        let spawned = Cell::new(false);
        let result = spawn_after_preflight(Some(&file), || {
            spawned.set(true);
            Ok(1_u32)
        });
        assert!(!spawned.get(), "the daemon was spawned");
        let err = result.expect_err("the auto-start must refuse");
        assert_names_file_and_cause(&err, &file);
    }

    /// #14541: restart with a bad `daemon.env` never reaches its stop, so the
    /// running daemon is untouched, and it returns the refusal.
    #[tokio::test]
    async fn restart_with_a_bad_daemon_env_stops_nothing_and_returns_the_error() {
        let (_dir, file) = bad_daemon_env();
        let stopped = Cell::new(false);
        let result = restart_after_preflight(Some(&file), || async {
            stopped.set(true);
            Ok(())
        })
        .await;
        assert!(!stopped.get(), "the running daemon was stopped");
        let err = result.expect_err("the restart must refuse");
        assert_names_file_and_cause(&err, &file);
    }
}
