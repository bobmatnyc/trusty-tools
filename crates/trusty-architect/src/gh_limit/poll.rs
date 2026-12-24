//! `gh_limit.poll` (#12294 C4a, freeze 052219389e): one poll cycle of the
//! GitHub rate-limit watch.
//!
//! Why: the poll is the only reader of the daemon's refusal lines and of the
//! REST quota; the Architect's gh callers honour the stamp it writes.
//! What: [`poll`] loads the stamp, runs [`refusal_alerts`] (log tail), then,
//! with no cooldown in force, [`low_alerts`] (REST meter and quota file), and
//! saves the stamp; [`poll_without_log`] skips the scan (#12301). A dry run
//! writes neither file. During a cooldown the
//! reader is never called. Unwired: the Python poller stays the live writer
//! until the cutover (#12301). The account list is the caller's: the
//! script's built-in list is rig configuration, not ported.
//! Known gaps: a stamp holding `NaN`, `Infinity` or an integer past `i64`
//! reads as empty (the script loads it); the stamp's keys keep their order,
//! a repeated key keeps its first position.
//! Test: `gh_limit_poll_matches_the_freeze_goldens`.

use std::path::{Path, PathBuf};

use super::pyconv::{ascii, float_or0};
use super::quota::low_alerts;
use super::tail::refusal_alerts;
use super::{GhLimitError, raised};
use crate::architect_config::Env;
use crate::classify::Alert;
use crate::il::json::Json;

pub use super::quota::{Reader, run_rate_limit};

/// What one poll reads and writes; every path is the caller's.
pub struct PollIo<'a> {
    /// The daemon log directory ([`log_dir`]).
    pub logdir: &'a Path,
    /// `(name, expanded config dir)` per account, in read order.
    pub accounts: &'a [(String, PathBuf)],
    /// The REST reader ([`run_rate_limit`] outside tests).
    pub reader: &'a mut Reader<'a>,
    /// The cooldown stamp ([`super::stamp_path`]).
    pub stamp: &'a Path,
    /// The shared quota file ([`quota_path`]).
    pub quota: &'a Path,
}

/// `quota_path()`: `GH_QUOTA_FILE`, else `<root>/local/usage/gh-quota.json`.
pub fn quota_path(root: &Path, env: Env<'_>) -> PathBuf {
    env("GH_QUOTA_FILE")
        .filter(|v| !v.is_empty())
        .map_or_else(|| root.join("local/usage/gh-quota.json"), PathBuf::from)
}

/// The daemon log directory: `TM_DAEMON_LOG_DIR`, else `<config dir>/.trusty-mpm/logs`.
///
/// Why: the default moves with `TRUSTY_MPM_CONFIG_DIR` and `install.toml`, as
/// tm's does (path-literal gate, #11821; #12294 C4a).
/// What: the env override first; otherwise [`crate::install_paths::config_dir`]
/// over `home` plus `.trusty-mpm/logs`. With no override that is `<home>/.trusty-mpm/logs`.
/// `Err` only when the config dir does not resolve (relative env, broken `install.toml`).
/// Test: `log_dir_env_beats_config_dir_default`.
pub fn log_dir(
    home: &Path,
    env: Env<'_>,
) -> Result<PathBuf, crate::install_paths::InstallPathsError> {
    if let Some(v) = env("TM_DAEMON_LOG_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(v));
    }
    let base = crate::install_paths::config_dir(home, env)?;
    Ok(base.path.join(".trusty-mpm").join("logs"))
}

/// `load(path)`: the stamp's object, empty when it is missing, unreadable,
/// not UTF-8, not JSON or not an object.
fn load(path: &Path) -> Json {
    let text = std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    match text.map(|t| Json::parse(&t)) {
        Some(Ok(v @ Json::Obj(_))) => v,
        _ => Json::Obj(Vec::new()),
    }
}

/// Writes `text` to `<path>.<pid>.tmp`, then renames it over `path`.
pub(crate) fn atomic_write(path: &Path, text: &str, mkdirs: bool) -> Result<(), GhLimitError> {
    let os = |e: std::io::Error, p: &Path| {
        raised(
            crate::writers::os_class(&e),
            &crate::writers::errno_text(&e, &p.to_string_lossy()),
        )
    };
    if mkdirs && let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| os(e, dir))?;
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| os(e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| os(e, &tmp))
}

