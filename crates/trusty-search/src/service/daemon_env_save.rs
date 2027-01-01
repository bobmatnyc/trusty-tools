//! Persist the daemon's own settings into `daemon.env` without touching the rest.
//!
//! Why (#14541): `trusty-search start` rebuilt `daemon.env` from
//! [`PERSISTED_ENV_VARS`] alone and replaced it with `std::fs::write`. Every
//! other key the operator wrote (`TRUSTY_NO_AUTO_DISCOVER`, thread counts,
//! credentials), every comment, and any listed key not set in the process
//! (`TRUSTY_DEVICE` is kept out of the early load) was deleted without a
//! word, and the loss only showed at the next start. An interrupted write
//! could also leave a truncated file.
//! What: [`save_daemon_env`] updates only the listed keys that are set, in
//! place, appends the ones the file lacks, and keeps every other line
//! byte-for-byte. The file is replaced atomically, and a file it cannot read
//! is refused rather than overwritten.
//! Test: `daemon_env_save_tests.rs`.

use super::daemon::{daemon_env_path, PERSISTED_ENV_VARS};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Why a `daemon.env` save was refused. The file is unchanged in every case.
#[derive(Debug, Error)]
pub enum DaemonEnvSaveError {
    #[error("could not resolve the daemon.env path (no data directory)")]
    NoPath,
    #[error("could not read {path} ({source}); refusing to replace it")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("could not write {path} ({source}); the previous file is unchanged")]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Persist the set [`PERSISTED_ENV_VARS`] from the process env into `daemon.env`.
///
/// Why: launchd and systemd restart the daemon without the operator's shell,
/// so `start` snapshots the settings it owns; #14541 stops that snapshot from
/// deleting the keys it does not own.
/// What: collects each listed variable that is set (non-Unicode values count
/// as unset, as before) and hands them to [`save_daemon_env_at`] for the
/// resolved `daemon.env` path.
/// Test: `start_save_keeps_operator_keys_14541`.
///
/// # Errors
///
/// [`DaemonEnvSaveError`] when the path cannot be resolved, the existing file
/// cannot be read, or the replacement cannot be written.
pub fn save_daemon_env() -> Result<(), DaemonEnvSaveError> {
    let path = daemon_env_path().ok_or(DaemonEnvSaveError::NoPath)?;
    let values: Vec<(&str, String)> = PERSISTED_ENV_VARS
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|val| (*key, val)))
        .collect();
    if save_daemon_env_at(&path, &values)? {
        tracing::debug!("updated daemon settings in {}", path.display());
    }
    Ok(())
}

/// Merge `values` into the `daemon.env` at `path`; `Ok(true)` when it wrote.
///
/// Why: the pure-path half of [`save_daemon_env`], so a test drives it with
/// explicit values and a temp dir instead of the shared process env.
/// What: no values means no read and no write, so a restart with an empty
/// environment never touches the file. Otherwise it reads the file (absent
/// is empty; any other read error is refused, never overwritten), merges with
/// [`merge_daemon_env`], skips the write when nothing changed, and replaces
/// the file with `trusty_common::atomic_file::write_atomic`, which keeps its
/// mode. A symlinked `daemon.env` is written through to its target.
/// Test: `save_keeps_unowned_keys_and_comments_14541`,
/// `save_keeps_a_file_only_device_line_14541`,
/// `save_skips_the_write_when_nothing_changes_14541`,
/// `save_refuses_to_replace_an_unreadable_file_14541`,
/// `save_writes_through_a_symlinked_file_14541`.
///
/// # Errors
///
/// [`DaemonEnvSaveError::Read`] or [`DaemonEnvSaveError::Write`]; `path` is
/// unchanged after either.
pub(crate) fn save_daemon_env_at(
    path: &Path,
    values: &[(&str, String)],
) -> Result<bool, DaemonEnvSaveError> {
    if values.is_empty() {
        return Ok(false);
    }
    let read_err = |source: std::io::Error| DaemonEnvSaveError::Read {
        path: path.to_path_buf(),
        source,
    };
    // #14541: write_atomic refuses a symlink (rename would replace the link),
    // and the old std::fs::write wrote through one, so resolve it first.
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).map_err(read_err)?
        }
        _ => path.to_path_buf(),
    };
    let existing = match std::fs::read_to_string(&target) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // #14541: an unreadable file is refused, never replaced by a fresh one.
        Err(e) => return Err(read_err(e)),
    };
    let merged = merge_daemon_env(&existing, values);
    if merged == existing {
        return Ok(false);
    }
    // #14541: atomic replace, so a failed write leaves the old file whole.
    trusty_common::atomic_file::write_atomic(&target, merged.as_bytes()).map_err(|source| {
        DaemonEnvSaveError::Write {
            path: target.clone(),
            source,
        }
    })?;
    Ok(true)
}

/// Rewrite the lines for `values` in `existing`; keep every other line as is.
///
/// Why (#14541): the keys `start` owns are the only ones it may change.
/// What: the first `KEY=` line of each key in `values` becomes `KEY=<value>`
/// with its original line ending; later duplicates, comments, blank lines,
/// malformed lines and every other key are copied verbatim (the loader
/// applies the first occurrence, so the rewritten line wins). Keys with no
/// line are appended as `KEY=<value>\n`, after a newline if the file lacked a
/// final one.
/// Test: `save_keeps_unowned_keys_and_comments_14541`,
/// `save_keeps_a_file_only_device_line_14541`.
pub(crate) fn merge_daemon_env(existing: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(existing.len() + 64);
    let mut written: Vec<&str> = Vec::with_capacity(values.len());
    for raw in existing.split_inclusive('\n') {
        match owned_assignment(raw, values) {
            Some((key, val)) if !written.contains(&key) => {
                out.push_str(key);
                out.push('=');
                out.push_str(val);
                out.push_str(line_ending(raw));
                written.push(key);
            }
            _ => out.push_str(raw),
        }
    }
    for (key, val) in values.iter().filter(|(k, _)| !written.contains(k)) {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(key);
        out.push('=');
        out.push_str(val);
        out.push('\n');
    }
    out
}

/// The `(key, new value)` from `values` that `raw` assigns, if any. Uses the
/// same trimming and comment rule as `parse_daemon_env`.
fn owned_assignment<'a>(raw: &str, values: &'a [(&'a str, String)]) -> Option<(&'a str, &'a str)> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    values
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(k, v)| (*k, v.as_str()))
}

/// The line terminator `raw` ends with: `\r\n`, `\n`, or none.
fn line_ending(raw: &str) -> &'static str {
    if raw.ends_with("\r\n") {
        "\r\n"
    } else if raw.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

#[cfg(test)]
#[path = "daemon_env_save_tests.rs"]
mod tests;