/// One poll cycle: the log tail, then (no cooldown) the REST quota.
///
/// Why: see the module doc.
/// What: `state = load(stamp)`; refusal alerts; when `now >= until`, the
/// REST alerts (the quota file is written unless `dry_run`); the stamp is
/// saved as `json.dump(state)` unless `dry_run`.
/// Test: `gh_limit_poll_matches_the_freeze_goldens`.
///
/// # Errors
/// The script's uncaught exception as [`GhLimitError`]: a malformed stamp
/// field, or a failed stamp write. `fleet-poll.py` logs it and raises nothing.
pub fn poll(now: f64, dry_run: bool, io: &mut PollIo<'_>) -> Result<Vec<Alert>, GhLimitError> {
    let meter = Meter {
        accounts: io.accounts,
        reader: &mut *io.reader,
        stamp: io.stamp,
        quota: io.quota,
    };
    run(now, dry_run, Some(io.logdir), meter)
}

/// [`PollIo`] without the log directory: what the REST meter and stamp need.
pub struct Meter<'m, 'r> {
    /// `(name, expanded config dir)` per account, in read order.
    pub accounts: &'m [(String, PathBuf)],
    /// The REST reader ([`run_rate_limit`] outside tests).
    pub reader: &'m mut Reader<'r>,
    /// The cooldown stamp ([`super::stamp_path`]).
    pub stamp: &'m Path,
    /// The shared quota file ([`quota_path`]).
    pub quota: &'m Path,
}

/// [`poll`] when the daemon log directory does not resolve.
///
/// Why: #12301: a broken `install.toml` must not also turn off the REST
/// meter and the cooldown stamp, which never read the log directory.
/// What: no refusal scan (the stamp's `log` and `offset` stay as found, so
/// the scan resumes where it stopped); then the REST meter and the stamp
/// exactly as [`poll`]. A dry run writes neither file.
/// Test: `unresolved_log_dir_alerts_once_and_still_meters`.
///
/// # Errors
/// As [`poll`].
pub fn poll_without_log(
    now: f64,
    dry_run: bool,
    meter: Meter<'_, '_>,
) -> Result<Vec<Alert>, GhLimitError> {
    run(now, dry_run, None, meter)
}

/// The poll body; `logdir` `None` skips the refusal scan (#12301).
fn run(
    now: f64,
    dry_run: bool,
    logdir: Option<&Path>,
    io: Meter<'_, '_>,
) -> Result<Vec<Alert>, GhLimitError> {
    let mut state = load(io.stamp);
    let mut out = match logdir {
        Some(dir) => refusal_alerts(&mut state, now, dir)?,
        None => Vec::new(),
    };
    if now >= float_or0(state.get("until"))? {
        out.extend(low_alerts(
            &mut state,
            now,
            io.accounts,
            io.reader,
            io.quota,
            !dry_run,
        )?);
    }
    if !dry_run {
        atomic_write(io.stamp, &ascii(&state.dump_spaced()), false)?;
    }
    Ok(out)
}

#[cfg(test)]
mod log_dir_tests {
    use super::*;

    #[test]
    fn log_dir_env_beats_config_dir_default() {
        let base = Path::new("/nonexistent-home-for-log-dir-test");
        let none = |_: &str| None;
        assert_eq!(
            log_dir(base, &none).expect("default"),
            base.join(".trusty-mpm/logs")
        );
        let over = |k: &str| (k == "TM_DAEMON_LOG_DIR").then(|| "/x/l".to_string());
        assert_eq!(log_dir(base, &over).expect("env"), PathBuf::from("/x/l"));
        let cfg = |k: &str| (k == "TRUSTY_MPM_CONFIG_DIR").then(|| "/c".to_string());
        assert_eq!(
            log_dir(base, &cfg).expect("cfg"),
            PathBuf::from("/c/.trusty-mpm/logs")
        );
    }
}
